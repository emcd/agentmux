//! What a worker is constructed from, and how one generation is built.
//!
//! The transport *kind* is settled by configuration before any worker exists,
//! so it is resolved at the spawn site and reused for every generation this
//! worker goes on to build — which is what makes a replacement the same
//! construction as the original rather than a second path that has to agree
//! with it.

use std::sync::Arc;
use std::sync::OnceLock;
#[cfg(test)]
use std::time::Duration;

use tokio::{runtime::Handle, sync::mpsc::UnboundedReceiver};

use crate::protocol::DeliveryDoorbell;
use crate::protocol::identity::{
    ConsumerBinding, ConsumerGenerationId, DeliveryTargetId,
};
use crate::relay::delivery::DeliveryContext;
use crate::relay::delivery::LedgerMailboxConsumer;
use crate::relay::delivery::admission::{
    GenerationRejection, claim_consumer_generation, register_doorbell,
    replace_consumer_generation,
};
use crate::relay::delivery::async_worker::report_resolved_member;
use crate::relay::delivery::fence::FenceVerdict;
#[cfg(test)]
use crate::relay::supervisor::{
    BindRefusal, BoundAdapter, RetiredAdapter, Supervisor, TransportFailure,
};
use crate::relay::{AsyncDeliveryTask, RelayError, relay_error};
#[cfg(test)]
use crate::transports::build_supervisor_config;
use crate::transports::{DeliveryExecutorContext, TransportImpl};
use crate::{configuration::BundleMember, envelope::PromptBatchSettings};

use super::super::super::async_worker::{
    AsyncWorkerKey, WorkerOwner, bind_worker_consumer_generation,
};
#[cfg(feature = "pty")]
use super::super::envelope::build_pty_transport;
use super::super::envelope::{
    build_acp_driver_services, build_worker_transport,
};
use super::super::payload::resolve_target_member;
use super::run::run_async_delivery_worker;

pub(super) const ASYNC_WORKER_POLL_INTERVAL_MS: u64 = 100;
/// Held back from the shutdown fence for the work that follows its verdict:
/// terminalizing members the collectors did not resolve, unregistering the
/// worker, and returning to a caller that still has its own teardown to run. A
/// fence that spent the entire remaining grace would satisfy its own bound and
/// leave every one of those to be cut off by the forced exit.
pub(super) const SHUTDOWN_FENCE_RESERVE_MS: u64 = 300;

/// What a worker builds its transport from, fixed at spawn and reused for every
/// generation it goes on to build.
///
/// The transport *kind* is a property of the target, settled by configuration
/// before any message exists. Holding that decision here rather than reading it
/// off whichever task arrives first is what lets construction happen once at
/// spawn, and what makes a replacement generation the same construction as the
/// original rather than a second code path that has to agree with it.
pub(in crate::relay::delivery::dispatch) enum WorkerTransportSource {
    /// ACP targets, whose runtime comes from a driver-owned supervised bootstrap.
    Acp(AcpWorkerBootstrap),
    /// Pty targets elected at bring-up, carrying the member the startup pass
    /// resolved. Builds through the same factored Pty construction as the
    /// `Direct` session-type dispatch below — the variant names the
    /// provenance (bring-up election), not a second build path.
    #[cfg(feature = "pty")]
    Pty(PtyWorkerBootstrap),
    /// Every other target, from inputs the spawn site resolved.
    Direct(WorkerTransportContext),
}

/// The construction inputs for a non-ACP transport, resolved at the spawn site.
///
/// Every field was already in the spawn site's hands — it is holding the task
/// that elected it — so the lazy read this replaces was never buying information.
/// It only deferred a construction failure past the point where the sender could
/// still be told synchronously, and left the worker with two construction paths
/// where the target only ever justified one.
#[derive(Clone)]
pub(in crate::relay::delivery::dispatch) struct WorkerTransportContext {
    pub(in crate::relay::delivery::dispatch) namespace: String,
    pub(in crate::relay::delivery::dispatch) runtime_directory:
        std::path::PathBuf,
    pub(in crate::relay::delivery::dispatch) target_session: String,
    /// `None` only for a relay-wide (UI) target. A configured coder target whose
    /// member is missing fails resolution instead of arriving here as `None`,
    /// which is what lets the builder treat absence as "UI" without a second flag.
    pub(in crate::relay::delivery::dispatch) target_member:
        Option<BundleMember>,
}

impl WorkerTransportContext {
    /// Resolves a worker's construction inputs from the task electing its spawn.
    pub(in crate::relay::delivery::dispatch) fn resolve(
        delivery: &Arc<DeliveryContext>,
        task: &AsyncDeliveryTask,
    ) -> Result<Self, RelayError> {
        let target_member = resolve_target_member(delivery, task)?.cloned();
        Ok(Self {
            namespace: task.bundle.bundle_name.clone(),
            runtime_directory: task.runtime_directory.clone(),
            target_session: task.target_session.clone(),
            target_member,
        })
    }
}

#[derive(Clone)]
pub(in crate::relay::delivery::dispatch) struct AcpWorkerBootstrap {
    pub(in crate::relay::delivery::dispatch) target_member: BundleMember,
    pub(in crate::relay::delivery::dispatch) runtime_directory:
        std::path::PathBuf,
    /// Per-bundle choice-queue bound, captured into the chooser closure at worker
    /// construction so it no longer rides every delivery task and choice.
    pub(in crate::relay::delivery::dispatch) choices_pending_max: usize,
}

/// The construction inputs for a Pty target elected at bring-up, resolved
/// from the configured member rather than from whichever delivery task
/// happens to arrive first.
///
/// The fields are the same ones [`WorkerTransportContext`] carries for the
/// lazy path on purpose: bring-up election and first-delivery election must
/// construct from the same inputs, or the "one worker per target" guarantee
/// would rest on two resolutions agreeing. The build itself is shared too —
/// the `Pty` arm of [`build_transport`] routes through the factored Pty
/// construction the `Direct` session-type dispatch uses — so the variant
/// records provenance without introducing a second construction path.
#[cfg(feature = "pty")]
#[derive(Clone)]
pub(in crate::relay::delivery::dispatch) struct PtyWorkerBootstrap {
    pub(in crate::relay::delivery::dispatch) namespace: String,
    pub(in crate::relay::delivery::dispatch) runtime_directory:
        std::path::PathBuf,
    pub(in crate::relay::delivery::dispatch) target_member: BundleMember,
}

/// Spawns the per-target async delivery worker as a tokio task.
///
/// The worker runs a produce-only loop: it receives tasks, places each one's
/// payload in its target's mailbox, and supervises the generation. It writes
/// nothing and collects no outcome, because the target's transport owns the
/// executor that does both. Blocking IO, coalescing, ACP bootstrap/respawn, and
/// readiness mirroring all live inside the transports. Shutdown is observed via
/// `shutdown_requested()` polled between receives.
pub(in crate::relay::delivery::dispatch) fn spawn_async_delivery_worker(
    delivery: Arc<DeliveryContext>,
    key: AsyncWorkerKey,
    owner: WorkerOwner,
    receiver: UnboundedReceiver<AsyncDeliveryTask>,
    pending: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    source: WorkerTransportSource,
) {
    delivery_runtime_handle().spawn(async move {
        run_async_delivery_worker(
            delivery, key, owner, receiver, pending, source,
        )
        .await;
    });
}

/// Resolves the tokio runtime handle that hosts delivery worker tasks.
///
/// In production the relay binary runs under `#[tokio::main]`, so a current
/// runtime handle is always available and we reuse it. In CLI/test contexts
/// where workers are enqueued without an ambient runtime (one-shot
/// `request_relay` callers, startup helpers driven directly from sync
/// tests), a process-wide fallback multi-thread runtime is created on
/// demand. The fallback is multi-thread with a blocking pool because the
/// transports' internal delivery tasks submit blocking IO via
/// `spawn_blocking`.
fn delivery_runtime_handle() -> Handle {
    if let Ok(handle) = Handle::try_current() {
        return handle;
    }
    static DELIVERY_RUNTIME: OnceLock<tokio::runtime::Runtime> =
        OnceLock::new();
    DELIVERY_RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .thread_name("agentmux-delivery")
                .build()
                .expect("build agentmux delivery fallback runtime")
        })
        .handle()
        .clone()
}

/// How this generation comes to own its target's mailbox.
///
/// The two are genuinely different acts and only the caller knows which applies:
/// a first generation takes a target nobody holds, while a replacement takes one
/// from an incumbent and may do so only behind a positive fence verdict for it.
/// Naming the outgoing generation is what keeps a verdict from being spent on
/// whichever generation happens to be active by the time the flip runs.
#[derive(Clone, Copy, Debug)]
pub(super) enum ConsumerGenerationStep {
    /// The worker's first generation, for a target no consumer holds.
    Claim,
    /// A replacement for `outgoing`, whose fence reached a positive verdict.
    Replace { outgoing: ConsumerGenerationId },
}

/// One generation, everything it owns, and the identity it consumes under.
pub(super) struct BuiltGeneration {
    pub(super) transport: TransportImpl,
    /// The generation this one consumes its target's mailbox under, which the
    /// worker names as outgoing when it builds the next.
    pub(super) binding: ConsumerBinding,
}

/// Lifecycle host for one target's supervised adapter generations:
/// one supervisor instance (one resume store) across the worker's
/// replacements — launch/bind once, then retire/admit per
/// generation. Traffic over the supervisor pipe is a named
/// follow-on; this host owns launch, bind, fence, and resume
/// continuity only, and delivery traffic keeps its existing
/// transport path until that follow-on lands.
///
/// STAGED (activation-gated): exercised only by isolated
/// lifecycle tests. The delivery worker must NOT launch from
/// here pre-activation — building the in-process transport for
/// the same target as well would give one target two payload
/// owners (shadow spawn). The single-owner flip lands with the
/// supervisor-pipe traffic follow-on.
#[cfg(test)]
pub(super) struct SupervisedHost {
    supervisor: Supervisor,
    bound: Option<BoundAdapter>,
    retired: Option<RetiredAdapter>,
    grace: Duration,
}

#[cfg(test)]
impl SupervisedHost {
    fn launch(member: &BundleMember) -> Result<Self, RelayError> {
        let config = build_supervisor_config(member).map_err(|error| {
            relay_error(
                "runtime_transport_startup_failed",
                error.reason.as_str(),
                Some(serde_json::json!({
                    "target_session": member.id,
                    "code": error.code,
                    "details": error.details,
                })),
            )
        })?;
        Self::launch_with_config(config)
    }

    fn launch_with_config(
        config: crate::relay::AdapterSupervisorConfig,
    ) -> Result<Self, RelayError> {
        let target = config.target_session.clone();
        let grace = Duration::from_millis(config.handshake_timeout_ms);
        let supervisor = Supervisor::new(config)
            .map_err(|failure| failure_to_relay(&target, &failure))?;
        let bound = supervisor
            .launch_and_bind()
            .map_err(|refusal| refusal_to_relay(&target, refusal))?;
        Ok(Self {
            supervisor,
            bound: Some(bound),
            retired: None,
            grace,
        })
    }

    fn admit(&mut self) -> Result<(), BindRefusal> {
        let Some(proof) = self.retired.take() else {
            return Err(BindRefusal::Refused(TransportFailure::binding(
                "supervised host has no retired proof to admit on",
                None,
            )));
        };
        match self.supervisor.admit_replacement(&proof) {
            Ok(bound) => {
                self.bound = Some(bound);
                Ok(())
            },
            Err(refusal) => {
                self.retired = Some(proof);
                Err(refusal)
            },
        }
    }

    /// Retires the bound generation under its supervisor: fence,
    /// sweep where required, and the verdict. Positive only.
    fn retire(&mut self) -> bool {
        let Some(mut bound) = self.bound.take() else {
            return matches!(
                self.retired.as_ref().map(|proof| proof.verdict()),
                Some(FenceVerdict::Positive)
            );
        };
        let positive = match self.supervisor.retire(&mut bound, self.grace) {
            Ok(proof) => {
                let positive =
                    matches!(proof.verdict(), FenceVerdict::Positive);
                self.retired = Some(proof);
                positive
            },
            Err(_) => false,
        };
        self.bound = Some(bound);
        positive
    }
}

#[cfg(test)]
fn failure_to_relay(target: &str, failure: &TransportFailure) -> RelayError {
    relay_error(
        failure.code.as_str(),
        failure.reason.as_str(),
        Some(serde_json::json!({
            "target_session": target,
            "code": failure.code,
            "details": failure.details,
        })),
    )
}

#[cfg(test)]
fn refusal_to_relay(target: &str, refusal: BindRefusal) -> RelayError {
    match refusal {
        BindRefusal::Refused(failure) => failure_to_relay(target, &failure),
        BindRefusal::HelloTimeout => relay_error(
            "relay.adapter_hello_timeout",
            "supervised adapter did not complete its handshake",
            Some(serde_json::json!({ "target_session": target })),
        ),
        BindRefusal::Lost(reason) => relay_error(
            "relay.adapter_lost",
            reason.as_str(),
            Some(serde_json::json!({ "target_session": target })),
        ),
        BindRefusal::PingFailed(reason) => relay_error(
            "relay.adapter_ping_failed",
            reason.as_str(),
            Some(serde_json::json!({ "target_session": target })),
        ),
        BindRefusal::Occupied(reason) => relay_error(
            "relay.adapter_occupied",
            reason.as_str(),
            Some(serde_json::json!({ "target_session": target })),
        ),
        BindRefusal::UncertainCleanup { reason, handle } => {
            // Dropping the handle is the documented wedge: the
            // child was already terminated best-effort by its
            // Drop and the slot stays failed/stopped inside the
            // discarded supervisor instance. The typed refusal
            // still reaches the triggering task.
            drop(handle);
            relay_error(
                "relay.adapter_uncertain_cleanup",
                reason.as_str(),
                Some(serde_json::json!({ "target_session": target })),
            )
        },
    }
}

/// Launches (first generation) or admits (replacement) the
/// supervised host for `member`, off the async runtime: spawn and
/// handshake are blocking calls with their own bounds.
#[cfg(test)]
async fn launch_or_admit_supervised(
    existing: Option<SupervisedHost>,
    member: &BundleMember,
) -> Result<Option<SupervisedHost>, RelayError> {
    if member.adapter.is_none() {
        return Ok(None);
    }
    let member = member.clone();
    let target = member.id.clone();
    let joined = tokio::task::spawn_blocking(move || match existing {
        Some(mut host) => {
            host.admit()
                .map_err(|refusal| refusal_to_relay(&member.id, refusal))?;
            Ok(host)
        },
        None => SupervisedHost::launch(&member),
    })
    .await;
    match joined {
        Ok(result) => result.map(Some),
        Err(join_error) => Err(relay_error(
            "runtime_transport_startup_failed",
            "supervised adapter launch panicked",
            Some(serde_json::json!({
                "target_session": target,
                "details": join_error.to_string(),
            })),
        )),
    }
}

/// Builds one generation: the identity it consumes under, the doorbell the relay
/// rings for it, and the transport whose executor drives both.
///
/// One function for both the worker's first generation and every replacement it
/// builds after a positive fence verdict. They must be the same construction: a
/// replacement that differed from the original would be a second transport kind
/// for one target, which the transport-abstraction contract does not allow. The
/// generation and the doorbell are inside that sameness rather than beside it —
/// a replacement that forgot either would be a consumer with no entitlement, or
/// a target reachable only by the poll.
///
/// **The generation is issued before the transport is built**, because the
/// transport is what will consume under it: an executor spawned by a
/// construction that had not yet been given an identity would have nothing to
/// bind to. A construction that then fails leaves the generation issued and the
/// target held, which is the worker's failure path's business — it unregisters,
/// and the reap that rides the unregister is what gives the target up. That is
/// why the generation is recorded on the registry entry here rather than on the
/// worker's success path: the reap names what the entry carries, so an entry
/// that only learned of a generation once its transport was built could never
/// release one whose transport was not.
///
/// **The doorbell is registered before the transport too**, which reverses the
/// order this had while nothing waited on one. The executor is spawned inside
/// `startup`, so a registration made afterwards would leave a window in which an
/// entry admitted to a live executor rang nothing — recoverable, since the
/// executor polls, but recoverable is a worse answer than unrepresentable when
/// the cost of the other order is a stale registration for a target that never
/// got a transport. Nothing rings such a registration: an entry reaches a mailbox
/// only through a worker's own intake, and this worker is about to end.
#[allow(clippy::too_many_arguments)]
pub(super) async fn build_generation(
    delivery: &Arc<DeliveryContext>,
    key: &AsyncWorkerKey,
    owner: WorkerOwner,
    source: &WorkerTransportSource,
    batch_settings: PromptBatchSettings,
    readiness_changed: &std::sync::Arc<tokio::sync::Notify>,
    step: ConsumerGenerationStep,
) -> Result<BuiltGeneration, RelayError> {
    let target = consumer_target(key);
    let generation = issue_consumer_generation(delivery, &target, step)?;
    // Recorded on the registry entry in the same breath as it is issued, because
    // the entry is what the reap reads to name this generation and the reap is
    // the only thing that gives a target up. Binding here rather than on the
    // worker's success path is what covers a construction that fails after this
    // point: the generation is already held, and the failure path's unregister
    // has to be able to name it or the target is held for the life of the
    // process. A replacement rebinds for the same reason — it issues a new
    // identifier, and an entry still naming the outgoing one would leave the
    // incoming generation just as unreleasable.
    bind_worker_consumer_generation(
        delivery.async_registry(),
        key,
        owner,
        generation,
    );
    let binding = ConsumerBinding::new(target.clone(), generation);
    let doorbell = register_generation_doorbell(delivery, &target);
    let executor = executor_context(delivery, &binding, doorbell);
    // Pre-activation staging: a member whose profile names an
    // adapter registration still builds its in-process transport
    // here, exactly once. The staged SupervisedHost launches
    // nothing on this path until the single-owner flip lands
    // with the supervisor-pipe traffic follow-on — launching it
    // beside the in-process driver would shadow-spawn a second
    // payload owner for the same target.
    let transport = build_transport(
        delivery,
        key,
        owner,
        source,
        batch_settings,
        readiness_changed,
        executor,
    )
    .await?;
    Ok(BuiltGeneration { transport, binding })
}

/// What the relay injects so this generation's executor can consume its target.
///
/// Assembled here because this is the one place that holds all four parts at
/// once: the binding just issued, the doorbell just registered, and the two
/// `[delivery]` durations. The executor paces itself by the same poll interval
/// this worker uses, so a missed ring costs the same delay on both sides of the
/// mailbox rather than two unrelated ones.
fn executor_context(
    delivery: &Arc<DeliveryContext>,
    binding: &ConsumerBinding,
    doorbell: DeliveryDoorbell,
) -> DeliveryExecutorContext {
    let configuration = delivery.delivery_configuration();
    DeliveryExecutorContext {
        consumer: LedgerMailboxConsumer::bind(delivery, binding.clone()),
        doorbell,
        poll_interval: std::time::Duration::from_millis(
            ASYNC_WORKER_POLL_INTERVAL_MS,
        ),
        unreachable_dwell: std::time::Duration::from_millis(
            configuration.unreachable_dwell_ms,
        ),
    }
}

/// Takes the target's mailbox for this generation, by whichever act the step
/// names.
///
/// A replacement resolves what the outgoing generation had declared and not
/// acknowledged, and those members are reported here rather than swallowed: each
/// still owes its sender a terminal outcome, and the ledger call that resolved
/// them deliberately emits none.
fn issue_consumer_generation(
    delivery: &Arc<DeliveryContext>,
    target: &DeliveryTargetId,
    step: ConsumerGenerationStep,
) -> Result<ConsumerGenerationId, RelayError> {
    match step {
        ConsumerGenerationStep::Claim => {
            claim_consumer_generation(delivery, target)
                .map_err(|rejection| generation_failure(step, rejection))
        },
        ConsumerGenerationStep::Replace { outgoing } => {
            // Positive by construction: this arm is reached only from the
            // positive branch of a fence verdict the worker has already
            // observed, and the ledger refuses anything else.
            let replacement = replace_consumer_generation(
                delivery,
                target,
                outgoing,
                FenceVerdict::Positive,
            )
            .map_err(|rejection| generation_failure(step, rejection))?;
            for member in &replacement.resolved {
                report_resolved_member(
                    delivery,
                    member,
                    None,
                    Some(
                        "the delivery generation was replaced before this unit was acknowledged",
                    ),
                );
            }
            Ok(replacement.generation)
        },
    }
}

/// Turns a refused claim or replacement into a construction failure.
///
/// A refusal here is a relay defect rather than a target problem: the worker's
/// own registration is what guarantees at most one worker per target, and the
/// reap that rides an unregister is what gives a target up, so a target that is
/// still held when a fresh worker claims it means one of those did not happen.
/// Failing construction is the loud reading — the worker resolves what it was
/// elected to carry and unregisters, so the next send may elect a fresh one —
/// where taking the target anyway would put two consumers on one mailbox, which
/// is the single condition every generation check exists to exclude.
fn generation_failure(
    step: ConsumerGenerationStep,
    rejection: GenerationRejection,
) -> RelayError {
    relay_error(
        "internal_unexpected_failure",
        "the relay could not take this target's mailbox for a new delivery generation",
        Some(serde_json::json!({
            "step": format!("{step:?}"),
            "rejection": format!("{rejection:?}"),
        })),
    )
}

/// The target a generation consumes, in the neutral boundary's spelling.
fn consumer_target(key: &AsyncWorkerKey) -> DeliveryTargetId {
    DeliveryTargetId::new(
        key.namespace.as_str(),
        key.runtime_directory.as_path(),
        key.target_session.as_str(),
    )
}

/// Registers the doorbell the relay rings for this generation's target, and
/// returns the handle its executor waits on.
///
/// Built here rather than beside `readiness_changed`, which belongs to the
/// worker and outlives every generation it goes on to build. A doorbell belongs
/// to the generation that waits on it, so registering as the generation is built
/// is what ties the two together.
///
/// **This is the only thing that displaces a registration.** Neither the reap
/// nor the fenced replacement clears one, so a generation's doorbell is
/// superseded by its successor's rather than removed when its own generation
/// ends. That is deliberate and load-bearing: both of those run behind the
/// target they act on, so a successor can already have registered here by the
/// time either reaches the ledger, and a clear would take the successor's
/// registration — which nothing would replace, since this runs once per
/// generation.
///
/// What the relay is handed is a closure, not the handle itself, so the relay
/// never learns what it rings — the same opaque shape a transport's readiness
/// notifier already has, invoked for a new event rather than through new
/// machinery. What the closure rings is the neutral [`DeliveryDoorbell`] this
/// returns, which is what the generation's delivery-loop executor waits on.
///
/// Registered *before* the transport is built, because the transport spawns the
/// executor that waits on this. A registration made afterwards would leave a
/// window in which an entry admitted to a live executor rang nothing; the other
/// order leaves at worst a stale registration for a generation whose construction
/// failed, and nothing rings one of those, since an entry reaches a mailbox only
/// through a worker's own intake and that worker is about to end.
fn register_generation_doorbell(
    delivery: &Arc<DeliveryContext>,
    target: &DeliveryTargetId,
) -> DeliveryDoorbell {
    let doorbell = DeliveryDoorbell::new();
    let ring = doorbell.clone();
    register_doorbell(
        delivery,
        target,
        std::sync::Arc::new(move || ring.ring()),
    );
    doorbell
}

/// The transport half of building a generation, separated so the identity and
/// the doorbell above are settled before anything can consume under them.
///
/// `owner` is Pty-only construction input (the elected attempt the Pty build
/// attributes its recorded failure to); other transports ignore it, hence the
/// allow in builds without the Pty feature.
#[cfg_attr(not(feature = "pty"), allow(unused_variables))]
async fn build_transport(
    relay: &Arc<DeliveryContext>,
    key: &AsyncWorkerKey,
    owner: WorkerOwner,
    source: &WorkerTransportSource,
    batch_settings: PromptBatchSettings,
    readiness_changed: &std::sync::Arc<tokio::sync::Notify>,
    executor: DeliveryExecutorContext,
) -> Result<TransportImpl, RelayError> {
    match source {
        WorkerTransportSource::Acp(bootstrap) => {
            let services = build_acp_driver_services(relay, key, bootstrap);
            let mut transport = TransportImpl::acp(
                bootstrap.target_member.clone(),
                bootstrap.runtime_directory.clone(),
                key.namespace.clone(),
                services,
                batch_settings,
                executor,
            );
            // The bootstrap runs supervised in the background; construction itself
            // cannot fail here, which is why only the Direct arm returns an error.
            // The executor is spawned by the bootstrap's own `startup`, once there
            // is a client for it to write through.
            if let TransportImpl::Acp(driver) = &mut transport {
                driver.start_bootstrap();
            }
            Ok(transport)
        },
        WorkerTransportSource::Direct(context) => {
            let notify = std::sync::Arc::clone(readiness_changed);
            let readiness_notifier: crate::tmux::ReadinessNotifier =
                std::sync::Arc::new(move || notify.notify_waiters());
            build_worker_transport(
                relay,
                context,
                key,
                batch_settings,
                readiness_notifier,
                executor,
                #[cfg(feature = "pty")]
                owner,
            )
            .await
        },
        // Bring-up-elected Pty construction. Builds through the same factored
        // `build_pty_transport` the `Direct` session-type dispatch uses, so
        // the variant records provenance without introducing a second build.
        //
        // ASYMMETRY, READ BEFORE ADDING A REFUSE-TO-RECREATE GUARD: the
        // delivery-time `Missing`-arm rebuild produces a `Direct`-sourced
        // worker for a Pty target while eager startup builds `Pty`-sourced.
        // Both converge at `build_pty_transport`, so behavior is identical
        // today — but a future ACP-style refuse-to-recreate guard keyed on
        // the variant would misread a lazily rebuilt Pty worker as foreign.
        #[cfg(feature = "pty")]
        WorkerTransportSource::Pty(bootstrap) => {
            build_pty_transport(
                &bootstrap.target_member,
                bootstrap.namespace.as_str(),
                bootstrap.runtime_directory.as_path(),
                relay,
                executor,
                owner,
            )
            .await
        },
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::configuration::{
        AcpChannel, AcpTargetConfiguration, AdapterLaunchRecord,
        TargetConfiguration,
    };

    use super::*;

    fn reference_adapter() -> PathBuf {
        let mut path = std::env::current_exe().expect("test executable path");
        path.pop();
        if path.file_name().and_then(|name| name.to_str()) == Some("deps") {
            path.pop();
        }
        path.join("agentmux-adapter")
    }

    #[test]
    fn supervised_host_launches_retires_and_admits() {
        let _serial = crate::relay::supervisor::GROUP_TEST_SERIALIZER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = tempfile::TempDir::new().expect("tempdir");
        let script = dir.path().join("adapter.toml");
        std::fs::write(&script, "[clock]\nadvances_ms = []\n")
            .expect("fixture writes");
        let member = BundleMember {
            id: "alpha".to_string(),
            name: None,
            working_directory: Some(dir.path().to_path_buf()),
            target: TargetConfiguration::Acp(AcpTargetConfiguration {
                channel: AcpChannel::Stdio,
                command: Some("opencode acp".to_string()),
                url: None,
                headers: Vec::new(),
            }),
            coder_session_id: None,
            policy_id: None,
            environment: Vec::new(),
            adapter: Some(AdapterLaunchRecord {
                registration: "reference".to_string(),
                executable: reference_adapter(),
                arguments: Vec::new(),
            }),
        };
        // The mapped config is the host's launch shape; the
        // reference adapter additionally needs its fixture script
        // (and rejects the acp mapping's --agent-command), so the
        // test substitutes its args wholesale. Real ACP adapters
        // take --agent-command instead. The ACP mapping is used
        // here because it is the cooperative (sweep-free) shape:
        // retire must certify Positive on this path, while
        // sweep-required deployments downgrade by design.
        let mut config =
            build_supervisor_config(&member).expect("mapping builds");
        config.args =
            vec!["--script".to_string(), script.display().to_string()];
        let mut host =
            SupervisedHost::launch_with_config(config).expect("host launches");
        assert_eq!(
            host.bound.as_ref().expect("bound").generation(),
            1,
            "first launch binds generation 1"
        );
        assert!(host.retire(), "retire proves cessation");
        assert!(
            host.retired
                .as_ref()
                .is_some_and(|proof| proof.unswept_payloads().is_empty()),
            "positive retire records no unswept payloads"
        );
        host.admit().expect("admit on the positive proof");
        assert_eq!(
            host.bound.as_ref().expect("bound").generation(),
            2,
            "admission issues generation 2 on the same store"
        );
        assert!(host.retire(), "second retire also proves cessation");
    }

    #[tokio::test]
    async fn supervised_launch_is_absent_without_adapter_identity() {
        let member = BundleMember {
            id: "alpha".to_string(),
            name: None,
            working_directory: None,
            target: TargetConfiguration::Acp(AcpTargetConfiguration {
                channel: AcpChannel::Stdio,
                command: Some("opencode acp".to_string()),
                url: None,
                headers: Vec::new(),
            }),
            coder_session_id: None,
            policy_id: None,
            environment: Vec::new(),
            adapter: None,
        };
        let host = launch_or_admit_supervised(None, &member)
            .await
            .expect("no adapter identity launches nothing");
        assert!(host.is_none(), "in-process driver path stays unhosted");
    }

    /// Pre-activation staging pin: a member whose profile carries
    /// an adapter registration builds its in-process transport
    /// exactly once and launches NO adapter process. The staged
    /// host stays exercised only by the isolated lifecycle tests
    /// above until the single-owner flip lands with the
    /// supervisor-pipe traffic follow-on; launching it here
    /// beside the in-process driver would shadow-spawn a second
    /// payload owner for the same target.
    #[tokio::test]
    async fn supervised_member_builds_in_process_only_pre_activation() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let counter = dir.path().join("adapter-launched");
        let counting_adapter = dir.path().join("counting-adapter");
        std::fs::write(
            &counting_adapter,
            format!(
                "#!/bin/sh\necho launched >> \"{}\"\nexec sleep 30\n",
                counter.display()
            ),
        )
        .expect("counting adapter writes");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                &counting_adapter,
                std::fs::Permissions::from_mode(0o755),
            )
            .expect("counting adapter chmod");
        }
        let member = BundleMember {
            id: "alpha".to_string(),
            name: None,
            working_directory: None,
            target: TargetConfiguration::Ui,
            coder_session_id: None,
            policy_id: None,
            environment: Vec::new(),
            adapter: Some(AdapterLaunchRecord {
                registration: "counting".to_string(),
                executable: counting_adapter,
                arguments: Vec::new(),
            }),
        };
        let delivery = Arc::new(DeliveryContext::new(Default::default()));
        let runtime_directory = dir.path().join("runtime");
        let key =
            crate::relay::delivery::async_worker::registry::build_worker_key(
                "ns",
                &runtime_directory,
                "alpha",
            );
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let owner =
            crate::relay::delivery::async_worker::registry::register_worker(
                delivery.async_registry(),
                key.clone(),
                sender,
                Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                false,
            );
        let source = WorkerTransportSource::Direct(WorkerTransportContext {
            namespace: "ns".to_string(),
            runtime_directory,
            target_session: "alpha".to_string(),
            target_member: Some(member),
        });
        let built = build_generation(
            &delivery,
            &key,
            owner,
            &source,
            PromptBatchSettings::default(),
            &Arc::new(tokio::sync::Notify::new()),
            ConsumerGenerationStep::Claim,
        )
        .await
        .expect("supervised member builds on the in-process path");
        assert!(
            matches!(built.transport, TransportImpl::Ui(_)),
            "the one payload owner pre-activation is in-process"
        );
        assert!(
            !counter.exists(),
            "no adapter process launched on the worker path"
        );
    }
}
