//! Wire (supervised) serving publication on registry entries:
//! readiness and the wire look handle as one owner-checked fact,
//! and the observational predicate bundle bring-up and `list`
//! share for adapter-registered members.

use std::path::Path;
use std::sync::Arc;

use crate::relay::delivery::observability;
use crate::transports::{OutputView, WorkerReadinessState};

use super::{
    AsyncDeliveryRegistry, WorkerOwner, acp_readiness_is_ready,
    build_worker_key,
};

/// Publishes a supervised generation as serving: readiness and
/// the wire look handle land together, under one acquisition and
/// only on the entry still owned by `owner`. The co-publish is
/// the point: an `Available` published by key before its view
/// would let readiness observers count a generation serving
/// whose look handle no successor has installed — the two facts
/// are one fact ("this generation is serving"), so they are
/// written as one. Returns whether the publish landed; a stale
/// owner describes a successor's generation never.
pub(in crate::relay) fn publish_wire_serving_if_owner(
    registry: &AsyncDeliveryRegistry,
    owner: WorkerOwner,
    namespace: &str,
    runtime_directory: &Path,
    target_session: &str,
    output_view: Option<Arc<dyn OutputView>>,
) -> bool {
    let key = build_worker_key(namespace, runtime_directory, target_session);
    let landed = if let Ok(mut workers) = registry.workers.lock()
        && let Some(entry) = workers.get_mut(&key)
        && entry.owner == owner
    {
        entry.wire_output_view = output_view;
        entry.readiness = Some(WorkerReadinessState::Available);
        entry.last_failure = None;
        true
    } else {
        false
    };
    if landed {
        observability::publish_worker_readiness(
            &key,
            WorkerReadinessState::Available,
        );
    }
    landed
}

/// Withdraws a supervised generation's serving claim: the wire
/// look handle is dropped on the entry still owned by `owner`.
/// Called when the generation retires ahead of a replacement
/// build, so no observer can read the outgoing generation as
/// serving across the rebuild gap — readiness alone never
/// satisfies the supervised predicate (see
/// [`supervised_session_is_ready`]), but the view half of the
/// co-publish must leave with the generation that owned it.
pub(in crate::relay) fn clear_wire_serving_if_owner(
    registry: &AsyncDeliveryRegistry,
    owner: WorkerOwner,
    namespace: &str,
    runtime_directory: &Path,
    target_session: &str,
) {
    let key = build_worker_key(namespace, runtime_directory, target_session);
    if let Ok(mut workers) = registry.workers.lock()
        && let Some(entry) = workers.get_mut(&key)
        && entry.owner == owner
    {
        entry.wire_output_view = None;
    }
}

/// Observational readiness for a supervised (wire) member: a
/// current generation, not stopping/closing/fail-stopped,
/// serving (`Available | Busy`), with its published wire view.
/// The one predicate bundle bring-up and `list` both read for
/// supervised members — before any session-kind branch — so an
/// adapter-registered session is "ready" exactly when its live
/// generation is serving through the wire, never on the strength
/// of a relay-socket tmux pane or a target-scoped readiness a
/// superseded attempt published.
pub(in crate::relay) fn supervised_session_is_ready(
    registry: &AsyncDeliveryRegistry,
    namespace: &str,
    runtime_directory: &Path,
    target_session: &str,
) -> bool {
    let key = build_worker_key(namespace, runtime_directory, target_session);
    let Ok(workers) = registry.workers.lock() else {
        return false;
    };
    let Some(entry) = workers.get(&key) else {
        return false;
    };
    !entry.stopping
        && !entry.closing
        && !entry.fail_stopped
        && entry.wire_output_view.is_some()
        && acp_readiness_is_ready(entry.readiness)
}

/// The wire worker's published look handle, if its transport has
/// built and published one.
pub(in crate::relay) fn get_wire_worker_output_view(
    registry: &AsyncDeliveryRegistry,
    namespace: &str,
    runtime_directory: &Path,
    target_session: &str,
) -> Option<Arc<dyn OutputView>> {
    let key = build_worker_key(namespace, runtime_directory, target_session);
    registry
        .workers
        .lock()
        .ok()?
        .get(&key)
        .and_then(|entry| entry.wire_output_view.clone())
}
