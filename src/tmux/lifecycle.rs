//! Tmux session lifecycle primitives: create/query/prune managed sessions and
//! reap the tmux server when no managed sessions remain.
//!
//! These are the low-level building blocks the relay bundle orchestration
//! (reconcile/startup/shutdown, which stays in `relay/lifecycle.rs`) composes.
//! They surface a transport-local [`TmuxLifecycleError`]; relay maps it to its
//! `RelayError` envelope via a `From` impl on the relay side, so this module
//! never depends on `crate::relay`.

use std::{path::Path, thread, time::Duration};

use serde_json::{Value, json};

use crate::configuration::{BundleMember, TargetConfiguration};

use super::pane::{
    CaptureFailure, resolve_active_pane_target, run_tmux_command,
    run_tmux_command_capture, run_tmux_command_capture_staged,
};

const OWNERSHIP_OPTION_NAME: &str = "@agentmux_owned";
const OWNERSHIP_OPTION_VALUE: &str = "1";
const CREATE_MAX_ATTEMPTS: usize = 4;
const CREATE_RETRY_BASE_DELAY_MS: u64 = 35;
const CREATE_RETRY_JITTER_MS: u64 = 35;

/// Canonical error code the relay applies for tmux lifecycle failures. Carried
/// on [`TmuxLifecycleError`] so the relay `From` mapping and any in-tmux detail
/// payloads stay in lockstep.
pub(crate) const TMUX_LIFECYCLE_ERROR_CODE: &str =
    "internal_unexpected_failure";

/// A transport-local lifecycle failure. Mirrors the relay error shape (code,
/// message, structured details) without depending on `crate::relay`; the relay
/// maps it to `RelayError` at the orchestration boundary.
#[derive(Clone, Debug)]
pub(crate) struct TmuxLifecycleError {
    pub code: String,
    pub message: String,
    pub details: Option<Value>,
    /// Creation stage the failure came from. Only creation
    /// errors are stage-classified; every other lifecycle
    /// error reports `PreSpawn` (the default), which callers
    /// must not read as creation evidence.
    pub creation_stage: CreationStage,
}

/// How far a session creation attempt got, as evidence for
/// ownership-attempt release decisions: `PreSpawn` = the tmux
/// command never ran (proven no-spawn, attempt may release);
/// `NewSessionRefused` = tmux ran and refused creation
/// (release only with corroborating absence);
/// `Spawned` = a session was created (custody exists — never
/// release on later absence alone).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CreationStage {
    #[default]
    PreSpawn,
    NewSessionRefused,
    Spawned,
    /// The client spawned but its outcome is unknown (reap/drain
    /// failure, or killed by a signal before reporting): the
    /// creation command may have reached the server. Settles
    /// like `Spawned` (custody) — never a no-spawn release.
    UncertainPostSpawn,
}

/// Classifies a finished tmux client invocation for creation
/// staging: a signal-terminated client is NOT a server refusal
/// (the command may have landed), an exited client is.
fn creation_stage_for_status(
    status: &std::process::ExitStatus,
) -> CreationStage {
    use std::os::unix::process::ExitStatusExt as _;
    if status.signal().is_some() {
        CreationStage::UncertainPostSpawn
    } else {
        CreationStage::NewSessionRefused
    }
}

fn tmux_lifecycle_error(
    code: &str,
    message: &str,
    details: Option<Value>,
) -> TmuxLifecycleError {
    TmuxLifecycleError {
        code: code.to_string(),
        message: message.to_string(),
        details,
        creation_stage: CreationStage::PreSpawn,
    }
}

pub(crate) fn startup_tmux_member(
    tmux_socket: &Path,
    member: &BundleMember,
) -> Result<(), TmuxLifecycleError> {
    match session_exists(tmux_socket, member.id.as_str()) {
        Ok(true) => {},
        Ok(false) => {
            if let Err(error) = create_member_with_retry(tmux_socket, member) {
                let cause = error
                    .details
                    .as_ref()
                    .and_then(|details| details.get("cause"))
                    .and_then(|value| value.as_str())
                    .unwrap_or(error.message.as_str())
                    .to_string();
                let mut mapped = tmux_lifecycle_error(
                    "runtime_startup_failed",
                    "failed to create tmux session during startup",
                    Some(json!({
                        "session_id": member.id,
                        "cause": cause,
                        "error_code": error.code,
                    })),
                );
                mapped.creation_stage = error.creation_stage;
                return Err(mapped);
            }
        },
        Err(reason) => {
            return Err(tmux_lifecycle_error(
                "runtime_startup_failed",
                "failed to query tmux session state during startup",
                Some(json!({
                    "session_id": member.id,
                    "cause": reason,
                })),
            ));
        },
    }

    match resolve_active_pane_target(tmux_socket, member.id.as_str()) {
        Ok(_) => Ok(()),
        Err(reason) => {
            let mut failure = tmux_lifecycle_error(
                "runtime_startup_failed",
                "tmux session is not ready",
                Some(json!({
                    "session_id": member.id,
                    "cause": reason,
                })),
            );
            // The session exists (pane resolution is post-create):
            // custody evidence, never a no-spawn release.
            failure.creation_stage = CreationStage::Spawned;
            Err(failure)
        },
    }
}

pub(crate) fn create_member_with_retry(
    tmux_socket: &Path,
    member: &BundleMember,
) -> Result<(), TmuxLifecycleError> {
    let mut last_error = None::<String>;
    let mut stage = CreationStage::PreSpawn;
    for attempt in 1..=CREATE_MAX_ATTEMPTS {
        match create_member_once(tmux_socket, member) {
            Ok(()) => return Ok(()),
            Err((attempt_stage, reason)) => {
                // Aggregate evidence across attempts: once any
                // attempt spawned (or may have, post-spawn), the
                // creation may exist no matter what later
                // attempts report.
                stage = match (stage, attempt_stage) {
                    (CreationStage::Spawned, _)
                    | (_, CreationStage::Spawned) => CreationStage::Spawned,
                    (CreationStage::UncertainPostSpawn, _)
                    | (_, CreationStage::UncertainPostSpawn) => {
                        CreationStage::UncertainPostSpawn
                    },
                    (CreationStage::NewSessionRefused, _)
                    | (_, CreationStage::NewSessionRefused) => {
                        CreationStage::NewSessionRefused
                    },
                    _ => CreationStage::PreSpawn,
                };
                let transient = is_transient_tmux_error(reason.as_str());
                let retryable = transient && attempt < CREATE_MAX_ATTEMPTS;
                last_error = Some(reason);
                if retryable {
                    thread::sleep(retry_delay_for_attempt(
                        &member.id, attempt,
                    ));
                    continue;
                }
                break;
            },
        }
    }
    let mut failure = tmux_lifecycle_error(
        TMUX_LIFECYCLE_ERROR_CODE,
        "failed to create tmux session during reconciliation",
        Some(json!({
            "session_name": member.id,
            "cause": last_error.unwrap_or_else(|| "unknown tmux error".to_string())
        })),
    );
    failure.creation_stage = stage;
    Err(failure)
}

fn create_member_once(
    tmux_socket: &Path,
    member: &BundleMember,
) -> Result<(), (CreationStage, String)> {
    let start_command = match &member.target {
        TargetConfiguration::Tmux(target) => target.start_command.as_str(),
        TargetConfiguration::Acp(_)
        | TargetConfiguration::Pty(_)
        | TargetConfiguration::Adapter => {
            return Err((
                CreationStage::PreSpawn,
                "cannot create tmux session for non-Tmux target".to_string(),
            ));
        },
        TargetConfiguration::Ui | TargetConfiguration::Pubsub => {
            return Err((
                CreationStage::PreSpawn,
                "cannot create tmux session for ui/pubsub target".to_string(),
            ));
        },
    };

    let mut arguments = vec![
        "new-session".to_string(),
        "-d".to_string(),
        "-P".to_string(),
        "-F".to_string(),
        "#{session_id}".to_string(),
        "-s".to_string(),
        member.id.clone(),
    ];
    // `-c` must reach tmux for every session it creates. tmux takes an omitted
    // start directory from the *client's* working directory, and the client now
    // runs from the bundle runtime directory so the socket address stays inside
    // `sun_path` (see `tmux_command`). Configuration load is what makes this
    // hold: it builds every member with `working_directory` set from the
    // session's declared directory, so the `None` arm is unreachable rather
    // than merely unlikely.
    if let Some(working_directory) = member.working_directory.as_ref() {
        arguments.push("-c".to_string());
        arguments.push(working_directory.display().to_string());
    }
    // Apply the merged coder/bundle/session environment to the session's
    // spawned command via tmux's own `-e KEY=VALUE` flags (a plain
    // `Command::env` on the tmux client would not reach the pane's child).
    // The flags must precede the command argument.
    for entry in &member.environment {
        arguments.push("-e".to_string());
        arguments.push(format!("{}={}", entry.name, entry.value));
    }
    arguments.push(start_command.to_string());
    // Creation-stage evidence: a capture/spawn failure means the
    // tmux command never ran (proven no-spawn); a non-zero exit
    // means tmux refused creation (no session from this attempt,
    // corroborate by absence before releasing); success past
    // this point means a session exists.
    let created =
        match run_tmux_command_capture_staged(tmux_socket, &arguments) {
            Err(CaptureFailure::SpawnFailed(reason)) => {
                return Err((CreationStage::PreSpawn, reason));
            },
            Err(CaptureFailure::PostSpawnFailed(reason)) => {
                return Err((CreationStage::UncertainPostSpawn, reason));
            },
            Ok(output) if !output.status.success() => {
                let stderr =
                    String::from_utf8_lossy(&output.stderr).trim().to_string();
                return Err((
                    creation_stage_for_status(&output.status),
                    if stderr.is_empty() {
                        "tmux new-session failed".to_string()
                    } else {
                        stderr
                    },
                ));
            },
            Ok(output) => output,
        };
    let session_id = parse_created_session_id(&created.stdout)
        .map_err(|reason| (CreationStage::Spawned, reason))?;
    // Target the ownership inscription at the session id captured above. The
    // id is the only tmux-native handle bound to one specific session: a
    // session-name target does prefix matching, so requesting an absent
    // shorter name (e.g. `cistella`) can mark an existing longer one (e.g.
    // `cistella-o`). The `=<name>` form the `has-session`/`kill-session`
    // guards use is rejected by real tmux for `set-option`, so the id printed
    // once by `new-session -P -F` is the exact handle here; when the session
    // disappears first, this call errors instead of drifting to a stranger.
    run_tmux_command(
        tmux_socket,
        &[
            "set-option",
            "-t",
            session_id.as_str(),
            OWNERSHIP_OPTION_NAME,
            OWNERSHIP_OPTION_VALUE,
        ],
    )
    .map_err(|reason| (CreationStage::Spawned, reason))?;
    Ok(())
}

/// Reads back the session id a successful `new-session -P -F '#{session_id}'`
/// prints. The shape check is fail-closed: anything but one `$N` token
/// refuses to guess, so ownership is never inscribed against a handle the
/// creation call did not just report.
fn parse_created_session_id(stdout: &[u8]) -> Result<String, String> {
    let printed = String::from_utf8_lossy(stdout).trim().to_string();
    let well_formed = printed.len() > 1
        && printed.starts_with('$')
        && printed[1..].bytes().all(|byte| byte.is_ascii_digit());
    if well_formed {
        return Ok(printed);
    }
    Err(format!(
        "tmux new-session did not report a session id (got {printed:?})"
    ))
}

fn retry_delay_for_attempt(session_name: &str, attempt: usize) -> Duration {
    let hash = session_name
        .bytes()
        .fold(0u64, |value, byte| value.wrapping_add(u64::from(byte)));
    let jitter = (hash + (attempt as u64 * 7)) % CREATE_RETRY_JITTER_MS;
    Duration::from_millis(
        (attempt as u64 * CREATE_RETRY_BASE_DELAY_MS) + jitter,
    )
}

fn is_transient_tmux_error(reason: &str) -> bool {
    is_tmux_server_unavailable_error(reason)
}

fn is_tmux_server_unavailable_error(reason: &str) -> bool {
    let lowered = reason.to_ascii_lowercase();
    lowered.contains("no server running")
        || lowered.contains("failed to connect to server")
        || lowered.contains("server exited unexpectedly")
        || lowered.contains("connection refused")
        || lowered.contains("error connecting")
}

pub(crate) fn session_exists(
    tmux_socket: &Path,
    session_name: &str,
) -> Result<bool, String> {
    let output = match run_tmux_command_capture(
        tmux_socket,
        &["has-session", "-t", &format!("={session_name}")],
    ) {
        Ok(output) => output,
        Err(reason) if is_missing_session_error(reason.as_str()) => {
            return Ok(false);
        },
        Err(reason) => return Err(reason),
    };
    if output.status.success() {
        return Ok(true);
    }
    let reason = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if is_missing_session_error(reason.as_str()) {
        return Ok(false);
    }
    if reason.is_empty() {
        return Err("tmux has-session failed".to_string());
    }
    Err(reason)
}

fn is_missing_session_error(reason: &str) -> bool {
    let lowered = reason.to_ascii_lowercase();
    lowered.contains("can't find session")
        || lowered.contains("error connecting")
        || is_tmux_server_unavailable_error(reason)
}

pub(crate) fn prune_owned_session(
    tmux_socket: &Path,
    session_name: &str,
) -> Result<(), TmuxLifecycleError> {
    run_tmux_command(
        tmux_socket,
        &["kill-session", "-t", &format!("={session_name}")],
    )
    .map(|_| ())
    .map_err(|reason| {
        tmux_lifecycle_error(
            TMUX_LIFECYCLE_ERROR_CODE,
            "failed to prune agentmux-owned session",
            Some(json!({"session_name": session_name, "cause": reason})),
        )
    })
}

pub(crate) fn list_owned_sessions(
    tmux_socket: &Path,
) -> Result<Vec<String>, TmuxLifecycleError> {
    let output = match run_tmux_command_capture(
        tmux_socket,
        &["list-sessions", "-F", "#{session_name}\t#{@agentmux_owned}"],
    ) {
        Ok(output) => output,
        Err(reason) if is_missing_session_error(reason.as_str()) => {
            return Ok(Vec::new());
        },
        Err(reason) => {
            return Err(tmux_lifecycle_error(
                TMUX_LIFECYCLE_ERROR_CODE,
                "failed to list tmux sessions",
                Some(json!({"cause": reason})),
            ));
        },
    };
    if !output.status.success() {
        let reason =
            String::from_utf8_lossy(&output.stderr).trim().to_string();
        if is_missing_session_error(reason.as_str()) {
            return Ok(Vec::new());
        }
        return Err(tmux_lifecycle_error(
            TMUX_LIFECYCLE_ERROR_CODE,
            "failed to list tmux sessions",
            Some(json!({"cause": reason})),
        ));
    }
    let owned = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (session_name, marker) =
                line.split_once('\t').unwrap_or((line, ""));
            if marker.trim() == OWNERSHIP_OPTION_VALUE {
                return Some(session_name.to_string());
            }
            None
        })
        .collect::<Vec<_>>();
    Ok(owned)
}

pub(crate) fn cleanup_tmux_server_when_unowned(
    tmux_socket: &Path,
) -> Result<bool, TmuxLifecycleError> {
    if !list_owned_sessions(tmux_socket)?.is_empty() {
        return Ok(false);
    }
    if !list_all_sessions(tmux_socket)?.is_empty() {
        return Ok(false);
    }
    let output = match run_tmux_command_capture(tmux_socket, &["kill-server"])
    {
        Ok(output) => output,
        Err(reason) if is_tmux_server_unavailable_error(reason.as_str()) => {
            return Ok(false);
        },
        Err(reason) => {
            return Err(tmux_lifecycle_error(
                TMUX_LIFECYCLE_ERROR_CODE,
                "failed to clean up tmux socket",
                Some(json!({"cause": reason})),
            ));
        },
    };
    if output.status.success() {
        return Ok(true);
    }
    let reason = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if is_tmux_server_unavailable_error(reason.as_str()) {
        return Ok(false);
    }
    Err(tmux_lifecycle_error(
        TMUX_LIFECYCLE_ERROR_CODE,
        "failed to clean up tmux socket",
        Some(json!({"cause": reason})),
    ))
}

fn list_all_sessions(
    tmux_socket: &Path,
) -> Result<Vec<String>, TmuxLifecycleError> {
    let output = match run_tmux_command_capture(
        tmux_socket,
        &["list-sessions", "-F", "#{session_name}"],
    ) {
        Ok(output) => output,
        Err(reason) if is_missing_session_error(reason.as_str()) => {
            return Ok(Vec::new());
        },
        Err(reason) => {
            return Err(tmux_lifecycle_error(
                TMUX_LIFECYCLE_ERROR_CODE,
                "failed to list tmux sessions",
                Some(json!({"cause": reason})),
            ));
        },
    };
    if !output.status.success() {
        let reason =
            String::from_utf8_lossy(&output.stderr).trim().to_string();
        if is_missing_session_error(reason.as_str()) {
            return Ok(Vec::new());
        }
        return Err(tmux_lifecycle_error(
            TMUX_LIFECYCLE_ERROR_CODE,
            "failed to list tmux sessions",
            Some(json!({"cause": reason})),
        ));
    }
    let sessions = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    Ok(sessions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tmux_error_classification_splits_launch_from_connect() {
        // Launch wrapper renders spawn ENOENT as
        // "failed to launch <program> from <dir>: No such file or directory (os error 2) (working_directory …)"
        // which must never be treated as a transient server-not-yet-up condition
        // nor as a missing session — otherwise a broken install is retried or
        // mistaken for "no sessions exist". This is the teeth for the
        // "no such file or directory" removal; the tmux connect part is a
        // regression guard that must remain transient/missing.
        let launch_error = "failed to launch tmux from /tmp/bundle-runtime: No such file or directory (os error 2) (working_directory present at failure time)";
        assert!(
            !is_tmux_server_unavailable_error(launch_error),
            "launch ENOENT must not be transient"
        );
        assert!(
            !is_missing_session_error(launch_error),
            "launch ENOENT must not be missing-session"
        );

        let missing_dir_error = "failed to launch /usr/bin/tmux from /no/such/dir: No such file or directory (os error 2) (working_directory missing at failure time)";
        assert!(!is_tmux_server_unavailable_error(missing_dir_error));
        assert!(!is_missing_session_error(missing_dir_error));

        // Real tmux against a missing socket prints this (verified on Linux):
        // "error connecting to /tmp/no-such.sock (No such file or directory)"
        // That must remain both transient (so creation retries) and missing-session
        // (so has-session returns Ok(false)).
        let tmux_error = "error connecting to /tmp/no-such.sock (No such file or directory)";
        assert!(
            is_tmux_server_unavailable_error(tmux_error),
            "tmux connect error must be transient"
        );
        assert!(
            is_missing_session_error(tmux_error),
            "tmux connect error must be missing-session"
        );
        assert!(is_missing_session_error("can't find session: foo"));
    }
}

#[cfg(test)]
mod staging_tests {
    use std::process::Command;

    use super::{CreationStage, creation_stage_for_status};

    #[test]
    fn exited_client_is_refusal_signal_killed_client_is_uncertain() {
        let refused = Command::new("sh")
            .args(["-c", "exit 3"])
            .status()
            .expect("exit child runs");
        assert_eq!(
            creation_stage_for_status(&refused),
            CreationStage::NewSessionRefused
        );

        let signalled = Command::new("sh")
            .args(["-c", "kill -TERM $$"])
            .status()
            .expect("signalled child runs");
        assert_eq!(
            creation_stage_for_status(&signalled),
            CreationStage::UncertainPostSpawn,
            "a signal-terminated client may have delivered creation"
        );
    }
}
