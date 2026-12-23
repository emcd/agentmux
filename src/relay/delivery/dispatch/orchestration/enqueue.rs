//! Async-delivery enqueue: task admission to per-target workers,
//! including the lazy legacy-terminal election. ACP and
//! supervised-adapter targets never elect here — their bounded
//! workers are installed by the startup elections.

use std::sync::Arc;

use serde_json::json;
use tokio::sync::mpsc as tokio_mpsc;

use super::super::super::super::{AsyncDeliveryTask, RelayError};
use super::super::super::async_worker::WorkerDispatch;
use super::super::worker::{
    WorkerTransportContext, WorkerTransportSource, spawn_async_delivery_worker,
};
use crate::relay::delivery::DeliveryContext;

pub(in crate::relay) fn enqueue_async_delivery(
    delivery: &Arc<DeliveryContext>,
    task: AsyncDeliveryTask,
) -> Result<(), RelayError> {
    enqueue_delivery_task(delivery, task)
}

pub(super) fn enqueue_delivery_task(
    delivery: &Arc<DeliveryContext>,
    task: AsyncDeliveryTask,
) -> Result<(), RelayError> {
    let bounded_acp_queue =
        super::super::super::async_worker::task_uses_acp_transport(&task);
    // Supervised adapter members share the pre-created-worker rule:
    // their bounded worker is installed by the eager startup
    // election, so a send racing that election (or following a
    // worker loss) refuses typed instead of lazily electing an
    // unbounded worker beside it — the race that silently dropped
    // the pending bound for every not-yet-elected adapter target.
    let supervised_adapter =
        super::super::super::async_worker::task_is_supervised_adapter(&task);
    let worker_unavailable = |task: &AsyncDeliveryTask| {
        if supervised_adapter {
            super::super::super::super::relay_error(
                "runtime_adapter_worker_unavailable",
                "supervised adapter worker is unavailable for target \
                 session (election runs at bundle startup)",
                Some(json!({
                    "target_session": task.target_session,
                })),
            )
        } else {
            super::super::super::super::relay_error(
                "runtime_acp_worker_unavailable",
                "ACP worker is unavailable for target session",
                Some(json!({
                    "target_session": task.target_session,
                })),
            )
        }
    };
    let key = super::super::super::async_worker::build_worker_key(
        task.bundle.bundle_name.as_str(),
        task.runtime_directory.as_path(),
        task.target_session.as_str(),
    );
    if (bounded_acp_queue || supervised_adapter)
        && !super::super::super::async_worker::worker_exists(
            delivery.async_registry(),
            &key,
        )?
    {
        return Err(worker_unavailable(&task));
    }
    match super::super::super::async_worker::try_existing_worker(
        delivery.async_registry(),
        &key,
        task,
    )? {
        WorkerDispatch::Accepted => Ok(()),
        WorkerDispatch::Closing(task) => {
            // The target's worker is draining for relay shutdown. Record the drop
            // on the observability floor and stop; spawning here would resurrect a
            // worker mid-shutdown and clobber the closing registry entry the
            // shutdown barrier still counts (an accept-after-drain regression).
            super::super::super::async_worker::complete_task_on_shutdown(
                delivery, &task,
            );
            Ok(())
        },
        // Reported as an error rather than resolved as a delivery outcome: nothing
        // was admitted for this task yet, and the condition is about the target
        // rather than about this message. The sender is told the target is
        // fail-stopped so it stops sending, instead of collecting one
        // indistinguishable non-delivery receipt per attempt.
        WorkerDispatch::FailStopped(task) => Err(fail_stopped_error(&task)),
        // A worker that was never there and one whose receiver has since dropped
        // are the same instruction to a spawner: there is no live worker, make
        // one. They differ only for an observer counting closed notification
        // paths, which is not this path's concern.
        WorkerDispatch::Missing(task) | WorkerDispatch::Dropped(task) => {
            // ACP and supervised-adapter workers are pre-created by
            // the startup election and never lazily created here.
            // Reaching the new-worker path with such a task means
            // its worker has gone away (or its election has not run
            // yet), so report it unavailable rather than spin up a
            // non-bootstrap, unbounded worker beside the election.
            // This guard makes the rest of this arm provably
            // legacy-terminal, so the worker created below is
            // always unbounded.
            if bounded_acp_queue || supervised_adapter {
                return Err(worker_unavailable(&task));
            }
            // Resolved before anything is registered, from the task electing this
            // worker. The transport kind is a property of the target rather than
            // of this message, so resolving it here is what lets the worker build
            // once at spawn — and it means a target whose member cannot be
            // resolved is reported to this sender synchronously instead of being
            // handed to a worker that would discover it later. Registering first
            // would leave an entry with a live sender and no worker behind it.
            let transport_context =
                WorkerTransportContext::resolve(delivery, &task)?;
            let (sender, receiver) =
                tokio_mpsc::unbounded_channel::<AsyncDeliveryTask>();
            let pending =
                std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            // The registry insert is the election, and it happens before anything
            // is spawned. Two concurrent first sends both reach this arm; only the
            // one that installs an entry owns the target, and only it starts a
            // worker. Spawning first and registering after let both start, let the
            // second registration orphan the first — which still held and executed
            // a task — and then let that orphan's exit delete the survivor's entry.
            match super::super::super::async_worker::register_worker_if_absent(
                delivery.async_registry(),
                key.clone(),
                sender.clone(),
                pending.clone(),
                // Unbounded: this arm elects workers only for legacy
                // terminal transports (ACP and supervised-adapter
                // tasks refused above), whose startup elections own
                // the pending bound.
                false,
            )? {
                Some(owner) => {
                    sender.send(task).map_err(|source| {
                        super::super::super::super::relay_error(
                            "internal_unexpected_failure",
                            "failed to enqueue async delivery task",
                            Some(json!({"cause": source.to_string()})),
                        )
                    })?;
                    spawn_async_delivery_worker(
                        Arc::clone(delivery),
                        key,
                        owner,
                        receiver,
                        pending,
                        WorkerTransportSource::Direct(transport_context),
                    );
                    Ok(())
                },
                // Lost the election: someone installed between the lookup above and
                // this claim. Hand the task to the owner they installed rather than
                // to the channel nothing will ever read.
                None => dispatch_to_installed_owner(delivery, &key, task),
            }
        },
    }
}

/// Dispatches a task to whichever worker won the registration race.
///
/// Deliberately not a retry loop. Reaching `Missing` here means the owner
/// installed and vanished inside this window, which is not a condition the relay
/// can resolve by trying again — reporting it names the state instead of
/// spinning.
fn dispatch_to_installed_owner(
    delivery: &Arc<DeliveryContext>,
    key: &super::super::super::async_worker::AsyncWorkerKey,
    task: AsyncDeliveryTask,
) -> Result<(), RelayError> {
    match super::super::super::async_worker::try_existing_worker(
        delivery.async_registry(),
        key,
        task,
    )? {
        WorkerDispatch::Accepted => Ok(()),
        WorkerDispatch::Closing(task) => {
            super::super::super::async_worker::complete_task_on_shutdown(
                delivery, &task,
            );
            Ok(())
        },
        WorkerDispatch::FailStopped(task) => Err(fail_stopped_error(&task)),
        WorkerDispatch::Missing(task) | WorkerDispatch::Dropped(task) => {
            Err(super::super::super::super::relay_error(
                "internal_unexpected_failure",
                "target worker was replaced while the delivery was being enqueued",
                Some(json!({"target_session": task.target_session})),
            ))
        },
    }
}

/// The error a fail-stopped target refuses every send with.
///
/// It names the condition rather than the message, because the message is not
/// what went wrong: the relay could not establish that a previous generation had
/// stopped writing to this target, and starting a second one alongside it is the
/// hazard the fence exists to avoid.
fn fail_stopped_error(task: &AsyncDeliveryTask) -> RelayError {
    super::super::super::super::relay_error(
        "delivery_target_fail_stopped",
        "target is fail-stopped: a previous generation was not observed to cease",
        Some(json!({"target_session": task.target_session})),
    )
}
