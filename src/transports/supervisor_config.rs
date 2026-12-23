//! Per-target construction of supervisor launch configuration.
//!
//! [`build_supervisor_config`] is the one dispatcher the relay
//! calls for a supervised member. It consumes the member's
//! compiled launch record — trusted executable, rendered
//! effective `[arguments]` pairs, and the registration's trusted
//! policy (payload format lives on the wire writer; the sweep
//! flag rides the record) — and emits exactly those pairs as
//! `--<key> <value>` argv, once each, in record order. There is
//! no transport-shaped composition and no last-wins override:
//! the relay knows no adapter dialect. Supervisor-owned argv
//! (`--target`, `--executable`) is prepended by the supervisor
//! at spawn and can never be overridden: reserved keys refused
//! at preflight.
//!
//! Payload environment travels on a supervisor-owned channel,
//! never as CLI arguments and never as raw adapter-process env:
//! the merged member environment rides one reserved variable
//! ([`PAYLOAD_ENVIRONMENT_VARIABLE`]) holding a JSON object,
//! which shipped adapters consume, apply to their payload, and
//! strip from everything downstream. The adapter process sees
//! no other member environment.

use serde_json::json;

use crate::configuration::{
    AdapterLaunchRecord, BundleMember, TargetConfiguration,
};
use crate::relay::AdapterSupervisorConfig;

use super::TransportError;

/// Reserved environment variable carrying the member's merged
/// payload environment (JSON object) to the adapter process.
/// Consumed and stripped by shipped adapters; never declared by
/// profiles (a profile argument of this name is refused as
/// reserved at preflight through the ordinary reserved-key rule
/// applied to the supervisor channel namespace).
pub use crate::protocol::PAYLOAD_ENVIRONMENT_VARIABLE;

/// Builds the supervisor launch configuration for one supervised
/// member.
///
/// Fails typed when the member carries no launch record, when
/// the record rides a non-adapter target (a configuration
/// inconsistency: compiled records only exist on generic adapter
/// members), or when the executable path is not UTF-8. No
/// fallback ever substitutes a default executable, directory,
/// or command: absent arguments are the adapter binary's own
/// defaults to own.
pub fn build_supervisor_config(
    member: &BundleMember,
) -> Result<AdapterSupervisorConfig, TransportError> {
    let Some(adapter) = member.adapter.as_ref() else {
        return Err(config_error(
            member,
            format!(
                "target {:?} has no adapter launch record to build \\
                 from",
                member.id
            ),
        ));
    };
    if !matches!(member.target, TargetConfiguration::Adapter) {
        return Err(config_error(
            member,
            format!(
                "target {:?} carries a supervised launch record on \\
                 a non-adapter target; compiled records only exist \\
                 on generic adapter members",
                member.id
            ),
        ));
    }
    let executable = executable_of(member, adapter)?;
    let mut args = Vec::with_capacity(adapter.arguments.len() * 2);
    for entry in &adapter.arguments {
        args.push(format!("--{}", entry.name));
        args.push(entry.value.clone());
    }
    let mut config =
        AdapterSupervisorConfig::minimal(executable, member.id.clone());
    config.args = args;
    config.payload_sweep_required = adapter.payload_sweep_required;
    if !member.environment.is_empty() {
        let payload_env: serde_json::Map<String, serde_json::Value> = member
            .environment
            .iter()
            .map(|entry| {
                (
                    entry.name.clone(),
                    serde_json::Value::String(entry.value.clone()),
                )
            })
            .collect();
        config.env = vec![(
            PAYLOAD_ENVIRONMENT_VARIABLE.to_string(),
            serde_json::Value::Object(payload_env).to_string(),
        )];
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::configuration::{
        AdapterLaunchRecord, BundleMember, NameValueEntry, PayloadFormat,
        TargetConfiguration,
    };

    use super::*;

    fn launch_record() -> AdapterLaunchRecord {
        AdapterLaunchRecord {
            registration: "test-adapter".to_string(),
            executable: PathBuf::from("/opt/agentmux-adapter-x"),
            arguments: vec![
                NameValueEntry {
                    name: "directory".to_string(),
                    value: "/work/alpha".to_string(),
                },
                NameValueEntry {
                    name: "initial-command".to_string(),
                    value: "sleep 30".to_string(),
                },
            ],
            payload_format: PayloadFormat::PasteText,
            payload_sweep_required: true,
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
    fn generic_composition_emits_record_pairs_and_policy() {
        let member = fixture_member(
            TargetConfiguration::Adapter,
            Some(launch_record()),
        );
        let config =
            build_supervisor_config(&member).expect("generic mapping builds");
        assert_eq!(config.executable, "/opt/agentmux-adapter-x");
        assert!(
            config.payload_sweep_required,
            "sweep policy rides the compiled record"
        );
        assert_eq!(
            config.args,
            [
                "--directory",
                "/work/alpha",
                "--initial-command",
                "sleep 30",
            ],
            "exactly the compiled pairs, once each, in record order"
        );
        assert_eq!(
            config.env,
            vec![(
                PAYLOAD_ENVIRONMENT_VARIABLE.to_string(),
                r#"{"TOKEN":"s3cr3t"}"#.to_string(),
            )],
            "payload environment rides the reserved channel only"
        );
        assert!(config.validate().is_ok());
    }

    #[test]
    fn cooperative_record_carries_no_sweep() {
        let mut record = launch_record();
        record.payload_sweep_required = false;
        record.payload_format = PayloadFormat::Mail;
        let member =
            fixture_member(TargetConfiguration::Adapter, Some(record));
        let config =
            build_supervisor_config(&member).expect("generic mapping builds");
        assert!(!config.payload_sweep_required);
    }

    #[test]
    fn missing_launch_record_refuses_typed() {
        let member = fixture_member(TargetConfiguration::Adapter, None);
        let error = build_supervisor_config(&member)
            .expect_err("no record must refuse");
        assert_eq!(error.code, "relay.adapter_config");
    }

    #[test]
    fn record_on_non_adapter_target_refuses_typed() {
        let member =
            fixture_member(TargetConfiguration::Ui, Some(launch_record()));
        let error = build_supervisor_config(&member)
            .expect_err("record on a non-adapter target must refuse");
        assert_eq!(error.code, "relay.adapter_config");
        assert!(
            error.reason.contains("non-adapter target"),
            "refusal names the inconsistency: {}",
            error.reason
        );
    }

    #[test]
    fn empty_environment_leaves_channel_absent() {
        let mut member = fixture_member(
            TargetConfiguration::Adapter,
            Some(launch_record()),
        );
        member.environment.clear();
        let config =
            build_supervisor_config(&member).expect("generic mapping builds");
        assert!(
            config.env.is_empty(),
            "no payload environment, no channel variable"
        );
    }
}
