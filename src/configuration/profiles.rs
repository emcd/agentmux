//! Execution profiles and the adapter registry: loading and
//! preflight resolution.
//!
//! `profiles/<id>.toml` files are execution profiles (filename stem
//! is the id); `adapters.toml` is the flat registry of named adapter
//! registrations. A profile naming a registration resolves — here,
//! at load — into one immutable [`AdapterLaunchRecord`] the member
//! carries; nothing is reread at launch and no session argument ever
//! lives in the registry. Legacy `coders.toml` entries never reach
//! this module: they normalize to adapter-less descriptors in the
//! loaders, so normalization can never silently spawn an adapter.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use super::{
    ADAPTERS_FILE, BUNDLE_SCHEMA_VERSION, ConfigurationError,
    ConfigurationRoots,
    fields::{normalize_field, validate_format_version, validate_session_id},
    paths::{effective_profile_definitions, supplied_configuration_path},
    raw::{
        AdapterRegistration, ConditionalArgument, ProfileDescriptor,
        RawAdaptersFile, RawProfileFile, ResolvedProfileAdapter, TemplateKind,
    },
    targets::validate_environment_entries,
    types::PayloadFormat,
};
use crate::relay::SUPERVISOR_PROTOCOL_MAJOR;

/// Shipped adapter binary names a registry entry may reference only
/// through the `builtin` form: an external `executable` under one of
/// these names would shadow the packaged sibling, so it refuses.
const SHIPPED_ADAPTER_NAMES: [&str; 4] = [
    "agentmux-adapter",
    "agentmux-adapter-acp",
    "agentmux-adapter-pty",
    "agentmux-adapter-tmux",
];

/// Corrected profile schema version. Version 1 profiles (the
/// transport-subtable shape) refuse with a migration message; the
/// corrected schema is `adapter` + `[arguments]` + `[[environment]]`
/// and nothing transport-shaped.
const PROFILE_SCHEMA_VERSION: u32 = 2;

/// Argument keys a profile may never supply: owner-reserved launch
/// identity (supervisor-added target/binding/containment/protocol
/// flags and executable selection) cannot be overridden from
/// `[arguments]`.
const RESERVED_ARGUMENT_KEYS: [&str; 10] = [
    "adapter",
    "binding",
    "containment",
    "executable",
    "profile",
    "protocol",
    "protocol-major",
    "protocol-minor",
    "target",
    "target-session",
];

/// Loads and validates the `adapters.toml` registry.
///
/// An absent registry is an empty registry (profiles naming a
/// registration then refuse as unknown at preflight, naming the
/// missing name). Every present entry is fully checked at load:
/// exactly one launch source, resolved path exists and is
/// executable, protocol-major matches the supervisor's, declared
/// keys are well-formed, and no entry shadows a shipped name.
pub(super) fn load_adapter_registry(
    roots: &ConfigurationRoots,
) -> Result<HashMap<String, AdapterRegistration>, ConfigurationError> {
    let Some(path) = supplied_configuration_path(roots, ADAPTERS_FILE)? else {
        return Ok(HashMap::new());
    };
    let raw = fs::read_to_string(&path).map_err(|source| {
        ConfigurationError::io(format!("read {}", path.display()), source)
    })?;
    let file: RawAdaptersFile = toml::from_str(&raw).map_err(|source| {
        ConfigurationError::InvalidConfiguration {
            path: path.clone(),
            message: source.to_string(),
        }
    })?;
    validate_format_version(
        file.format_version,
        BUNDLE_SCHEMA_VERSION,
        &path,
    )?;

    let mut registry = HashMap::new();
    for entry in file.adapters {
        let name = normalize_field(entry.name.as_str()).to_string();
        if name.is_empty() {
            return Err(ConfigurationError::invalid(
                &path,
                "adapter registration name must be non-empty",
            ));
        }
        if registry.contains_key(&name) {
            return Err(ConfigurationError::invalid(
                &path,
                format!("duplicate adapter registration '{name}'"),
            ));
        }
        let executable = resolve_registration_executable(
            &path,
            &name,
            entry.executable.as_deref(),
            entry.builtin.as_deref(),
        )?;
        let Some(protocol_major) = entry.protocol_major else {
            return Err(ConfigurationError::invalid(
                &path,
                format!(
                    "adapter registration '{name}' must declare \
                     protocol-major"
                ),
            ));
        };
        if protocol_major != SUPERVISOR_PROTOCOL_MAJOR {
            return Err(ConfigurationError::invalid(
                &path,
                format!(
                    "adapter registration '{name}' declares \
                     protocol-major {protocol_major}, unsupported; \
                     this relay speaks {SUPERVISOR_PROTOCOL_MAJOR}"
                ),
            ));
        }
        let argument_keys = validate_declared_keys(
            &path,
            &name,
            "argument-keys",
            entry.argument_keys,
        )?;
        let required_argument_keys = validate_declared_keys(
            &path,
            &name,
            "required-argument-keys",
            entry.required_argument_keys,
        )?;
        for key in &required_argument_keys {
            if !argument_keys.contains(key) {
                return Err(ConfigurationError::invalid(
                    &path,
                    format!(
                        "adapter registration '{name}' requires \
                         undeclared argument key '{key}'"
                    ),
                ));
            }
        }
        let payload_format = parse_payload_format(
            &path,
            &name,
            entry.payload_format.as_deref(),
        )?;
        let payload_sweep_required =
            entry.payload_sweep_required.unwrap_or(true);
        let argument_templates = validate_argument_templates(
            &path,
            &name,
            &argument_keys,
            entry.argument_templates,
        )?;
        let conditional_arguments = validate_conditional_arguments(
            &path,
            &name,
            &argument_keys,
            entry.conditional_arguments,
        )?;
        let optional_arguments = validate_optional_arguments(
            &path,
            &name,
            &argument_keys,
            entry.optional_arguments,
        )?;
        registry.insert(
            name.clone(),
            AdapterRegistration {
                executable,
                argument_keys,
                required_argument_keys,
                payload_format,
                payload_sweep_required,
                argument_templates,
                conditional_arguments,
                optional_arguments,
            },
        );
    }
    Ok(registry)
}

/// Resolves one registration's launch source to a checked absolute
/// executable path. `builtin` resolves by install-directory
/// discovery (the sibling of the running binary) — never PATH.
fn resolve_registration_executable(
    registry_path: &Path,
    name: &str,
    executable: Option<&str>,
    builtin: Option<&str>,
) -> Result<PathBuf, ConfigurationError> {
    match (executable, builtin) {
        (Some(_), Some(_)) => Err(ConfigurationError::invalid(
            registry_path,
            format!(
                "adapter registration '{name}' declares both \
                 executable and builtin; exactly one launch source \
                 is allowed"
            ),
        )),
        (None, None) => Err(ConfigurationError::invalid(
            registry_path,
            format!(
                "adapter registration '{name}' declares neither \
                 executable nor builtin"
            ),
        )),
        (Some(text), None) => {
            if SHIPPED_ADAPTER_NAMES.contains(&name) {
                return Err(ConfigurationError::invalid(
                    registry_path,
                    format!(
                        "adapter registration '{name}' may not shadow \
                         the shipped builtin name; declare it with \
                         builtin instead"
                    ),
                ));
            }
            let executable = PathBuf::from(normalize_field(text));
            check_executable(
                registry_path,
                &executable,
                &format!("adapter registration '{name}' executable"),
            )?;
            Ok(executable)
        },
        (None, Some(text)) => {
            let shipped = normalize_field(text).to_string();
            if shipped.is_empty()
                || shipped.contains(std::path::MAIN_SEPARATOR)
            {
                return Err(ConfigurationError::invalid(
                    registry_path,
                    format!(
                        "adapter registration '{name}' builtin name \
                         {text:?} must be a plain binary name"
                    ),
                ));
            }
            let sibling = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|d| d.join(&shipped)))
                .ok_or_else(|| {
                    ConfigurationError::invalid(
                        registry_path,
                        format!(
                            "adapter registration '{name}' builtin \
                             {shipped:?} cannot be located beside \
                             the running binary"
                        ),
                    )
                })?;
            check_executable(
                registry_path,
                &sibling,
                &format!("adapter registration '{name}' builtin {shipped:?}"),
            )?;
            Ok(sibling)
        },
    }
}

/// Normalizes a declared-key list, refusing empty or duplicate keys.
fn validate_declared_keys(
    path: &Path,
    registration: &str,
    field: &str,
    keys: Vec<String>,
) -> Result<Vec<String>, ConfigurationError> {
    let mut seen = HashSet::new();
    let mut normalized = Vec::with_capacity(keys.len());
    for key in keys {
        let key = normalize_field(key.as_str()).to_string();
        if key.is_empty() {
            return Err(ConfigurationError::invalid(
                path,
                format!(
                    "adapter registration '{registration}' {field} \
                     must not contain an empty key"
                ),
            ));
        }
        if !seen.insert(key.clone()) {
            return Err(ConfigurationError::invalid(
                path,
                format!(
                    "adapter registration '{registration}' {field} \
                     declares key '{key}' twice"
                ),
            ));
        }
        normalized.push(key);
    }
    Ok(normalized)
}

/// Absolute-path, exists, regular-file, executable check with typed
/// refusals naming the path. Shared by both launch-source forms.
fn check_executable(
    context_path: &Path,
    executable: &Path,
    what: &str,
) -> Result<(), ConfigurationError> {
    if !executable.is_absolute() {
        return Err(ConfigurationError::invalid(
            context_path,
            format!(
                "{what} {:?} must be an absolute path",
                executable.display().to_string()
            ),
        ));
    }
    let metadata = fs::metadata(executable).map_err(|_| {
        ConfigurationError::invalid(
            context_path,
            format!(
                "{what} {:?} does not exist",
                executable.display().to_string()
            ),
        )
    })?;
    if !metadata.is_file() {
        return Err(ConfigurationError::invalid(
            context_path,
            format!(
                "{what} {:?} is not a file",
                executable.display().to_string()
            ),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Err(ConfigurationError::invalid(
                context_path,
                format!(
                    "{what} {:?} is not executable",
                    executable.display().to_string()
                ),
            ));
        }
    }
    Ok(())
}

/// Parses the required generic payload-format contract from a
/// registration: `mail` or `paste-text`, trusted deployment
/// policy. Absent refuses — the format is never inferred from a
/// registration name or any kind.
fn parse_payload_format(
    path: &Path,
    registration: &str,
    raw: Option<&str>,
) -> Result<PayloadFormat, ConfigurationError> {
    match raw.map(normalize_field) {
        Some("mail") => Ok(PayloadFormat::Mail),
        Some("paste-text") | Some("paste_text") => {
            Ok(PayloadFormat::PasteText)
        },
        Some(other) => Err(ConfigurationError::invalid(
            path,
            format!(
                "adapter registration '{registration}' payload-format \
                 '{other}' is unsupported; expected 'mail' or \
                 'paste-text'"
            ),
        )),
        None => Err(ConfigurationError::invalid(
            path,
            format!(
                "adapter registration '{registration}' must declare \
                 payload-format ('mail' or 'paste-text')"
            ),
        )),
    }
}

/// Validates declared per-key template kinds against the declared
/// argument keys. Undeclared keys default to literal at render.
fn validate_argument_templates(
    path: &Path,
    registration: &str,
    argument_keys: &[String],
    raw_templates: BTreeMap<String, String>,
) -> Result<HashMap<String, TemplateKind>, ConfigurationError> {
    let mut templates = HashMap::new();
    for (key, kind) in raw_templates {
        let key = normalize_field(key.as_str()).to_string();
        if !argument_keys.contains(&key) {
            return Err(ConfigurationError::invalid(
                path,
                format!(
                    "adapter registration '{registration}' argument-\
                     templates names undeclared argument key '{key}'"
                ),
            ));
        }
        let kind = match kind.as_str() {
            "scalar" => TemplateKind::Scalar,
            "command" => TemplateKind::Command,
            "literal" => TemplateKind::Literal,
            other => {
                return Err(ConfigurationError::invalid(
                    path,
                    format!(
                        "adapter registration '{registration}' \
                         argument-templates '{key}' kind '{other}' is \
                         unsupported; expected 'scalar', 'command', \
                         or 'literal'"
                    ),
                ));
            },
        };
        templates.insert(key, kind);
    }
    Ok(templates)
}

/// Validates generic conditional argument bindings: every named
/// key is declared, destinations are unique, and no source key
/// serves two bindings.
fn validate_conditional_arguments(
    path: &Path,
    registration: &str,
    argument_keys: &[String],
    raw_conditionals: Vec<super::raw::RawConditionalArgument>,
) -> Result<Vec<ConditionalArgument>, ConfigurationError> {
    let mut conditionals = Vec::new();
    let mut seen_destinations: HashSet<String> = HashSet::new();
    let mut seen_sources: HashSet<String> = HashSet::new();
    for raw in raw_conditionals {
        let destination =
            normalize_field(raw.destination.as_str()).to_string();
        let fresh = normalize_field(raw.fresh.as_str()).to_string();
        let resume = normalize_field(raw.resume.as_str()).to_string();
        for key in [&destination, &fresh, &resume] {
            if !argument_keys.contains(key) {
                return Err(ConfigurationError::invalid(
                    path,
                    format!(
                        "adapter registration '{registration}' \
                         conditional-arguments names undeclared \
                         argument key '{key}'"
                    ),
                ));
            }
        }
        // A destination the owner reserves can never be synthesized
        // by compilation: preflight refuses it here, wherever the
        // binding's sources point.
        if RESERVED_ARGUMENT_KEYS.contains(&destination.as_str()) {
            return Err(ConfigurationError::invalid(
                path,
                format!(
                    "adapter registration '{registration}' \
                     conditional-arguments destination '{destination}' \
                     is owner-reserved and cannot be synthesized"
                ),
            ));
        }
        if fresh == resume {
            return Err(ConfigurationError::invalid(
                path,
                format!(
                    "adapter registration '{registration}' \
                     conditional-arguments destination '{destination}' \
                     has identical fresh and resume sources '{fresh}'"
                ),
            ));
        }
        if !seen_destinations.insert(destination.clone()) {
            return Err(ConfigurationError::invalid(
                path,
                format!(
                    "adapter registration '{registration}' \
                     conditional-arguments declares destination \
                     '{destination}' twice"
                ),
            ));
        }
        for source in [&fresh, &resume] {
            if !seen_sources.insert(source.clone()) {
                return Err(ConfigurationError::invalid(
                    path,
                    format!(
                        "adapter registration '{registration}' \
                         conditional-arguments source '{source}' \
                         serves more than one binding"
                    ),
                ));
            }
        }
        conditionals.push(ConditionalArgument {
            destination,
            fresh,
            resume,
        });
    }
    // Cross-binding collisions, order-independent: no key may be
    // one binding's destination and another's source (its own
    // fresh/resume are the only allowed source roles). With this,
    // conditional application order cannot change the outcome.
    for (index, conditional) in conditionals.iter().enumerate() {
        for (other_index, other) in conditionals.iter().enumerate() {
            if index == other_index {
                continue;
            }
            if conditional.destination == other.fresh
                || conditional.destination == other.resume
                || conditional.fresh == other.destination
                || conditional.resume == other.destination
            {
                return Err(ConfigurationError::invalid(
                    path,
                    format!(
                        "adapter registration '{registration}' \
                         conditional-arguments bindings collide on \
                         '{destination}' (destination of one, source \
                         of another)",
                        destination = conditional.destination,
                    ),
                ));
            }
        }
    }
    Ok(conditionals)
}

fn validate_optional_arguments(
    path: &Path,
    registration: &str,
    argument_keys: &[String],
    raw_optional: Vec<String>,
) -> Result<Vec<String>, ConfigurationError> {
    let mut optional = Vec::new();
    for key in raw_optional {
        let key = normalize_field(key.as_str()).to_string();
        if !argument_keys.contains(&key) {
            return Err(ConfigurationError::invalid(
                path,
                format!(
                    "adapter registration '{registration}' \
                     optional-arguments names undeclared argument \
                     key '{key}'"
                ),
            ));
        }
        if optional.contains(&key) {
            return Err(ConfigurationError::invalid(
                path,
                format!(
                    "adapter registration '{registration}' \
                     optional-arguments declares key '{key}' twice"
                ),
            ));
        }
        optional.push(key);
    }
    Ok(optional)
}

/// Loads, validates, and preflight-resolves every execution
/// profile. `legacy_ids` are the ids `coders.toml` defined: the same
/// id in both files refuses as ambiguous, naming the profile file.
///
/// Transport validation messages name the descriptor id uniformly;
/// the error path always names the profile file that supplied it.
pub(super) fn validate_profiles(
    roots: &ConfigurationRoots,
    registry: &HashMap<String, AdapterRegistration>,
    legacy_ids: &HashSet<String>,
) -> Result<HashMap<String, ProfileDescriptor>, ConfigurationError> {
    let definitions = effective_profile_definitions(roots)?;
    let mut profiles = HashMap::new();
    for (profile_id, path) in definitions {
        validate_session_id(&path, &profile_id)?;
        if legacy_ids.contains(&profile_id) {
            return Err(ConfigurationError::invalid(
                &path,
                format!(
                    "profile '{profile_id}' is defined in both \
                     coders.toml and profiles/; ambiguous"
                ),
            ));
        }
        let raw = fs::read_to_string(&path).map_err(|source| {
            ConfigurationError::io(format!("read {}", path.display()), source)
        })?;
        let file: RawProfileFile = toml::from_str(&raw).map_err(|source| {
            ConfigurationError::InvalidConfiguration {
                path: path.clone(),
                message: source.to_string(),
            }
        })?;
        if file.format_version != PROFILE_SCHEMA_VERSION {
            return Err(ConfigurationError::invalid(
                &path,
                format!(
                    "profile '{profile_id}' format-version {} is \
                     unsupported; the corrected profile schema is \
                     version {PROFILE_SCHEMA_VERSION} (adapter + \
                     [arguments] + [[environment]]; transport \
                     subtables are retired — move their fields into \
                     [arguments] as declared keys of your \
                     registration)",
                    file.format_version
                ),
            ));
        }
        for (subtable, present) in [
            ("tmux", file.tmux.is_some()),
            ("acp", file.acp.is_some()),
            ("pty", file.pty.is_some()),
        ] {
            if present {
                return Err(ConfigurationError::invalid(
                    &path,
                    format!(
                        "profile '{profile_id}' uses retired transport \
                         subtable [{subtable}]; the corrected schema \
                         has no transport subtables — move its \
                         fields into [arguments] as declared keys of \
                         the profile's adapter registration and \
                         remove the subtable"
                    ),
                ));
            }
        }
        validate_environment_entries(
            &file.environment,
            &path,
            &format!("profile '{profile_id}'"),
        )?;
        let adapter = resolve_profile_adapter(
            &path,
            &profile_id,
            file.adapter.as_deref(),
            &file.arguments,
            registry,
        )?;
        profiles.insert(
            profile_id,
            ProfileDescriptor {
                environment: file.environment,
                adapter,
            },
        );
    }
    Ok(profiles)
}

/// Resolves one profile's optional registration into its immutable
/// launch record, refusing unknown names, reserved or undeclared
/// argument keys, and missing required keys — always naming the
/// offender. An adapter-less profile with `[arguments]` refuses:
/// arguments without a registration have nothing to validate
/// against and nowhere to go.
fn resolve_profile_adapter(
    path: &Path,
    profile_id: &str,
    adapter_name: Option<&str>,
    arguments: &BTreeMap<String, String>,
    registry: &HashMap<String, AdapterRegistration>,
) -> Result<ResolvedProfileAdapter, ConfigurationError> {
    let Some(raw_name) = adapter_name else {
        return Err(ConfigurationError::invalid(
            path,
            format!(
                "profile '{profile_id}' must name an adapter \
                 registration (adapter = \"<registration>\"); the \
                 corrected profile schema has no in-process \
                 transport — use a coders.toml entry for a legacy \
                 in-process deployment"
            ),
        ));
    };
    let name = normalize_field(raw_name);
    if name.is_empty() {
        return Err(ConfigurationError::invalid(
            path,
            format!(
                "profile '{profile_id}' adapter registration name must be non-empty"
            ),
        ));
    }
    let registration = registry.get(name).ok_or_else(|| {
        ConfigurationError::invalid(
            path,
            format!(
                "profile '{profile_id}' names unknown adapter \
                 registration '{name}'"
            ),
        )
    })?;
    for key in arguments.keys() {
        if RESERVED_ARGUMENT_KEYS.contains(&key.as_str()) {
            return Err(ConfigurationError::invalid(
                path,
                format!(
                    "profile '{profile_id}' argument '{key}' is \
                     owner-reserved and cannot be overridden"
                ),
            ));
        }
        if !registration.argument_keys.contains(key) {
            return Err(ConfigurationError::invalid(
                path,
                format!(
                    "profile '{profile_id}' argument '{key}' is not \
                     declared by registration '{name}'"
                ),
            ));
        }
    }
    // An authored value at a conditional destination that is not
    // one of its sources is ambiguous: compilation would silently
    // overwrite it. Refuse at preflight naming profile and key.
    for conditional in &registration.conditional_arguments {
        if conditional.destination != conditional.fresh
            && conditional.destination != conditional.resume
            && arguments.contains_key(&conditional.destination)
        {
            return Err(ConfigurationError::invalid(
                path,
                format!(
                    "profile '{profile_id}' argument '{}' is a \
                     conditional destination (fresh '{}', resume \
                     '{}'); author the source keys instead",
                    conditional.destination,
                    conditional.fresh,
                    conditional.resume,
                ),
            ));
        }
    }
    for key in &registration.required_argument_keys {
        if !arguments.contains_key(key) {
            return Err(ConfigurationError::invalid(
                path,
                format!(
                    "profile '{profile_id}' is missing required \
                     argument '{key}' declared by registration \
                     '{name}'"
                ),
            ));
        }
    }
    Ok(ResolvedProfileAdapter {
        registration: name.to_string(),
        executable: registration.executable.clone(),
        authored_arguments: arguments.clone(),
        argument_templates: registration.argument_templates.clone(),
        conditional_arguments: registration.conditional_arguments.clone(),
        optional_arguments: registration.optional_arguments.clone(),
        payload_format: registration.payload_format,
        payload_sweep_required: registration.payload_sweep_required,
    })
}
