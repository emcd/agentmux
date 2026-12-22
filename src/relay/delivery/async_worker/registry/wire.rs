//! Wire (supervised) serving publication on registry entries:
//! readiness and the wire look handle as one owner-checked fact,
//! and the observational predicate bundle bring-up and `list`
//! share for adapter-registered members.

use std::path::Path;
use std::sync::Arc;

use crate::relay::delivery::observability;
use crate::transports::{OutputView, WorkerReadinessState};

use super::{
    AsyncDeliveryRegistry, AsyncWorkerEntry, WorkerOwner,
    acp_readiness_is_ready, build_worker_key,
};

/// One locked observation of an entry's serving-relevant state:
/// the single predicate surface bundle bring-up's prime wait and
/// the `list` projection both read, so the two can never disagree
/// about whether a generation is serving. Captured whole under
/// one workers-lock acquisition (see `worker_attempt_snapshot`
/// and [`supervised_session_is_ready`]), never assembled field by
/// field across acquisitions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::relay) struct ServingObservation {
    pub readiness: Option<WorkerReadinessState>,
    pub stopping: bool,
    pub closing: bool,
    pub fail_stopped: bool,
    pub has_wire_view: bool,
}

impl ServingObservation {
    /// Captures the observation from a locked entry.
    pub(in crate::relay) fn from_entry(entry: &AsyncWorkerEntry) -> Self {
        Self {
            readiness: entry.readiness,
            stopping: entry.stopping,
            closing: entry.closing,
            fail_stopped: entry.fail_stopped,
            has_wire_view: entry.wire_output_view.is_some(),
        }
    }

    /// The one serving predicate: readiness in the accepted set
    /// (`Available | Busy` — the set `list` reports), the entry
    /// not stopping, closing, or fail-stopped, and — for answers
    /// that must name a supervised generation — a published wire
    /// view. A fail-stopped owner never serves, however ready it
    /// last reported and whatever view it published.
    pub(in crate::relay) fn is_serving(
        &self,
        require_wire_view: bool,
    ) -> bool {
        !self.stopping
            && !self.closing
            && !self.fail_stopped
            && (!require_wire_view || self.has_wire_view)
            && acp_readiness_is_ready(self.readiness)
    }
}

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
    ServingObservation::from_entry(entry).is_serving(true)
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
