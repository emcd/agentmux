use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use super::{
    BUNDLE_SCHEMA_VERSION, ConfigurationError, ConfigurationRoots,
    POLICIES_SCHEMA_VERSION,
    fields::{
        canonicalize_best_effort, normalize_field,
        normalize_global_session_id, validate_bundle_groups,
        validate_bundle_name, validate_format_version, validate_project_name,
        validate_project_name_from, validate_session_id,
    },
    paths::{
        bundle_configuration_path, coders_configuration_path,
        effective_bundle_definitions, policies_configuration_path,
        tui_configuration_path, ui_configuration_path,
    },
    raw::{
        Coder, CoderTarget, RawBundleFile, RawCoder, RawCodersFile,
        RawPoliciesFile, RawUiFile, RawUsersFile, RawUsersSession,
    },
    roots::LAYER_SEPARATOR,
    targets::{
        ProjectNameInputs, build_session_target, compile_profile_adapter,
        select_marker_session_type, validate_acp_target,
        validate_environment_entries, validate_pty_target,
        validate_tmux_target,
    },
    types::{
        BringUpContext, BundleConfiguration, BundleGroupMembership,
        BundleMember, CONFIGURATION_DIRECTORY_ENVIRONMENT_VARIABLE,
        LayerRepresentationFault, NameValueEntry,
        STATE_DIRECTORY_ENVIRONMENT_VARIABLE, TuiConfiguration, TuiSession,
        UiConfiguration,
    },
};

use super::bindings::validate_binding_group;
use crate::tui::{color_scheme_def, color_scheme_names};

/// Loads bundle-group membership metadata for configured bundles.
///
/// # Errors
///
/// Returns `ConfigurationError` for malformed bundle files and I/O failures.
pub fn load_bundle_group_memberships(
    configuration_roots: &ConfigurationRoots,
) -> Result<Vec<BundleGroupMembership>, ConfigurationError> {
    let definitions = effective_bundle_definitions(configuration_roots)?;
    let mut memberships = Vec::with_capacity(definitions.len());
    // Keyed by identifier and ordered by it, so a bundle only one layer defines
    // is enumerated, and a definition shadowing one of the same identifier in a
    // later layer is enumerated once, at the path that supplied it.
    for (bundle_name, bundle_path) in definitions {
        let bundle_raw =
            fs::read_to_string(&bundle_path).map_err(|source| {
                ConfigurationError::io(
                    format!("read {}", bundle_path.display()),
                    source,
                )
            })?;
        let bundle_file = toml::from_str::<RawBundleFile>(&bundle_raw)
            .map_err(|source| ConfigurationError::InvalidConfiguration {
                path: bundle_path.clone(),
                message: source.to_string(),
            })?;
        validate_format_version(
            bundle_file.format_version,
            BUNDLE_SCHEMA_VERSION,
            &bundle_path,
        )?;
        if bundle_file.sessions.is_empty() {
            continue;
        }
        let groups =
            validate_bundle_groups(&bundle_file.groups, &bundle_path)?;
        memberships.push(BundleGroupMembership {
            bundle_name,
            autostart: bundle_file.autostart,
            groups,
        });
    }
    Ok(memberships)
}

/// Loads one bundle configuration and applies schema validation.
///
/// # Errors
///
/// Returns `ConfigurationError` for unknown bundles, invalid schema, and I/O.
pub fn load_bundle_configuration(
    configuration_roots: &ConfigurationRoots,
    bundle_name: &str,
) -> Result<BundleConfiguration, ConfigurationError> {
    // The bundle id renders raw into command templates, so its shell-safe
    // grammar is proven before any path resolution: the resolvers join the
    // unvalidated value into `bundles/{name}.toml` and probe layered
    // filesystem candidates. The diagnostic path below is assembled only
    // for error context and never probed.
    validate_bundle_name(
        bundle_name,
        &PathBuf::from(format!("bundles/{bundle_name}.toml")),
    )?;

    let coders_path = coders_configuration_path(configuration_roots)?;
    let bundle_path =
        bundle_configuration_path(configuration_roots, bundle_name)?;

    if !bundle_path.exists() {
        return Err(ConfigurationError::UnknownBundle {
            bundle_name: bundle_name.to_string(),
            path: bundle_path,
        });
    }

    // `coders.toml` is optional when execution profiles carry the
    // bundle: legacy coders normalize to adapter-less profiles, so a
    // profiles-only deployment needs no coders file at all. Absence
    // is genuine absence only — the effective path exists solely
    // when a layer supplies the file, and a supplied-but-unreadable
    // file faults below rather than falling through.
    let coders_raw = if coders_path.exists() {
        fs::read_to_string(&coders_path).map_err(|source| {
            ConfigurationError::io(
                format!("read {}", coders_path.display()),
                source,
            )
        })?
    } else {
        String::new()
    };
    let bundle_raw = fs::read_to_string(&bundle_path).map_err(|source| {
        ConfigurationError::io(
            format!("read {}", bundle_path.display()),
            source,
        )
    })?;

    let coders_file = if coders_raw.is_empty() {
        RawCodersFile {
            format_version: BUNDLE_SCHEMA_VERSION,
            coders: Vec::new(),
        }
    } else {
        toml::from_str::<RawCodersFile>(&coders_raw).map_err(|source| {
            ConfigurationError::InvalidConfiguration {
                path: coders_path.clone(),
                message: source.to_string(),
            }
        })?
    };
    let bundle_file =
        toml::from_str::<RawBundleFile>(&bundle_raw).map_err(|source| {
            ConfigurationError::InvalidConfiguration {
                path: bundle_path.clone(),
                message: source.to_string(),
            }
        })?;

    validate_loaded_configuration(
        bundle_name,
        coders_file,
        &coders_path,
        bundle_file,
        &bundle_path,
        configuration_roots,
    )
}

/// Loads global user configuration from `<config-root>/users.toml`.
///
/// # Errors
///
/// Returns `ConfigurationError` when the file exists but is malformed.
pub fn load_tui_configuration(
    configuration_roots: &ConfigurationRoots,
) -> Result<Option<TuiConfiguration>, ConfigurationError> {
    load_tui_configuration_file(&tui_configuration_path(configuration_roots)?)
}

/// Loads global user configuration from an explicit file path.
///
/// # Errors
///
/// Returns `ConfigurationError` when the file exists but is malformed.
pub fn load_tui_configuration_file(
    path: &Path,
) -> Result<Option<TuiConfiguration>, ConfigurationError> {
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(path).map_err(|source| {
        ConfigurationError::io(format!("read {}", path.display()), source)
    })?;
    let parsed = toml::from_str::<RawUsersFile>(&raw).map_err(|source| {
        ConfigurationError::InvalidConfiguration {
            path: path.to_path_buf(),
            message: source.to_string(),
        }
    })?;

    let default_session = parsed
        .default_session
        .as_deref()
        .map(normalize_field)
        .filter(|value| !value.is_empty())
        .map(|value| normalize_global_session_id(path, value))
        .transpose()?;
    let sessions = validate_tui_sessions(parsed.sessions, path)?;

    Ok(Some(TuiConfiguration {
        default_session,
        sessions,
    }))
}

/// Loads UI-surface configuration from `<config-root>/ui.toml`.
///
/// UI-surface defaults (currently `default-bundle`) are read-only operator
/// preferences, kept separate from the `users.toml` identity/policy file. A
/// missing `ui.toml` resolves to `Ok(None)` (no configured defaults); a
/// malformed file fails fast with a structured error naming the path.
///
/// # Errors
///
/// Returns `ConfigurationError` when the file exists but is malformed.
pub fn load_ui_configuration(
    configuration_roots: &ConfigurationRoots,
) -> Result<Option<UiConfiguration>, ConfigurationError> {
    let path = ui_configuration_path(configuration_roots)?;
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&path).map_err(|source| {
        ConfigurationError::io(format!("read {}", path.display()), source)
    })?;
    let parsed = toml::from_str::<RawUiFile>(&raw).map_err(|source| {
        ConfigurationError::InvalidConfiguration {
            path: path.clone(),
            message: source.to_string(),
        }
    })?;

    let default_bundle = parsed
        .default_bundle
        .as_deref()
        .map(normalize_field)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);

    let bindings = parsed
        .bindings
        .map(|raw| validate_binding_group(&raw, &path))
        .transpose()?;

    Ok(Some(UiConfiguration {
        default_bundle,
        color_scheme: parsed.color_scheme,
        bindings,
    }))
}

/// Validates a configured color-scheme name against the built-ins the TUI
/// ships, returning the canonical name it denotes.
///
/// Checked at the consuming edges — TUI launch and intentional pre-flight —
/// rather than in [`load_ui_configuration`], so one-shot commands that only
/// read neighboring `ui.toml` keys (default bundle, bindings) never fail on
/// a scheme they do not use. An empty or whitespace-only name is refused
/// like an unknown one: absence is spelled by omitting the key, not by
/// blanking it, so a blank value is a mistake rather than a default.
///
/// # Errors
///
/// Returns a structured error naming the path and the known built-ins when
/// the name denotes no built-in color scheme.
pub fn validated_ui_color_scheme(
    path: &Path,
    name: &str,
) -> Result<String, ConfigurationError> {
    let trimmed = name.trim();
    if color_scheme_def(trimmed).is_some() {
        return Ok(trimmed.to_string());
    }
    let known = color_scheme_names().join(", ");
    if trimmed.is_empty() {
        return Err(ConfigurationError::invalid(
            path,
            format!(
                "color-scheme must name a built-in color scheme (expected one of: {known})"
            ),
        ));
    }
    Err(ConfigurationError::invalid(
        path,
        format!("unknown color scheme: {trimmed} (expected one of: {known})"),
    ))
}

/// Loads known policy preset identifiers from `<config-root>/policies.toml`.
///
/// # Errors
///
/// Returns `ConfigurationError` when the artifact is missing or malformed.
pub fn load_policy_ids(
    configuration_roots: &ConfigurationRoots,
) -> Result<HashSet<String>, ConfigurationError> {
    let path = policies_configuration_path(configuration_roots)?;
    let raw = fs::read_to_string(&path).map_err(|source| {
        ConfigurationError::io(format!("read {}", path.display()), source)
    })?;
    let parsed =
        toml::from_str::<RawPoliciesFile>(&raw).map_err(|source| {
            ConfigurationError::InvalidConfiguration {
                path: path.clone(),
                message: source.to_string(),
            }
        })?;
    validate_format_version(
        parsed.format_version,
        POLICIES_SCHEMA_VERSION,
        &path,
    )?;

    let mut unique = HashSet::<String>::new();
    for policy in parsed.policies {
        let policy_id = normalize_field(policy.id.as_str());
        if policy_id.is_empty() {
            return Err(ConfigurationError::invalid(
                &path,
                "policy id must be non-empty",
            ));
        }
        if !unique.insert(policy_id.to_string()) {
            return Err(ConfigurationError::invalid(
                &path,
                format!("duplicate policy id '{policy_id}'"),
            ));
        }
    }
    Ok(unique)
}

/// Infers sender session from bundle member working-directory matches.
///
/// # Errors
///
/// Returns `ConfigurationError::AmbiguousSender` when more than one member
/// matches the same directory.
pub fn infer_sender_from_working_directory(
    bundle: &BundleConfiguration,
    working_directory: &Path,
) -> Result<Option<String>, ConfigurationError> {
    let target = canonicalize_best_effort(working_directory);
    let mut matches = Vec::new();

    for member in &bundle.members {
        let Some(member_directory) = member.working_directory.as_ref() else {
            continue;
        };
        if canonicalize_best_effort(member_directory) == target {
            matches.push(member.id.clone());
        }
    }

    match matches.len() {
        0 => Ok(None),
        1 => Ok(matches.pop()),
        _ => Err(ConfigurationError::AmbiguousSender {
            working_directory: target,
            matches,
        }),
    }
}

fn validate_loaded_configuration(
    expected_bundle_name: &str,
    coders_file: RawCodersFile,
    coders_path: &Path,
    bundle_file: RawBundleFile,
    bundle_path: &Path,
    configuration_roots: &ConfigurationRoots,
) -> Result<BundleConfiguration, ConfigurationError> {
    validate_format_version(
        coders_file.format_version,
        BUNDLE_SCHEMA_VERSION,
        coders_path,
    )?;
    validate_format_version(
        bundle_file.format_version,
        BUNDLE_SCHEMA_VERSION,
        bundle_path,
    )?;

    let coders = validate_coders(coders_file.coders, coders_path)?;
    // Execution profiles are the supervised route, kept in their
    // own descriptor map: a profile session resolves to the generic
    // adapter target with a per-member compiled launch record,
    // while coders.toml stays the isolated legacy in-process route
    // until its retirement. The same id in both sources refuses
    // inside profile validation.
    let legacy_ids: HashSet<String> = coders.keys().cloned().collect();
    let registry =
        super::profiles::load_adapter_registry(configuration_roots)?;
    let profiles = super::profiles::validate_profiles(
        configuration_roots,
        &registry,
        &legacy_ids,
    )?;
    if coders.is_empty() && profiles.is_empty() {
        return Err(ConfigurationError::invalid(
            coders_path,
            "configuration must define at least one coder or profile",
        ));
    }
    let groups = validate_bundle_groups(&bundle_file.groups, bundle_path)?;
    validate_environment_entries(
        &bundle_file.environment,
        bundle_path,
        &format!("bundle '{expected_bundle_name}'"),
    )?;
    let bundle_project_name_from = bundle_file
        .project_name_from
        .as_deref()
        .map(normalize_field);
    if let Some(rule) = bundle_project_name_from {
        validate_project_name_from(
            rule,
            bundle_path,
            &format!("bundle '{expected_bundle_name}' project-name-from"),
        )?;
    }

    if bundle_file.sessions.is_empty() {
        return Err(ConfigurationError::invalid(
            bundle_path,
            "sessions must contain at least one session",
        ));
    }

    let mut session_ids = HashSet::new();
    let mut session_names = HashSet::new();
    let mut members = Vec::with_capacity(bundle_file.sessions.len());

    for session in &bundle_file.sessions {
        let session_id = normalize_field(session.id.as_str());
        if session_id.is_empty() {
            return Err(ConfigurationError::invalid(
                bundle_path,
                "session id must be non-empty",
            ));
        }
        validate_session_id(bundle_path, session_id)?;
        if !session_ids.insert(session_id.to_string()) {
            return Err(ConfigurationError::invalid(
                bundle_path,
                format!("duplicate session id '{session_id}'"),
            ));
        }

        let session_name = session
            .name
            .as_deref()
            .map(normalize_field)
            .filter(|value| !value.is_empty());
        if let Some(session_name) = session_name
            && !session_names.insert(session_name.to_string())
        {
            return Err(ConfigurationError::invalid(
                bundle_path,
                format!("duplicate session name '{session_name}'"),
            ));
        }

        if session.directory.as_os_str().is_empty() {
            return Err(ConfigurationError::invalid(
                bundle_path,
                format!("session '{session_id}' directory must be non-empty"),
            ));
        }
        // Presence-preserving normalization: a declared key stays declared
        // even when blank, so eager validation rejects it instead of the
        // session silently falling through to another resolution source.
        let project_name =
            session.project_name.as_deref().map(normalize_field);
        let session_project_name_from =
            session.project_name_from.as_deref().map(normalize_field);
        if project_name.is_some() && session_project_name_from.is_some() {
            return Err(ConfigurationError::invalid(
                bundle_path,
                format!(
                    "session '{session_id}' declares both project-name and \
                     project-name-from; only one may govern"
                ),
            ));
        }
        if let Some(value) = project_name {
            validate_project_name(
                value,
                bundle_path,
                &format!("session '{session_id}' project-name"),
            )?;
        }
        if let Some(rule) = session_project_name_from {
            validate_project_name_from(
                rule,
                bundle_path,
                &format!("session '{session_id}' project-name-from"),
            )?;
        }

        let policy_id = session
            .policy
            .as_deref()
            .map(normalize_field)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string);

        let project = ProjectNameInputs {
            explicit: project_name,
            session_rule: session_project_name_from,
            bundle_rule: bundle_project_name_from,
            bundle_id: expected_bundle_name,
        };
        let (target, coder_session_id, profile_descriptor) =
            build_session_target(
                session,
                &coders,
                &profiles,
                coders_path,
                bundle_path,
                session_id,
                &project,
            )?;

        validate_environment_entries(
            &session.environment,
            bundle_path,
            &format!("session '{session_id}'"),
        )?;

        // Merge the three environment layers once at load. `build_session_target`
        // has already validated that a coder-backed session's coder resolves, so
        // this lookup cannot miss for a coder session; coder-less members simply
        // carry an empty coder layer.
        let referenced_id = session
            .coder
            .as_deref()
            .or(session.profile.as_deref())
            .map(normalize_field)
            .filter(|descriptor_id| !descriptor_id.is_empty());
        let coder_environment: &[super::types::NameValueEntry] =
            match (&profile_descriptor, referenced_id) {
                (Some(descriptor), _) => descriptor.environment.as_slice(),
                (None, Some(id)) => coders
                    .get(id)
                    .map(|coder| coder.environment.as_slice())
                    .unwrap_or_default(),
                (None, None) => &[],
            };
        // Render once, exactly here: the shared profile stays
        // immutable and the member carries its compiled launch
        // record (fresh/resume resolved before expansion, each
        // argument rendered by its registration-declared kind).
        // Launch consumes the resolved pairs verbatim.
        let adapter = match &profile_descriptor {
            Some(descriptor) => Some(compile_profile_adapter(
                &descriptor.adapter,
                session,
                coder_session_id.as_deref(),
                &project,
                bundle_path,
                session_id,
            )?),
            None => None,
        };
        let mut environment = merge_environment(
            coder_environment,
            &bundle_file.environment,
            &session.environment,
        );
        // Stamped after the operator-declared layers merge, so an
        // operator-declared entry of the same name survives. Targets which
        // spawn no agent carry no context, since nothing would inherit it.
        if target.spawns_agent() {
            stamp_context_environment(
                &mut environment,
                &BringUpContext {
                    bundle_name: expected_bundle_name,
                    session_id,
                    configuration_roots,
                },
                bundle_path,
            )?;
        }

        members.push(BundleMember {
            id: session_id.to_string(),
            name: session_name.map(ToString::to_string),
            working_directory: Some(session.directory.clone()),
            target,
            coder_session_id,
            policy_id,
            environment,
            adapter,
        });
    }

    Ok(BundleConfiguration {
        schema_version: BUNDLE_SCHEMA_VERSION.to_string(),
        bundle_name: expected_bundle_name.to_string(),
        autostart: bundle_file.autostart,
        groups,
        members,
    })
}

fn validate_tui_sessions(
    sessions: Vec<RawUsersSession>,
    path: &Path,
) -> Result<Vec<TuiSession>, ConfigurationError> {
    let mut unique = HashSet::<String>::new();
    let mut validated = Vec::<TuiSession>::with_capacity(sessions.len());
    for session in sessions {
        let selector_id = normalize_field(session.id.as_str());
        if selector_id.is_empty() {
            return Err(ConfigurationError::invalid(
                path,
                "users session id must be non-empty",
            ));
        }
        let canonical_id = normalize_global_session_id(path, selector_id)?;
        if !unique.insert(canonical_id.clone()) {
            return Err(ConfigurationError::invalid(
                path,
                format!("duplicate users session id '{canonical_id}'"),
            ));
        }

        let policy_id = normalize_field(session.policy.as_str());
        if policy_id.is_empty() {
            return Err(ConfigurationError::invalid(
                path,
                format!(
                    "users session '{canonical_id}' policy must be non-empty"
                ),
            ));
        }
        let session_type = select_marker_session_type(
            session.ui.is_some(),
            session.pubsub.is_some(),
            path,
            canonical_id.as_str(),
        )?;
        let name = session
            .name
            .as_deref()
            .map(normalize_field)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string);

        validated.push(TuiSession {
            id: canonical_id,
            name,
            policy: policy_id.to_string(),
            session_type,
        });
    }
    Ok(validated)
}

fn validate_coders(
    coders: Vec<RawCoder>,
    coders_path: &Path,
) -> Result<HashMap<String, Coder>, ConfigurationError> {
    // Emptiness is judged by the caller after profiles merge: a
    // profiles-only deployment legitimately carries no coders.
    let mut unique = HashMap::new();
    for coder in coders {
        let coder_id = normalize_field(coder.id.as_str());
        if coder_id.is_empty() {
            return Err(ConfigurationError::invalid(
                coders_path,
                "coder id must be non-empty",
            ));
        }
        if unique.contains_key(coder_id) {
            return Err(ConfigurationError::invalid(
                coders_path,
                format!("duplicate coder id '{coder_id}'"),
            ));
        }

        let target = match (coder.tmux, coder.acp, coder.pty) {
            (Some(tmux), None, None) => CoderTarget::Tmux(
                validate_tmux_target(tmux, coders_path, coder_id)?,
            ),
            (None, Some(acp), None) => CoderTarget::Acp(validate_acp_target(
                acp,
                coders_path,
                coder_id,
            )?),
            (None, None, Some(pty)) => CoderTarget::Pty(validate_pty_target(
                pty,
                coders_path,
                coder_id,
            )?),
            (None, None, None) => {
                return Err(ConfigurationError::invalid(
                    coders_path,
                    format!(
                        "coder '{coder_id}' must define exactly one target table ([coders.tmux], [coders.acp], or [coders.pty])"
                    ),
                ));
            },
            _ => {
                return Err(ConfigurationError::invalid(
                    coders_path,
                    format!(
                        "coder '{coder_id}' defines multiple target tables; expected exactly one"
                    ),
                ));
            },
        };

        validate_environment_entries(
            &coder.environment,
            coders_path,
            &format!("coder '{coder_id}'"),
        )?;

        unique.insert(
            coder_id.to_string(),
            Coder {
                target,
                environment: coder.environment,
            },
        );
    }

    Ok(unique)
}

/// Merges the coder, bundle, and session environment layers into the effective
/// environment for one member. Precedence is per-variable, most-specific-wins
/// (session > bundle > coder); non-colliding names union across the layers.
/// Declaration order is preserved: a name keeps the position of its first
/// appearance (coder, then new bundle names, then new session names), while a
/// more-specific layer overrides the value in place.
fn merge_environment(
    coder: &[NameValueEntry],
    bundle: &[NameValueEntry],
    session: &[NameValueEntry],
) -> Vec<NameValueEntry> {
    let mut merged: Vec<NameValueEntry> = Vec::new();
    for layer in [coder, bundle, session] {
        for entry in layer {
            if let Some(existing) =
                merged.iter_mut().find(|current| current.name == entry.name)
            {
                existing.value = entry.value.clone();
            } else {
                merged.push(entry.clone());
            }
        }
    }
    merged
}

/// Injects the spawning relay's `state_root` into a member's merged spawn
/// `environment`, overwriting any value already present.
///
/// This is the one exception to the upsert-if-absent rule
/// [`stamp_context_environment`] implements, and the asymmetry follows from
/// what the variable addresses. Bundle and session name an identity a member
/// may legitimately assert. This one names the relay the member is a child of,
/// so an operator-declared or blank value does not override a preference — it
/// breaks the rendezvous, sending the child to a relay that did not spawn it
/// while the one that did waits for a client that never arrives. A member of
/// one relay reaching another is expressed by configured peers instead.
///
/// Injected at spawn rather than at load because the value belongs to the relay
/// performing the spawn, not to the configuration being loaded; load-time
/// injection would have to re-derive it, which is what propagation exists to
/// prevent.
pub fn inject_spawn_state_directory(
    environment: &mut Vec<NameValueEntry>,
    state_root: &Path,
) {
    let value = state_root.display().to_string();
    if let Some(entry) = environment
        .iter_mut()
        .find(|entry| entry.name == STATE_DIRECTORY_ENVIRONMENT_VARIABLE)
    {
        entry.value = value;
        return;
    }
    environment.push(NameValueEntry {
        name: STATE_DIRECTORY_ENVIRONMENT_VARIABLE.to_string(),
        value,
    });
}

/// Upserts-if-absent each entry of a bring-up `context` into a member's merged
/// spawn `environment`. An operator-declared entry of the same name is left
/// untouched, so declaring one of these names in configuration overrides what
/// bring-up would otherwise supply.
///
/// A value is rendered only once its name is known to be absent. The order is
/// load-bearing for the layer list, whose render can fail: a member that
/// declares the variable keeps its own value and must not be rejected for a
/// list it never receives.
///
/// # Errors
///
/// Returns [`ConfigurationError::InvalidConfiguration`] when a value this
/// member would receive cannot be represented in its environment form.
fn stamp_context_environment(
    environment: &mut Vec<NameValueEntry>,
    context: &BringUpContext<'_>,
    bundle_path: &Path,
) -> Result<(), ConfigurationError> {
    for (name, value) in context.environment_entries() {
        if environment.iter().any(|entry| entry.name == name) {
            continue;
        }
        let value = value.render().map_err(|unrepresentable| {
            let cause = match unrepresentable.fault {
                LayerRepresentationFault::NotUnicode => {
                    "is not valid Unicode, and the environment carries text".to_string()
                }
                LayerRepresentationFault::HoldsSeparator => {
                    format!("contains '{LAYER_SEPARATOR}', which separates two layers once joined")
                }
            };
            ConfigurationError::invalid(
                bundle_path,
                format!(
                    "configuration layer '{}' {cause}, so the layer list cannot be expressed \
                     faithfully in {} for a member which does not declare its own; it is \
                     reported rather than approximated, because an approximation would send \
                     the member to a directory this relay did not read",
                    unrepresentable.layer.display(),
                    CONFIGURATION_DIRECTORY_ENVIRONMENT_VARIABLE
                ),
            )
        })?;
        environment.push(NameValueEntry {
            name: name.to_string(),
            value,
        });
    }
    Ok(())
}
