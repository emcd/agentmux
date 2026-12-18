//! Per-target construction of supervisor launch configuration.
//!
//! [`build_supervisor_config`] is the one dispatcher the relay
//! calls for a supervised member. It consumes the preflight launch
//! record (trusted executable + validated profile arguments) and
//! composes per transport:
//!
//! - Pty/Tmux: the live builders in `adapter_backends::launch`
//!   supply executable/argv. The dispatcher then retains its own
//!   policy fields — notably `payload_sweep_required = true` for
//!   BOTH transports, set here after composition so no builder
//!   output can silently drop the never-certify fence posture.
//!   A non-UTF8 supplied directory refuses typed BEFORE any
//!   builder call (never lossy-converted, never dropped to a
//!   default).
//! - ACP: provisional mapping following the ACP adapter's
//!   documented caller args (`--agent-command`,
//!   `--agent-cwd`, optional `--agent-session-id`, repeatable
//!   `--agent-env`); the authoritative body lands with the ACP
//!   adapter slice. Cooperative deployment: no payload sweep.
//!
//! Validated profile `[arguments]` render after the transport
//! argv as `--<key> <value>` pairs, so a profile argument wins
//! over a builder default for the same flag (adapter parsers
//! assign last-wins). Supervisor-owned argv (`--target`,
//! `--executable`) is prepended by the supervisor at spawn and
//! can never be overridden: reserved keys refused at preflight.

use serde_json::json;

use crate::adapter_backends::launch::{
    build_supervisor_config_pty, build_supervisor_config_tmux,
};
use crate::configuration::{
    AcpTargetConfiguration, AdapterLaunchRecord, BundleMember,
    TargetConfiguration,
};
use crate::relay::AdapterSupervisorConfig;

use super::TransportError;

/// Builds the supervisor launch configuration for one supervised
/// member.
///
/// Fails typed when the member carries no launch record, when the
/// transport cannot host a supervised deployment (ui/pubsub),
/// when a required mapping input is absent, or when a path the
/// argv must name is not UTF-8. No fallback ever substitutes a
/// default executable, directory, or command.
pub fn build_supervisor_config(
    member: &BundleMember,
) -> Result<AdapterSupervisorConfig, TransportError> {
    let Some(adapter) = member.adapter.as_ref() else {
        return Err(config_error(
            member,
            format!(
                "target {:?} has no adapter launch record to build \
                 from",
                member.id
            ),
        ));
    };
    let executable = executable_of(member, adapter)?;
    let mut config = match &member.target {
        TargetConfiguration::Acp(target) => {
            acp_mapping(member, &executable, target)?
        },
        TargetConfiguration::Pty(target) => {
            let directory = directory_str(member)?;
            let mut config = build_supervisor_config_pty(
                executable.clone(),
                member.id.clone(),
                target.initial_command.clone(),
                directory,
                Some(target.term_protocol.as_env_var()),
                Some(target.cols),
                Some(target.rows),
            );
            // Dispatcher-owned policy: builder output never
            // trusted for the sweep flag (may-daemonize kinds
            // never certify Positive; see the fence contract).
            config.payload_sweep_required = true;
            config
        },
        TargetConfiguration::Tmux(target) => {
            let directory = directory_str(member)?;
            let mut config = build_supervisor_config_tmux(
                executable.clone(),
                member.id.clone(),
                target.start_command.clone(),
                directory,
            );
            config.payload_sweep_required = true;
            config
        },
        TargetConfiguration::Ui | TargetConfiguration::Pubsub => {
            return Err(config_error(
                member,
                format!(
                    "target {:?} transport cannot host a supervised \
                     adapter deployment",
                    member.id
                ),
            ));
        },
    };
    // Validated profile arguments render last: they win over
    // builder defaults for the same flag, and reserved owner keys
    // never reach here (preflight refused them).
    for entry in &adapter.arguments {
        config.args.push(format!("--{}", entry.name));
        config.args.push(entry.value.clone());
    }
    Ok(config)
}

fn config_error(member: &BundleMember, reason: String) -> TransportError {
    TransportError {
        code: "relay.adapter_config".to_string(),
        reason,
        details: Some(json!({ "target_session": member.id })),
    }
}

fn executable_of(
    member: &BundleMember,
    adapter: &AdapterLaunchRecord,
) -> Result<String, TransportError> {
    adapter
        .executable
        .to_str()
        .map(ToString::to_string)
        .ok_or_else(|| {
            config_error(
                member,
                format!(
                    "target {:?} adapter executable path is not UTF-8 \
                 and cannot be named in argv",
                    member.id
                ),
            )
        })
}

/// The member's working directory as `&str` for argv. A non-UTF8
/// directory refuses BEFORE any builder call — never lossy, never
/// dropped to absent/default. Absent stays absent (the adapter
/// binary owns its default).
fn directory_str(
    member: &BundleMember,
) -> Result<Option<&str>, TransportError> {
    match member.working_directory.as_ref() {
        None => Ok(None),
        Some(directory) => directory.to_str().map(Some).ok_or_else(|| {
            config_error(
                member,
                format!(
                    "target {:?} working directory is not UTF-8 and \
                     cannot be named losslessly in argv",
                    member.id
                ),
            )
        }),
    }
}

/// Provisional ACP mapping body: follows the ACP adapter's
/// documented caller args. The agent command and working
/// directory are required inputs (the adapter usage-exits without
/// cwd); the session id selects load-over-new inside the adapter.
/// The adapter process takes no control env.
fn acp_mapping(
    member: &BundleMember,
    executable: &str,
    target: &AcpTargetConfiguration,
) -> Result<AdapterSupervisorConfig, TransportError> {
    let Some(command) = target
        .command
        .as_deref()
        .map(str::trim)
        .filter(|command| !command.is_empty())
    else {
        return Err(config_error(
            member,
            "ACP adapter mapping requires a non-empty agent command"
                .to_string(),
        ));
    };
    let Some(directory) = directory_str(member)? else {
        return Err(config_error(
            member,
            format!(
                "ACP adapter mapping for target {:?} requires a \
                 working directory",
                member.id
            ),
        ));
    };
    let mut args = vec![
        "--agent-command".to_string(),
        command.to_string(),
        "--agent-cwd".to_string(),
        directory.to_string(),
    ];
    if let Some(session_id) = member.coder_session_id.as_deref() {
        args.push("--agent-session-id".to_string());
        args.push(session_id.to_string());
    }
    for entry in &member.environment {
        args.push("--agent-env".to_string());
        args.push(format!("{}={}", entry.name, entry.value));
    }
    let mut config =
        AdapterSupervisorConfig::minimal(executable, member.id.clone());
    config.args = args;
    config.env = Vec::new();
    config.payload_sweep_required = false;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::configuration::{
        AcpChannel, AcpTargetConfiguration, NameValueEntry,
        PtyTargetConfiguration, TargetConfiguration, TermProtocol,
        TmuxTargetConfiguration,
    };

    use super::*;

    fn launch_record() -> AdapterLaunchRecord {
        AdapterLaunchRecord {
            registration: "test-adapter".to_string(),
            executable: PathBuf::from("/opt/agentmux-adapter-x"),
            arguments: vec![NameValueEntry {
                name: "initial-command".to_string(),
                value: "profile wins".to_string(),
            }],
        }
    }

    fn fixture_member(
        target: TargetConfiguration,
        adapter: Option<AdapterLaunchRecord>,
    ) -> BundleMember {
        BundleMember {
            id: "alpha".to_string(),
            name: None,
            working_directory: Some(PathBuf::from("/work/alpha")),
            target,
            coder_session_id: Some("sess-1".to_string()),
            policy_id: None,
            environment: vec![NameValueEntry {
                name: "TOKEN".to_string(),
                value: "s3cr3t".to_string(),
            }],
            adapter,
        }
    }

    #[test]
    fn pty_composition_sets_sweep_and_appends_arguments() {
        let member = fixture_member(
            TargetConfiguration::Pty(PtyTargetConfiguration {
                initial_command: "sleep 30".to_string(),
                resume_command: "sleep 30".to_string(),
                prompt_readiness: None,
                cols: 100,
                rows: 30,
                term_protocol: TermProtocol::default(),
            }),
            Some(launch_record()),
        );
        let config =
            build_supervisor_config(&member).expect("pty mapping builds");
        assert_eq!(config.executable, "/opt/agentmux-adapter-x");
        assert!(
            config.payload_sweep_required,
            "dispatcher retains the sweep flag after builder composition"
        );
        assert_eq!(
            config.args,
            [
                "--initial-command",
                "sleep 30",
                "--directory",
                "/work/alpha",
                "--term-protocol",
                "xterm-256color",
                "--cols",
                "100",
                "--rows",
                "30",
                "--initial-command",
                "profile wins",
            ],
            "builder argv first, validated profile arguments last"
        );
        assert!(config.validate().is_ok());
    }

    #[test]
    fn tmux_composition_sets_sweep() {
        let member = fixture_member(
            TargetConfiguration::Tmux(TmuxTargetConfiguration {
                start_command: "sleep 30".to_string(),
                prompt_readiness: None,
            }),
            Some(launch_record()),
        );
        let config =
            build_supervisor_config(&member).expect("tmux mapping builds");
        assert!(
            config.payload_sweep_required,
            "tmux kind also carries the sweep flag through composition"
        );
        assert_eq!(
            config.args,
            [
                "--initial-command",
                "sleep 30",
                "--directory",
                "/work/alpha",
                "--initial-command",
                "profile wins",
            ]
        );
    }

    #[test]
    fn acp_mapping_carries_agent_argv_without_sweep() {
        let member = fixture_member(
            TargetConfiguration::Acp(AcpTargetConfiguration {
                channel: AcpChannel::Stdio,
                command: Some("opencode acp".to_string()),
                url: None,
                headers: Vec::new(),
            }),
            Some(launch_record()),
        );
        let config =
            build_supervisor_config(&member).expect("acp mapping builds");
        assert!(!config.payload_sweep_required);
        assert_eq!(
            config.args,
            [
                "--agent-command",
                "opencode acp",
                "--agent-cwd",
                "/work/alpha",
                "--agent-session-id",
                "sess-1",
                "--agent-env",
                "TOKEN=s3cr3t",
                "--initial-command",
                "profile wins",
            ]
        );
        assert!(config.env.is_empty(), "no control env for the adapter");
    }

    #[test]
    fn missing_launch_record_refuses_typed() {
        let member = fixture_member(TargetConfiguration::Ui, None);
        let error = build_supervisor_config(&member)
            .expect_err("no record must refuse");
        assert_eq!(error.code, "relay.adapter_config");
    }

    #[test]
    fn ui_target_cannot_host_supervised_deployment() {
        let member =
            fixture_member(TargetConfiguration::Ui, Some(launch_record()));
        let error = build_supervisor_config(&member)
            .expect_err("ui target must refuse a supervised mapping");
        assert_eq!(error.code, "relay.adapter_config");
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_directory_refuses_before_builder() {
        use std::os::unix::ffi::OsStringExt;

        let mut member = fixture_member(
            TargetConfiguration::Tmux(TmuxTargetConfiguration {
                start_command: "sleep 30".to_string(),
                prompt_readiness: None,
            }),
            Some(launch_record()),
        );
        member.working_directory =
            Some(PathBuf::from(std::ffi::OsString::from_vec(vec![
                0xFF, 0xFE,
            ])));
        let error = build_supervisor_config(&member)
            .expect_err("non-UTF8 directory must refuse, never lossy");
        assert_eq!(error.code, "relay.adapter_config");
        assert!(
            error.reason.contains("not UTF-8"),
            "refusal names the lossless rule: {}",
            error.reason
        );
    }
}
