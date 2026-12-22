//! Startup failure record construction for the lifecycle passes:
//! the per-member shapes both reconcile and startup persist.

use serde_json::json;

use super::{BundleMember, StartupFailureRecord, startup_timestamp};
use crate::tmux::lifecycle::TmuxLifecycleError;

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
