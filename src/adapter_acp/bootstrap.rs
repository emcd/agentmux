//! Ordered ACP bootstrap inside the adapter.
//!
//! Launch the agent child, publish the generation fencing surface
//! before the first protocol request, `initialize` with capabilities
//! negotiation, session select (configured id, else hydrated id, else
//! new), prompt-capability gate — then hand the live session to the
//! turn driver. Failures carry the frozen bootstrap taxonomy so the
//! supervisor keys its retry decision on codes, never prose.
//!
//! Resume custody follows the supervision contract: the supervisor
//! owns the resume store bytes and serves hydration at bind (the hello
//! result's snapshot blob, from which the adapter extracts its session
//! id). The adapter never reads a state dir and never mints principal
//! authority; `hydrated_session_id` arrives already extracted by the
//! persist layer (slice 6 wires the blob parse).

use std::{path::Path, time::Duration};

use serde_json::Value;

use super::agent::{AgentLaunch, AgentPipe, AgentRequestError};

/// Bound on each bootstrap request (initialize, session/new,
/// session/load): an agent child that never replies must not pin the
/// requesting thread. ACP-profile default informing the timeout
/// schema, not a universal wire constant.
pub const BOOTSTRAP_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Capability-gap detected at bootstrap; respawn cannot resolve it.
pub const CODE_MISSING_CAPABILITY: &str = "validation_missing_acp_capability";
/// Spawn failure rooted in the configured command (missing binary,
/// denied exec); retrying reproduces it.
pub const CODE_SPAWN_PERMANENT: &str = "runtime_acp_spawn_permanent";
/// `initialize` failed.
pub const CODE_INITIALIZE_FAILED: &str = "runtime_acp_initialize_failed";
/// `session/load` failed.
pub const CODE_SESSION_LOAD_FAILED: &str = "runtime_acp_session_load_failed";
/// `session/new` failed.
pub const CODE_SESSION_NEW_FAILED: &str = "runtime_acp_session_new_failed";
/// Everything else at startup (config gaps, transient spawn).
pub const CODE_STARTUP_FAILED: &str = "runtime_startup_failed";

/// A structured bootstrap failure. Permanent failures are conditions
/// respawn cannot resolve; everything else may recover on retry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootstrapError {
    pub code: String,
    pub reason: String,
}

impl BootstrapError {
    /// Permanent failures reproduce identically on retry with the same
    /// binary: a capability gap the agent cannot grow, or a spawn
    /// failure rooted in the configured command.
    #[must_use]
    pub fn is_permanent(&self) -> bool {
        matches!(
            self.code.as_str(),
            CODE_MISSING_CAPABILITY | CODE_SPAWN_PERMANENT
        )
    }
}

/// Agent capabilities read off the `initialize` result. Absent flags
/// read `false`; the `promptSession` fallback accepts a
/// `promptCapabilities` object, matching the agent schema's older
/// shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentCapabilities {
    pub load_session: bool,
    pub prompt_session: bool,
}

impl AgentCapabilities {
    /// Reads capabilities off an `initialize` result object.
    #[must_use]
    pub fn of(result: &Value) -> Self {
        let agent = result.get("agentCapabilities");
        let load_session = agent
            .and_then(|value| value.get("loadSession"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let prompt_session = agent
            .map(|value| {
                value
                    .get("promptSession")
                    .and_then(Value::as_bool)
                    .unwrap_or_else(|| {
                        value
                            .get("promptCapabilities")
                            .is_some_and(Value::is_object)
                    })
            })
            .unwrap_or(false);
        Self {
            load_session,
            prompt_session,
        }
    }
}

/// The live session bootstrap returns: the pipe, its event channel
/// consumer (owned by the caller), and the selected session id.
pub struct BootstrappedSession {
    pub pipe: AgentPipe,
    pub session_id: String,
}

/// Session-select inputs, in precedence order: the configured id
/// (launch flag, supervisor-supplied) wins over the hydrated id
/// (extracted from the supervisor's snapshot blob), which wins over
/// creating a new session.
pub struct SessionSelect {
    pub configured_session_id: Option<String>,
    pub hydrated_session_id: Option<String>,
}

/// Builds the live ACP session: spawn, initialize, capabilities,
/// session select, prompt gate. The generation fencing surface (the
/// pipe's kill handle plus reader cessation) exists from spawn, so a
/// fence can already name the child while `initialize` is still in
/// flight — the step most likely to never return.
pub fn bootstrap_session(
    launch: &AgentLaunch,
    select: &SessionSelect,
    timeout: Duration,
) -> Result<
    (
        BootstrappedSession,
        std::sync::mpsc::Receiver<super::agent::AgentEvent>,
    ),
    BootstrapError,
> {
    let (pipe, events) =
        AgentPipe::spawn(launch).map_err(|error| spawn_failure(&error))?;
    let working_directory = launch.working_directory.clone();
    let result =
        bootstrap_over_pipe(&pipe, &working_directory, select, timeout);
    match result {
        Ok(session_id) => {
            Ok((BootstrappedSession { pipe, session_id }, events))
        },
        Err(error) => {
            pipe.shutdown();
            Err(error)
        },
    }
}

/// Maps a child spawn failure onto the bootstrap taxonomy: a
/// failure rooted in the configured command (missing binary,
/// denied exec) is permanent; everything else is a property of
/// the moment and may recover on retry.
#[must_use]
pub fn spawn_failure(error: &std::io::Error) -> BootstrapError {
    let code = match error.kind() {
        std::io::ErrorKind::NotFound
        | std::io::ErrorKind::PermissionDenied => CODE_SPAWN_PERMANENT,
        _ => CODE_STARTUP_FAILED,
    };
    BootstrapError {
        code: code.to_string(),
        reason: format!("spawn agent child failed: {error}"),
    }
}

/// Runs the bootstrap protocol over an already-spawned pipe: the
/// seam tests (and any supervisor-driven flow holding a live child)
/// use to exercise selection and gating without spawning.
pub fn bootstrap_over_pipe(
    pipe: &AgentPipe,
    working_directory: &Path,
    select: &SessionSelect,
    timeout: Duration,
) -> Result<String, BootstrapError> {
    let initialize = pipe
        .request(
            "initialize",
            serde_json::json!({
                "protocolVersion": super::AGENT_PROTOCOL_VERSION,
                "clientCapabilities": {
                    "fs": {"readTextFile": false, "writeTextFile": false},
                    "terminal": false,
                },
                "clientInfo": {
                    "name": super::AGENT_CLIENT_NAME,
                    "version": env!("CARGO_PKG_VERSION"),
                },
            }),
            timeout,
        )
        .map_err(|error| BootstrapError {
            code: CODE_INITIALIZE_FAILED.to_string(),
            reason: format!(
                "ACP initialize failed: {}",
                request_reason(error)
            ),
        })?;
    let capabilities = AgentCapabilities::of(&initialize);
    let selected = select
        .configured_session_id
        .clone()
        .or_else(|| select.hydrated_session_id.clone());
    let session_id = match selected {
        Some(id) => {
            if !capabilities.load_session {
                return Err(BootstrapError {
                    code: CODE_MISSING_CAPABILITY.to_string(),
                    reason:
                        "ACP agent does not advertise required load capability"
                            .to_string(),
                });
            }
            pipe.request(
                "session/load",
                serde_json::json!({
                    "sessionId": id,
                    "cwd": working_directory.display().to_string(),
                    "mcpServers": [],
                }),
                timeout,
            )
            .map_err(|error| BootstrapError {
                code: CODE_SESSION_LOAD_FAILED.to_string(),
                reason: format!(
                    "ACP session/load failed: {}",
                    request_reason(error)
                ),
            })?;
            id
        },
        None => pipe
            .request(
                "session/new",
                serde_json::json!({
                    "cwd": working_directory.display().to_string(),
                    "mcpServers": [],
                }),
                timeout,
            )
            .map_err(|error| BootstrapError {
                code: CODE_SESSION_NEW_FAILED.to_string(),
                reason: format!(
                    "ACP session/new failed: {}",
                    request_reason(error)
                ),
            })?
            .get("sessionId")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .ok_or_else(|| BootstrapError {
                code: CODE_SESSION_NEW_FAILED.to_string(),
                reason: "ACP session/new response missing result.sessionId"
                    .to_string(),
            })?,
    };
    if !capabilities.prompt_session {
        return Err(BootstrapError {
            code: CODE_MISSING_CAPABILITY.to_string(),
            reason: "ACP agent does not advertise required prompt capability"
                .to_string(),
        });
    }
    Ok(session_id)
}

fn request_reason(error: AgentRequestError) -> String {
    match error {
        AgentRequestError::Failed(reason) => reason,
        AgentRequestError::Timeout(bound) => {
            format!("timed out after {}ms", bound.as_millis())
        },
        AgentRequestError::ConnectionClosed { reason } => reason,
        AgentRequestError::TransportUnavailable { reason } => reason,
    }
}
