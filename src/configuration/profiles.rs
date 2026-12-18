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
        AdapterRegistration, Coder, CoderTarget, RawAdaptersFile,
        RawProfileFile,
    },
    targets::{
        validate_acp_target, validate_environment_entries,
        validate_pty_target, validate_tmux_target,
    },
    types::{AdapterLaunchRecord, NameValueEntry},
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
        registry.insert(
            name.clone(),
            AdapterRegistration {
                executable,
                argument_keys,
                required_argument_keys,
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
) -> Result<HashMap<String, Coder>, ConfigurationError> {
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
        validate_format_version(
            file.format_version,
            BUNDLE_SCHEMA_VERSION,
            &path,
        )?;
        let target = match (file.tmux, file.acp, file.pty) {
            (Some(tmux), None, None) => CoderTarget::Tmux(
                validate_tmux_target(tmux, &path, &profile_id)?,
            ),
            (None, Some(acp), None) => {
                CoderTarget::Acp(validate_acp_target(acp, &path, &profile_id)?)
            },
            (None, None, Some(pty)) => {
                CoderTarget::Pty(validate_pty_target(pty, &path, &profile_id)?)
            },
            (None, None, None) => {
                return Err(ConfigurationError::invalid(
                    &path,
                    format!(
                        "profile '{profile_id}' must define exactly \
                         one target table ([tmux], [acp], or [pty])"
                    ),
                ));
            },
            _ => {
                return Err(ConfigurationError::invalid(
                    &path,
                    format!(
                        "profile '{profile_id}' defines multiple \
                         target tables; expected exactly one"
                    ),
                ));
            },
        };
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
            Coder {
                target,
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
) -> Result<Option<AdapterLaunchRecord>, ConfigurationError> {
    let Some(raw_name) = adapter_name else {
        if !arguments.is_empty() {
            return Err(ConfigurationError::invalid(
                path,
                format!(
                    "profile '{profile_id}' declares [arguments] \
                     without an adapter registration"
                ),
            ));
        }
        return Ok(None);
    };
    let name = normalize_field(raw_name);
    if name.is_empty() {
        return Err(ConfigurationError::invalid(
            path,
            format!(
                "profile '{profile_id}' adapter registration name                  must be non-empty"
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
    Ok(Some(AdapterLaunchRecord {
        registration: name.to_string(),
        executable: registration.executable.clone(),
        arguments: arguments
            .iter()
            .map(|(key, value)| NameValueEntry {
                name: key.clone(),
                value: value.clone(),
            })
            .collect(),
    }))
}
