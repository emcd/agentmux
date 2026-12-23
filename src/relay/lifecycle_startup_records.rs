//! Startup failure record construction for the lifecycle passes:
//! the per-member shapes both reconcile and startup persist.

use serde_json::json;

use std::path::Path;
use std::sync::Arc;

use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use super::{
    BundleMember, RelayError, StartupFailureRecord, map_config,
    register_configured_bundle_principals, relay_error,
};
use crate::configuration::{ConfigurationRoots, load_bundle_configuration};
use crate::relay::delivery::DeliveryContext;
use crate::relay::startup_state::note_session_served_successfully;
use crate::runtime::inscriptions::emit_inscription;
use crate::tmux::lifecycle::{
    CreationStage, TmuxLifecycleError, session_exists,
};

/// Records a member the reconcile pass could not create.
pub(super) fn creation_failure_record(
    member: &BundleMember,
    error: &TmuxLifecycleError,
) -> StartupFailureRecord {
    let cause = error
        .details
        .as_ref()
        .and_then(|details| details.get("cause"))
        .and_then(|value| value.as_str())
        .unwrap_or(error.message.as_str())
        .to_string();
    StartupFailureRecord {
        session_id: member.id.clone(),
        transport: member.target.session_type().into(),
        code: "runtime_startup_failed".to_string(),
        reason: "failed to create tmux session during reconciliation"
            .to_string(),
        timestamp: startup_timestamp(),
        sequence: 0,
        details: Some(json!({
            "session_id": member.id,
            "cause": cause,
            "error_code": error.code,
        })),
    }
}

/// Records a per-member bring-up failure.
pub(super) fn member_failure_record(
    member: &BundleMember,
    (code, reason, details): (String, String, Option<serde_json::Value>),
) -> StartupFailureRecord {
    StartupFailureRecord {
        session_id: member.id.clone(),
        transport: member.target.session_type().into(),
        code,
        reason,
        timestamp: startup_timestamp(),
        sequence: 0,
        details,
    }
}

/// Inscribes one member's terminal startup disposition (issues/relay/105):
/// every attempted member leaves exactly one durable record with
/// its outcome and typed cause, so a member that does not serve
/// is never unaccounted — neither failed nor ready is a state the
/// log can always explain after the fact.
pub(super) fn emit_member_disposition(
    bundle_name: &str,
    member_id: &str,
    disposition: &str,
    supervised: bool,
    cause: Option<(&str, &str)>,
) {
    let mut details = json!({
        "namespace": bundle_name,
        "target_session": member_id,
        "disposition": disposition,
        "supervised": supervised,
    });
    if let Some((code, reason)) = cause {
        details["cause_code"] = json!(code);
        details["cause_reason"] = json!(reason);
    }
    emit_inscription("relay.startup.member", &details);
}

/// Reconciles the pass's accounting against the configured
/// inventory before anything reports clean (issues/relay/105):
/// ready + failed + held + deferred must account for every
/// configured member, and any gap is inscribed loudly as its own
/// mismatch event rather than left to log forensics.
pub(super) fn emit_startup_inventory(
    delivery: &Arc<DeliveryContext>,
    bundle_name: &str,
    runtime_directory: &Path,
    configured_members: &[BundleMember],
    ready: usize,
    failed: usize,
) {
    let held = configured_members
        .iter()
        .filter(|member| {
            delivery.member_is_held_for(
                bundle_name,
                runtime_directory,
                &member.id,
            )
        })
        .count();
    let deferred = configured_members
        .iter()
        .filter(|member| {
            delivery.member_is_deferred_for(
                bundle_name,
                runtime_directory,
                &member.id,
            )
        })
        .count();
    let configured = configured_members.len();
    // Signed on purpose: excess accounting (more dispositions
    // than configured members) is a mismatch too — a saturating
    // subtraction would hide it as zero.
    let unaccounted =
        configured as i64 - (ready + failed + held + deferred) as i64;
    emit_inscription(
        "relay.startup.inventory",
        &json!({
            "namespace": bundle_name,
            "configured": configured,
            "ready": ready,
            "failed": failed,
            "held": held,
            "deferred": deferred,
            "unaccounted": unaccounted,
        }),
    );
    if unaccounted != 0 {
        emit_inscription(
            "relay.startup.inventory_mismatch",
            &json!({
                "namespace": bundle_name,
                "configured": configured,
                "ready": ready,
                "failed": failed,
                "held": held,
                "deferred": deferred,
                "unaccounted": unaccounted,
            }),
        );
    }
}

/// Brings one configured member to ready state, or reports why it could not.
///
/// Settles one legacy creation attempt by creation-stage
/// evidence: pre-spawn failures release the attempt;
/// new-session refusals release only when the session is
/// demonstrably absent (corroboration, never absence alone
/// after a spawn); spawned failures commit custody (a session
/// was created — later absence by name does not unwind it).
pub(super) fn settle_legacy_attempt(
    delivery: &Arc<DeliveryContext>,
    bundle_name: &str,
    runtime_directory: &Path,
    member_id: &str,
    token: u64,
    stage: CreationStage,
    tmux_socket: &Path,
) {
    match stage {
        CreationStage::PreSpawn => {
            delivery.release_legacy_attempt_for(
                bundle_name,
                runtime_directory,
                member_id,
                token,
            );
        },
        CreationStage::NewSessionRefused => {
            if matches!(session_exists(tmux_socket, member_id), Ok(false)) {
                delivery.release_legacy_attempt_for(
                    bundle_name,
                    runtime_directory,
                    member_id,
                    token,
                );
            } else {
                delivery.commit_legacy_ownership_for(
                    bundle_name,
                    runtime_directory,
                    member_id,
                    token,
                );
            }
        },
        CreationStage::Spawned | CreationStage::UncertainPostSpawn => {
            delivery.commit_legacy_ownership_for(
                bundle_name,
                runtime_directory,
                member_id,
                token,
            );
        },
    }
}

pub(super) fn clear_session_startup_failures(
    runtime_directory: &Path,
    session_id: &str,
) -> Result<(), RelayError> {
    note_session_served_successfully(runtime_directory, session_id).map_err(|reason| {
        relay_error(
            "internal_unexpected_failure",
            "failed to clear startup failure history after successful session startup",
            Some(json!({"session_id": session_id, "cause": reason})),
        )
    })
}

pub(super) fn startup_timestamp() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string())
}

/// Loads `bundle_name` and registers its configured members as static registry
/// shells without starting transports.
///
/// Used by the process-only / `--no-autostart` host path, where no `startup` or
/// `reconcile` runs: the registry still holds every configured principal before
/// the relay begins serving, so a declared-but-offline member is a known target
/// rather than an unknown one.
pub(in crate::relay) fn register_configured_bundle(
    delivery: &Arc<DeliveryContext>,
    configuration_roots: &ConfigurationRoots,
    bundle_name: &str,
    runtime_directory: &Path,
) -> Result<(), RelayError> {
    let bundle = load_bundle_configuration(configuration_roots, bundle_name)
        .map_err(map_config)?;
    register_configured_bundle_principals(delivery, &bundle)?;
    // Process-only hosting starts no transports AND admits no
    // sends (held until `up`): every member is HELD, not
    // deferred — no election is scheduled here. A later attempt
    // discharges it; the pass closes with an inventory record
    // accounting every member as held (issues/relay/105).
    for member in &bundle.members {
        delivery.mark_member_held_for(
            bundle_name,
            runtime_directory,
            member.id.as_str(),
            "process-only host registers shells without starting \
             transports; bundle held until up",
        );
    }
    emit_startup_inventory(
        delivery,
        bundle_name,
        runtime_directory,
        &bundle.members,
        0,
        0,
    );
    Ok(())
}
