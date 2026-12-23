use std::{collections::HashMap, path::Path};

use std::collections::BTreeMap;

use crate::configuration::{
    ConfigurationError,
    fields::{normalize_field, normalize_optional},
    raw::{
        Coder, CoderTarget, ProfileDescriptor, RawSession,
        ResolvedProfileAdapter, TemplateKind,
    },
    types::{
        AcpTargetConfiguration, AdapterLaunchRecord, NameValueEntry,
        PtyTargetConfiguration, SessionType, TargetConfiguration,
        TmuxTargetConfiguration,
    },
};

use super::{
    template::{
        ProjectNameInputs, ProjectNameSource, render_command_template,
        render_scalar_template,
    },
    validation::{
        prompt_readiness_from_pty_target, prompt_readiness_from_tmux_target,
    },
};

/// Renders the chosen coder command for one session, pairing the declared
/// directory with the normalized project-name inputs for lazy derivation.
fn render_session_command(
    command_template: &str,
    coder_session_id: Option<&str>,
    session: &RawSession,
    project: &ProjectNameInputs<'_>,
    bundle_path: &Path,
    session_id: &str,
) -> Result<String, ConfigurationError> {
    let source = ProjectNameSource {
        explicit: project.explicit,
        session_rule: project.session_rule,
        bundle_rule: project.bundle_rule,
        bundle_id: project.bundle_id,
        directory: &session.directory,
    };
    render_command_template(
        command_template,
        coder_session_id,
        &source,
        bundle_path,
        session_id,
    )
}
/// Resolves a bundle member's validated delivery target.
///
/// A session is coder-backed when it carries a `coder` reference; its transport
/// is derived from that coder's descriptor. Coder-less sessions declare exactly
/// one of the `[sessions.ui]` or `[sessions.pubsub]` markers.
pub(in crate::configuration) fn build_session_target(
    session: &RawSession,
    coders: &HashMap<String, Coder>,
    profiles: &HashMap<String, ProfileDescriptor>,
    coders_path: &Path,
    bundle_path: &Path,
    session_id: &str,
    project: &ProjectNameInputs<'_>,
) -> Result<
    (
        TargetConfiguration,
        Option<String>,
        Option<ProfileDescriptor>,
    ),
    ConfigurationError,
> {
    let kind = select_session_kind(
        session.coder.is_some(),
        session.profile.is_some(),
        session.ui.is_some(),
        session.pubsub.is_some(),
        bundle_path,
        session_id,
    )?;
    match kind {
        SessionKind::Coder => {
            let coder_session_id =
                normalize_optional(session.coder_session_id.as_deref());
            let (reference, noun) =
                (session.coder.as_deref().unwrap_or_default(), "coder");
            let coder = resolve_session_coder(
                reference,
                noun,
                coders,
                bundle_path,
                session_id,
            )?;
            match &coder.target {
                CoderTarget::Tmux(tmux_target) => {
                    let command_template = if coder_session_id.is_some() {
                        tmux_target.resume_command.as_str()
                    } else {
                        tmux_target.initial_command.as_str()
                    };
                    let start_command = render_session_command(
                        command_template,
                        coder_session_id.as_deref(),
                        session,
                        project,
                        bundle_path,
                        session_id,
                    )?;
                    let prompt_readiness = prompt_readiness_from_tmux_target(
                        tmux_target,
                        coders_path,
                        session_id,
                    )?;
                    Ok((
                        TargetConfiguration::Tmux(TmuxTargetConfiguration {
                            start_command,
                            prompt_readiness,
                        }),
                        coder_session_id,
                        None,
                    ))
                },
                CoderTarget::Acp(acp_target) => Ok((
                    TargetConfiguration::Acp(AcpTargetConfiguration {
                        channel: acp_target.channel,
                        command: acp_target.command.clone(),
                        url: acp_target.url.clone(),
                        headers: acp_target.headers.clone(),
                    }),
                    coder_session_id,
                    None,
                )),
                CoderTarget::Pty(pty_target) => {
                    let command_template = if coder_session_id.is_some() {
                        pty_target.resume_command.as_str()
                    } else {
                        pty_target.initial_command.as_str()
                    };
                    let start_command = render_session_command(
                        command_template,
                        coder_session_id.as_deref(),
                        session,
                        project,
                        bundle_path,
                        session_id,
                    )?;
                    let prompt_readiness = prompt_readiness_from_pty_target(
                        pty_target,
                        coders_path,
                        session_id,
                    )?;
                    Ok((
                        TargetConfiguration::Pty(PtyTargetConfiguration {
                            initial_command: start_command.clone(),
                            resume_command: start_command,
                            prompt_readiness,
                            cols: pty_target.cols.unwrap_or(120),
                            rows: pty_target.rows.unwrap_or(40),
                            term_protocol: pty_target
                                .term_protocol
                                .unwrap_or_default(),
                        }),
                        coder_session_id,
                        None,
                    ))
                },
            }
        },
        SessionKind::Profile => {
            // The generic supervised target: no transport
            // configuration rides the member target — the compiled
            // launch record (rendered by the loaders from the
            // returned descriptor) holds the whole contract.
            // The native session handle is preserved separately:
            // it selected the fresh/resume source before expansion.
            let coder_session_id =
                normalize_optional(session.coder_session_id.as_deref());
            let reference = session.profile.as_deref().unwrap_or_default();
            let descriptor = resolve_session_profile(
                reference,
                profiles,
                bundle_path,
                session_id,
            )?;
            Ok((
                TargetConfiguration::Adapter,
                coder_session_id,
                Some(descriptor.clone()),
            ))
        },
        SessionKind::Ui => {
            reject_coder_session_id(session, bundle_path, session_id)?;
            Ok((TargetConfiguration::Ui, None, None))
        },
        SessionKind::Pubsub => {
            reject_coder_session_id(session, bundle_path, session_id)?;
            Ok((TargetConfiguration::Pubsub, None, None))
        },
    }
}

/// Rejects a `coder-session-id` declared on a coder-less session entry.
fn reject_coder_session_id(
    session: &RawSession,
    bundle_path: &Path,
    session_id: &str,
) -> Result<(), ConfigurationError> {
    if session.coder_session_id.is_some() {
        return Err(ConfigurationError::invalid(
            bundle_path,
            format!(
                "coder-less session '{session_id}' must not declare coder-session-id"
            ),
        ));
    }
    Ok(())
}

fn resolve_session_coder<'a>(
    reference: &str,
    noun: &str,
    coders: &'a HashMap<String, Coder>,
    bundle_path: &Path,
    session_id: &str,
) -> Result<&'a Coder, ConfigurationError> {
    let reference_id = normalize_field(reference);
    if reference_id.is_empty() {
        return Err(ConfigurationError::invalid(
            bundle_path,
            format!(
                "session '{session_id}' {noun} reference must be non-empty"
            ),
        ));
    }
    coders.get(reference_id).ok_or_else(|| {
        ConfigurationError::invalid(
            bundle_path,
            format!(
                "session '{session_id}' references unknown {noun} \
                 '{reference_id}'"
            ),
        )
    })
}

/// The declared shape of a bundle session: coder-backed, or one of the
/// coder-less marker types.
#[derive(Clone, Copy)]
enum SessionKind {
    Coder,
    Profile,
    Ui,
    Pubsub,
}

/// Selects the single declared session kind, rejecting a session that declares
/// neither a coder reference nor a coder-less marker, or more than one.
fn select_session_kind(
    has_coder: bool,
    has_profile: bool,
    has_ui: bool,
    has_pubsub: bool,
    path: &Path,
    session_id: &str,
) -> Result<SessionKind, ConfigurationError> {
    if has_coder && has_profile {
        return Err(ConfigurationError::invalid(
            path,
            format!(
                "session '{session_id}' declares both coder and \
                 profile references; expected exactly one descriptor \
                 reference"
            ),
        ));
    }
    let declared = [
        (has_coder, SessionKind::Coder),
        (has_profile, SessionKind::Profile),
        (has_ui, SessionKind::Ui),
        (has_pubsub, SessionKind::Pubsub),
    ];
    let present: Vec<SessionKind> = declared
        .into_iter()
        .filter_map(|(declared, kind)| declared.then_some(kind))
        .collect();
    match present.as_slice() {
        [kind] => Ok(*kind),
        [] => Err(ConfigurationError::invalid(
            path,
            format!(
                "session '{session_id}' must declare a coder or profile reference or exactly one \
                 coder-less session-type subtable ([sessions.ui] or [sessions.pubsub])"
            ),
        )),
        _ => Err(ConfigurationError::invalid(
            path,
            format!(
                "session '{session_id}' declares multiple session types; expected a coder or \
                 profile reference or exactly one of [sessions.ui] or [sessions.pubsub]"
            ),
        )),
    }
}

/// Selects the session type for a global user, which is always coder-less.
pub(in crate::configuration) fn select_marker_session_type(
    has_ui: bool,
    has_pubsub: bool,
    path: &Path,
    session_id: &str,
) -> Result<SessionType, ConfigurationError> {
    match (has_ui, has_pubsub) {
        (true, false) => Ok(SessionType::Ui),
        (false, true) => Ok(SessionType::Pubsub),
        (false, false) => Err(ConfigurationError::invalid(
            path,
            format!(
                "users session '{session_id}' must declare exactly one session-type \
                 subtable ([sessions.ui] or [sessions.pubsub])"
            ),
        )),
        (true, true) => Err(ConfigurationError::invalid(
            path,
            format!(
                "users session '{session_id}' declares multiple session-type subtables; \
                 expected exactly one"
            ),
        )),
    }
}

/// Resolves a session's profile descriptor by normalized reference.
fn resolve_session_profile<'a>(
    reference: &str,
    profiles: &'a HashMap<String, ProfileDescriptor>,
    bundle_path: &Path,
    session_id: &str,
) -> Result<&'a ProfileDescriptor, ConfigurationError> {
    let reference_id = normalize_field(reference);
    if reference_id.is_empty() {
        return Err(ConfigurationError::invalid(
            bundle_path,
            format!(
                "session '{session_id}' profile reference must be non-empty"
            ),
        ));
    }
    profiles.get(reference_id).ok_or_else(|| {
        ConfigurationError::invalid(
            bundle_path,
            format!(
                "session '{session_id}' references unknown profile \
                 '{reference_id}'"
            ),
        )
    })
}

/// Compiles one member's launch record from its shared profile
/// resolution: conditional fresh/resume sources select BEFORE any
/// expansion (by the member's native session handle), then each
/// effective argument renders once by its registration-declared
/// template kind — scalar raw substitution within one argv value,
/// command placement/quoting, or literal passthrough. Single
/// pass: substituted bytes are never rescanned. Launch consumes
/// the resolved pairs verbatim; nothing re-expands later.
pub(in crate::configuration) fn compile_profile_adapter(
    resolved: &ResolvedProfileAdapter,
    session: &RawSession,
    native_session_id: Option<&str>,
    project: &ProjectNameInputs<'_>,
    bundle_path: &Path,
    session_id: &str,
) -> Result<AdapterLaunchRecord, ConfigurationError> {
    let source = ProjectNameSource {
        explicit: project.explicit,
        session_rule: project.session_rule,
        bundle_rule: project.bundle_rule,
        bundle_id: project.bundle_id,
        directory: &session.directory,
    };
    let kind_of = |key: &str| {
        resolved
            .argument_templates
            .get(key)
            .copied()
            .unwrap_or(TemplateKind::Literal)
    };
    let mut effective: BTreeMap<String, (String, TemplateKind)> = resolved
        .authored_arguments
        .iter()
        .map(|(key, value)| (key.clone(), (value.clone(), kind_of(key))))
        .collect();
    for conditional in &resolved.conditional_arguments {
        let selected = if native_session_id.is_some()
            && resolved
                .authored_arguments
                .contains_key(&conditional.resume)
        {
            &conditional.resume
        } else {
            &conditional.fresh
        };
        let selected_kind = kind_of(selected);
        let selected_value =
            resolved.authored_arguments.get(selected).cloned();
        effective.remove(&conditional.fresh);
        effective.remove(&conditional.resume);
        if let Some(value) = selected_value {
            effective.insert(
                conditional.destination.clone(),
                (value, selected_kind),
            );
        }
    }
    let mut arguments = Vec::with_capacity(effective.len());
    for (key, (value, kind)) in &effective {
        // Declared-optional arguments whose active placeholder is
        // the member's native session handle resolve to omission
        // when the member carries none (e.g. an optional
        // --agent-session-id on a fresh ACP session). Undeclared
        // keys keep the refuse-on-missing rule.
        if native_session_id.is_none()
            && matches!(kind, TemplateKind::Scalar | TemplateKind::Command)
            && resolved.optional_arguments.contains(key)
            && value.contains("{{coder-session-id}}")
        {
            continue;
        }
        let rendered = match kind {
            TemplateKind::Literal => value.clone(),
            TemplateKind::Scalar => render_scalar_template(
                value,
                native_session_id,
                &source,
                bundle_path,
                session_id,
            )
            .map_err(|error| attribute_argument(error, session_id, key))?,
            TemplateKind::Command => render_command_template(
                value,
                native_session_id,
                &source,
                bundle_path,
                session_id,
            )
            .map_err(|error| attribute_argument(error, session_id, key))?,
        };
        arguments.push(NameValueEntry {
            name: key.clone(),
            value: rendered,
        });
    }
    Ok(AdapterLaunchRecord {
        registration: resolved.registration.clone(),
        executable: resolved.executable.clone(),
        arguments,
        payload_format: resolved.payload_format,
        payload_sweep_required: resolved.payload_sweep_required,
    })
}

/// Attributes a render failure to the argument key being compiled.
fn attribute_argument(
    error: ConfigurationError,
    session_id: &str,
    key: &str,
) -> ConfigurationError {
    match error {
        ConfigurationError::InvalidConfiguration { path, message } => {
            ConfigurationError::invalid(
                &path,
                format!("session '{session_id}' argument '{key}': {message}"),
            )
        },
        other => other,
    }
}
