//! Envelope and service builders used by the async-delivery worker.
//!
//! Five free fns extracted from `worker.rs`:
//! - `build_worker_transport` constructs the per-task `TransportImpl` and runs
//!   its `startup` for tmux/Pty surfaces, off the async runtime via
//!   `start_transport_off_runtime`.
//! - `build_coder_envelope`/`build_ui_envelope` build the coder vs. UI
//!   `DeliveryEnvelope`s from an `AsyncDeliveryTask`.
//! - `build_acp_driver_services`/`build_ui_transport_services` close over
//!   the relay-internal lifecycle touchpoints the ACP and UI transport
//!   drivers invoke (record-failure / mirror-state / publish-output / chooser
//!   / broadcast). These are opaque `Arc<dyn Fn>`s so `src/acp` and
//!   `src/transports` don't pull anything from `crate::relay`.
//!
//! `noop_tmux_chooser` is a private helper of `build_worker_transport` kept
//! here so the transport builder is self-contained.

use serde_json::{Value, json};
use std::sync::Arc;

use super::outcomes;
use super::payload::build_delivery_message;
use super::worker::{AcpWorkerBootstrap, WorkerTransportContext};

use crate::relay::delivery::DeliveryContext;
use crate::relay::delivery::async_worker::{
    AsyncWorkerKey, install_acp_worker_output_view, set_worker_failure,
    set_worker_readiness,
};
#[cfg(feature = "pty")]
use crate::relay::delivery::async_worker::{
    WorkerOwner, build_worker_key, install_pty_worker_output_view,
    record_construction_error, set_worker_readiness_if_owner,
};
use crate::relay::delivery::choice_state::{
    ChoiceEventContext, build_acp_chooser, invalidate_pending_for_respawn,
};
use crate::relay::stream::{
    RelayStreamEvent, StreamEventSendOutcome, broadcast_event_to_bundle_ui,
    list_registered_ui_sessions_for_bundle, send_event_to_registered_ui,
};
use crate::relay::{
    AsyncDeliveryTask, RelayError, errors::relay_error,
    identity::canonical_session_id,
};

use crate::configuration::{BundleMember, SessionType};
use crate::envelope::PromptBatchSettings;
use crate::runtime::inscriptions::emit_inscription;
#[cfg(feature = "pty")]
use crate::transports::WorkerReadinessState;
use crate::transports::{
    AcpDriverServices, ChoiceMade, ChoiceToMake, Chooser, DeliveryEnvelope,
    DeliveryExecutorContext, DeliveryMessage, StartupContext, TransportError,
    TransportImpl, UiBroadcastStatus, UiIncomingMessage, UiOutcomePhase,
    UiTransportServices, WorkerFailureReason,
};

/// Builds the [`TransportImpl`] for a non-bootstrap worker delivery, dispatching
/// on `task`'s target `SessionType`. Tmux/Pty surfaces run a cooperative
/// `startup` so the relay's `StartupContext` contract is satisfied; UI surfaces
/// receive a `UiTransport` built via `build_ui_transport_services`; Pubsub and
/// Acp variants carry their own forwarding/bootstrap path (the enqueue layer
/// rejects ACP unless a bootstrap driver already exists).
/// Maps a transport's startup failure onto the relay error the triggering task
/// resolves with.
///
/// Carries the transport's own code and details through: the reason a pty child
/// failed to spawn is the useful part, and flattening it to a generic failure at
/// the relay boundary is what left a construction error indistinguishable from a
/// target that merely went quiet.
fn startup_failure(target_session: &str, error: TransportError) -> RelayError {
    relay_error(
        "runtime_transport_startup_failed",
        error.reason.as_str(),
        Some(json!({
            "target_session": target_session,
            "code": error.code,
            "details": error.details,
        })),
    )
}

/// Runs a transport's `startup` off the async runtime and returns the started
/// transport.
///
/// The single place the relay invokes [`Transport::startup`], so the rule it
/// enforces needs no per-transport judgement: `startup` is a *synchronous*
/// method on the delivery contract, which makes every implementation of it a
/// blocking call, and a blocking call on a runtime worker thread starves
/// everything else that thread owes progress to. Deciding that per session type
/// -- pty spawns a process so it goes off-runtime, tmux only spawns threads so
/// it stays -- would be reasoning from what the implementations happen to do
/// today rather than from what the contract permits them to do, and the next
/// implementation to acquire a blocking step would inherit a decision nobody
/// revisits.
///
/// `spawn_blocking` tasks cannot be aborted, so the closure owns everything it
/// creates: a startup that is still running when its awaiting task goes away
/// must reach its own conclusion and clean up after itself. Both transports do,
/// each through a guard whose `Drop` reclaims the partial runtime.
/// Starts a transport whose `startup` performs no blocking work, on the caller's
/// own thread.
///
/// The point is not to save a task switch. A `spawn_blocking` join is a
/// dependency on the runtime living long enough to resolve it, and a worker
/// cancelled at that await has already claimed its target's consumer generation
/// — so the mailbox is left with a generation that holds it and no executor that
/// will ever peek it. Starting inline removes the window entirely for the one
/// transport that has nothing to block on.
fn start_transport_inline(
    mut transport: TransportImpl,
    context: StartupContext,
    target_session: String,
) -> Result<TransportImpl, RelayError> {
    match transport.startup(context) {
        Ok(_) => Ok(transport),
        Err(error) => Err(startup_failure(target_session.as_str(), error)),
    }
}

async fn start_transport_off_runtime(
    mut transport: TransportImpl,
    context: StartupContext,
    target_session: String,
    record_failure: Option<Arc<dyn Fn(WorkerFailureReason) + Send + Sync>>,
) -> Result<TransportImpl, RelayError> {
    tokio::task::spawn_blocking(move || match transport.startup(context) {
        Ok(_) => Ok(transport),
        Err(error) => {
            // Recorded before wrapping: the worker unregisters on
            // construction failure, so a cause recorded any later would
            // have nowhere to land, and the bring-up prime wait would
            // report a generic timeout instead of the transport's own
            // code (e.g. `pty_spawn_failed`). Mirrors the ACP driver's
            // `record_failure` service; tmux passes `None`.
            if let Some(record) = record_failure.as_ref() {
                record(WorkerFailureReason {
                    code: error.code.clone(),
                    reason: error.reason.clone(),
                });
            }
            Err(startup_failure(target_session.as_str(), error))
        },
    })
    .await
    .map_err(|join_error| {
        relay_error(
            "runtime_transport_startup_failed",
            "transport startup panicked",
            Some(json!({ "details": join_error.to_string() })),
        )
    })?
}

/// Builds a Pty worker's transport from the configured member, shared by
/// the bring-up-elected (`WorkerTransportSource::Pty`) and first-delivery
/// (`Direct` session-type dispatch) construction paths.
///
/// One build path is the point: the two election sites must construct the
/// same transport, or "one worker per target" would rest on two builds
/// agreeing. The structured failure is recorded (not just wrapped) so the
/// bring-up prime wait can report the transport's own code — the worker
/// unregisters on construction failure, so a cause recorded any later
/// would have nowhere to land.
#[cfg(feature = "pty")]
pub(super) async fn build_pty_transport(
    target_member: &BundleMember,
    namespace: &str,
    runtime_directory: &std::path::Path,
    relay: &Arc<DeliveryContext>,
    delivery: DeliveryExecutorContext,
    owner: WorkerOwner,
) -> Result<TransportImpl, RelayError> {
    // Pty target reached worker construction. The per-coder configuration is
    // read from the resolved target; the fallback covers a member whose
    // target is not a Pty configuration, which the session-type dispatch
    // should already have excluded.
    let pty_config = match &target_member.target {
        crate::configuration::TargetConfiguration::Pty(pty_cfg) => {
            crate::pty::PtyTargetConfiguration {
                initial_command: pty_cfg.initial_command.clone(),
                resume_command: pty_cfg.resume_command.clone(),
                prompt_readiness: pty_cfg.prompt_readiness.clone(),
                cols: pty_cfg.cols,
                rows: pty_cfg.rows,
                working_directory: target_member.working_directory.clone(),
                term_protocol: pty_cfg.term_protocol,
            }
        },
        _ => crate::pty::PtyTargetConfiguration {
            initial_command: String::new(),
            resume_command: String::new(),
            prompt_readiness: None,
            cols: 120,
            rows: 40,
            working_directory: target_member.working_directory.clone(),
            term_protocol: crate::configuration::TermProtocol::default(),
        },
    };
    // Mirror ACP's `MirrorStateFn` pattern (see `build_acp_driver_services`
    // above): the relay constructs the closure closing over the registry
    // handle, the target identity, and the ELECTED OWNER. The transport
    // holds an opaque `Arc<dyn Fn>` so `src/pty` does not import
    // `crate::relay`. The owner check is load-bearing: a late publisher
    // (a detached worker thread, a superseded generation) must never
    // describe its successor's attempt, so the write lands only while
    // the entry still names this owner.
    let pty_mirror_state: crate::pty::PtyMirrorStateFn = pty_mirror_closure(
        relay,
        owner,
        namespace,
        runtime_directory,
        target_member.id.as_str(),
    );
    let record_failure = {
        let key = build_worker_key(
            namespace,
            runtime_directory,
            target_member.id.as_str(),
        );
        let relay = Arc::clone(relay);
        Arc::new(move |failure: WorkerFailureReason| {
            // Recorded into the attempt's own completion: the worker
            // unregisters on construction failure, taking its entry with
            // it, but the handle outlives the entry, so the bring-up prime
            // wait holding its clone still observes the transport's own
            // cause. Attribution is owner-checked, so a stale worker can
            // never describe its successor's attempt.
            record_construction_error(
                relay.async_registry(),
                &key,
                owner,
                failure,
            );
        })
    };
    let transport = TransportImpl::pty(
        target_member.clone(),
        pty_config,
        Some(Arc::clone(&pty_mirror_state)),
        delivery,
    );
    // Propagated rather than discarded. A dropped startup error installed
    // an already-dead transport whose executor would peek a mailbox it
    // could not write, so the entries waited out the whole dwell before
    // anything reported a generic unreachable -- turning a spawn failure
    // the relay already knew about into a delayed guess.
    //
    // On failure the registry mirror is published here, strictly after
    // the construction-error record above lands: the transport reports
    // its synchronous failure locally without mirroring (see
    // `set_readiness_local`), so the registry can never show this
    // attempt as `Unavailable` while its cause is still in flight. A
    // prime-wait poll that observes `Unavailable` with no cause is
    // therefore observing a genuinely causeless terminal state — never
    // a record that has not landed yet.
    let built = start_transport_off_runtime(
        transport,
        StartupContext {
            namespace: namespace.to_string(),
            runtime_directory: runtime_directory.to_path_buf(),
            target_member: target_member.clone(),
            // Pty raises no operator choices, so a cancelling no-op
            // satisfies the contract's required resolver field.
            choose: noop_tmux_chooser(),
        },
        target_member.id.clone(),
        Some(record_failure),
    )
    .await;
    if built.is_err() {
        pty_mirror_state(WorkerReadinessState::Unavailable);
    }
    // Publish the look handle once the transport builds: the
    // handle itself is live-bound (it queries the worker thread
    // on every look and fails closed if that thread is gone), so
    // no readiness wait is needed here and a worker that comes up
    // after this point is reachable immediately — nothing is
    // published once and left stale. The entry is keyed to this
    // attempt's owner, so a respawned worker re-publishes its own
    // fresh handle here. Unbuilt transports never reach this
    // line: a failed build skips publication and keeps the
    // established stale/unavailable answer.
    if let Ok(transport) = built.as_ref() {
        install_pty_worker_output_view(
            relay.async_registry(),
            owner,
            namespace,
            runtime_directory,
            target_member.id.as_str(),
            transport.give_output(),
        );
    }
    built
}
/// Builds a non-ACP worker's transport from inputs resolved before the worker
/// existed.
///
/// Takes a [`WorkerTransportContext`] rather than a delivery task because
/// construction is a property of the *target*, not of whichever message happened
/// to arrive first. Reading it off a task made that distinction unrepresentable
/// and deferred every construction failure past the point where the spawn site
/// could still report it to the sender synchronously.
pub(super) async fn build_worker_transport(
    relay: &Arc<DeliveryContext>,
    context: &WorkerTransportContext,
    key: &AsyncWorkerKey,
    batch_settings: PromptBatchSettings,
    readiness_notifier: crate::tmux::ReadinessNotifier,
    delivery: DeliveryExecutorContext,
    // Pty-only construction input: the elected attempt the Pty build
    // attributes its recorded failure to. Other transports ignore it.
    #[cfg(feature = "pty")] owner: WorkerOwner,
) -> Result<TransportImpl, RelayError> {
    // Every transport is started, including the two that used to skip `startup`
    // entirely: `startup` is where a transport spawns its delivery-loop executor,
    // so a transport the relay never started is one whose target nothing
    // consumes.
    //
    // Where that start happens differs, and the discriminator is whether the
    // start *blocks*. `spawn_blocking` exists to keep blocking IO off a runtime
    // thread; it also makes the start depend on the runtime surviving long enough
    // to resolve the join. tmux, pty and ACP open panes, spawn children and wait
    // on them, so they pay that dependency for a reason. A UI target has no
    // external resource to open at all — it is a broadcast surface over the
    // relay's own registry — so putting its start behind a join buys nothing and
    // costs the one thing that matters here: a worker cancelled while awaiting it
    // leaves the target with a mailbox nothing will ever consume, and no executor
    // to notice.
    let startup = |target_member: &BundleMember| StartupContext {
        namespace: context.namespace.clone(),
        runtime_directory: context.runtime_directory.clone(),
        target_member: target_member.clone(),
        // tmux, pty and UI ignore the `choose` resolver (none raises operator
        // choices), so a cancelling no-op satisfies the contract's required
        // resolver field.
        choose: noop_tmux_chooser(),
    };
    let Some(target_member) = context.target_member.as_ref() else {
        // No bundle member is the relay-wide (UI) target: `WorkerTransportContext`
        // only resolves to `None` for one, since a configured coder target with no
        // member fails resolution outright.
        return start_transport_inline(
            TransportImpl::ui(
                build_ui_transport_services(relay, key),
                delivery,
            ),
            startup(&relay_wide_member(key)),
            context.target_session.clone(),
        );
    };
    match target_member.target.session_type() {
        SessionType::Tmux => {
            let transport = TransportImpl::tmux(
                batch_settings,
                Some(readiness_notifier),
                delivery,
            );
            start_transport_off_runtime(
                transport,
                startup(target_member),
                context.target_session.clone(),
                // Tmux construction has no structured cause to preserve
                // beyond the wrapped error; only the Pty path records.
                None,
            )
            .await
        },
        SessionType::Ui => start_transport_inline(
            TransportImpl::ui(
                build_ui_transport_services(relay, key),
                delivery,
            ),
            startup(target_member),
            context.target_session.clone(),
        ),
        SessionType::Pubsub => Ok(TransportImpl::Pubsub),
        #[cfg(feature = "pty")]
        SessionType::Pty => {
            // Pty target reached the non-bootstrap worker construction path.
            // The per-coder configuration is read from the resolved target; the
            // fallback arm below covers a member whose target is not a Pty
            // configuration, which the session-type dispatch above should already
            // have excluded.
            build_pty_transport(
                target_member,
                context.namespace.as_str(),
                context.runtime_directory.as_path(),
                relay,
                delivery,
                owner,
            )
            .await
        },
        #[cfg(not(feature = "pty"))]
        SessionType::Pty => Err(relay_error(
            "internal_unexpected_failure",
            "PTY target configured but pty Cargo feature is disabled",
            Some(json!({ "target_session": context.target_session })),
        )),
        SessionType::Acp => Err(relay_error(
            "internal_unexpected_failure",
            "ACP target reached the non-bootstrap worker construction path",
            Some(json!({ "target_session": context.target_session })),
        )),
        SessionType::Adapter => Err(relay_error(
            "relay.adapter_config",
            "adapter target reached the in-process transport build; \
             supervised members build exclusively through the wire \
             branch",
            Some(json!({ "target_session": context.target_session })),
        )),
    }
}

/// The synthetic member a relay-wide (UI) target is started against.
///
/// A relay-wide principal has no bundle member — that is what makes it
/// relay-wide — but `startup` takes one, and the UI transport reads nothing from
/// it: it has no runtime to establish, no pane to size, and no command to spawn.
/// Naming the target is what the field is for here, so the stub carries that and
/// nothing else.
fn relay_wide_member(key: &AsyncWorkerKey) -> BundleMember {
    BundleMember {
        id: key.target_session.clone(),
        name: None,
        working_directory: None,
        target: crate::configuration::TargetConfiguration::Ui,
        coder_session_id: None,
        policy_id: None,
        environment: Vec::new(),
        adapter: None,
    }
}

/// A cancelling no-op [`Chooser`] for a `StartupContext` whose transport raises
/// no operator choices. Never invoked; it exists only to satisfy the contract's
/// required resolver field.
fn noop_tmux_chooser() -> Chooser {
    Arc::new(|_choice: ChoiceToMake| ChoiceMade::Cancelled {
        decided_by: String::new(),
        reason_code: "choice_unsupported".to_string(),
        reason: Some(
            "tmux transport does not raise operator choices".to_string(),
        ),
    })
}

/// Builds the [`DeliveryEnvelope`] for a coder (ACP/tmux) task from its structured
/// message. Envelope-mode writes always submit with Enter; the transport renders
/// the pane envelope from `message` before paste/turn submission.
pub(super) fn build_coder_envelope(
    task: &AsyncDeliveryTask,
    message: DeliveryMessage,
) -> DeliveryEnvelope {
    DeliveryEnvelope {
        message_id: task.message_id.clone(),
        message,
        append_enter: true,
        choice_decider_sessions: task.choice_decider_sessions.clone(),
        is_receipt: task.is_receipt,
    }
}

/// Builds the relay lifecycle touchpoints the ACP worker driver invokes. Each
/// closure closes over this target's identity and the relay's own registries;
/// the driver holds them as opaque `Arc<dyn Fn>`s, so `src/acp` imports nothing
/// from `crate::relay`.
pub(super) fn build_acp_driver_services(
    delivery: &Arc<DeliveryContext>,
    key: &AsyncWorkerKey,
    bootstrap: &AcpWorkerBootstrap,
) -> AcpDriverServices {
    let namespace = key.namespace.clone();
    let runtime_directory = bootstrap.runtime_directory.clone();
    let target_session = bootstrap.target_member.id.clone();
    let choices_pending_max = bootstrap.choices_pending_max;

    AcpDriverServices {
        mirror_state: {
            let namespace = namespace.clone();
            let runtime_directory = runtime_directory.clone();
            let target_session = target_session.clone();
            let delivery = Arc::clone(delivery);
            Arc::new(move |state| {
                set_worker_readiness(
                    delivery.async_registry(),
                    namespace.as_str(),
                    runtime_directory.as_path(),
                    target_session.as_str(),
                    state,
                );
            })
        },
        record_failure: {
            let namespace = namespace.clone();
            let runtime_directory = runtime_directory.clone();
            let target_session = target_session.clone();
            let delivery = Arc::clone(delivery);
            Arc::new(move |failure| {
                set_worker_failure(
                    delivery.async_registry(),
                    namespace.as_str(),
                    runtime_directory.as_path(),
                    target_session.as_str(),
                    failure,
                );
            })
        },
        publish_output: {
            let namespace = namespace.clone();
            let runtime_directory = runtime_directory.clone();
            let target_session = target_session.clone();
            let delivery = Arc::clone(delivery);
            Arc::new(move |output_view| {
                install_acp_worker_output_view(
                    delivery.async_registry(),
                    namespace.as_str(),
                    runtime_directory.as_path(),
                    target_session.as_str(),
                    output_view,
                );
            })
        },
        broadcast_ui: {
            let namespace = namespace.clone();
            let target_session = target_session.clone();
            let delivery = Arc::clone(delivery);
            Arc::new(move |event_type: &str, payload: Value| {
                broadcast_event_to_bundle_ui(
                    &delivery,
                    namespace.as_str(),
                    &outcomes::acp_respawn_stream_event(
                        event_type,
                        namespace.as_str(),
                        target_session.as_str(),
                        payload,
                    ),
                );
            })
        },
        invalidate_choices: {
            let namespace = namespace.clone();
            let runtime_directory = runtime_directory.clone();
            let target_session = target_session.clone();
            let delivery = Arc::clone(delivery);
            Arc::new(move || {
                let context = ChoiceEventContext {
                    delivery: Arc::clone(&delivery),
                    runtime_directory: runtime_directory.clone(),
                    namespace: namespace.clone(),
                    authorized_ui_sessions:
                        list_registered_ui_sessions_for_bundle(
                            &delivery,
                            namespace.as_str(),
                        ),
                };
                if let Err(reason) = invalidate_pending_for_respawn(
                    &context,
                    target_session.as_str(),
                ) {
                    emit_inscription(
                        "relay.acp.respawn.choice_invalidate_failed",
                        &json!({
                            "namespace": namespace,
                            "target_session": target_session,
                            "reason": reason,
                        }),
                    );
                }
            })
        },
        chooser: build_acp_chooser(
            Arc::clone(delivery),
            namespace,
            runtime_directory,
            choices_pending_max,
        ),
    }
}

/// Builds the UI broadcast touchpoints the `UiTransport` invokes. Each closure
/// closes over this target's `(namespace, target_session)` and the relay's own
/// stream registry; the transport holds them as opaque `Arc<dyn Fn>`s, so
/// `src/transports` imports nothing from `crate::relay` (mirrors
/// `build_acp_driver_services`).
pub(super) fn build_ui_transport_services(
    delivery: &Arc<DeliveryContext>,
    key: &AsyncWorkerKey,
) -> UiTransportServices {
    let namespace = key.namespace.clone();
    let target_session = key.target_session.clone();
    UiTransportServices {
        broadcast_incoming: {
            let namespace = namespace.clone();
            let target_session = target_session.clone();
            let delivery = Arc::clone(delivery);
            Arc::new(move |incoming: &UiIncomingMessage| {
                let mut payload = json!({
                    "message_id": incoming.message_id,
                    "sender_session": incoming.sender_session,
                    "body": incoming.body,
                    "cc_sessions": if incoming.cc_sessions.is_empty() {
                        Value::Null
                    } else {
                        json!(incoming.cc_sessions)
                    },
                });
                if let Some(authenticated_identity) =
                    &incoming.authenticated_identity
                {
                    payload["authenticated_identity"] =
                        Value::String(authenticated_identity.clone());
                }
                if let Some(on_behalf_of) = &incoming.on_behalf_of {
                    payload["on_behalf_of"] =
                        Value::String(on_behalf_of.clone());
                }
                let event = RelayStreamEvent {
                    event_type: "incoming_message".to_string(),
                    target_session: canonical_session_id(
                        target_session.as_str(),
                        namespace.as_str(),
                    ),
                    created_at: outcomes::now_rfc3339(),
                    payload,
                };
                stream_send_to_broadcast_status(send_event_to_registered_ui(
                    &delivery,
                    namespace.as_str(),
                    target_session.as_str(),
                    &event,
                ))
            })
        },
        emit_phase: {
            let namespace = namespace.clone();
            let target_session = target_session.clone();
            let delivery = Arc::clone(delivery);
            Arc::new(move |phase: UiOutcomePhase| {
                let mut payload = serde_json::Map::new();
                payload.insert(
                    "message_id".to_string(),
                    Value::String(phase.message_id),
                );
                payload.insert(
                    "phase".to_string(),
                    Value::String(phase.phase.to_string()),
                );
                payload.insert(
                    "outcome".to_string(),
                    phase
                        .outcome
                        .map(|value| Value::String(value.to_string()))
                        .unwrap_or(Value::Null),
                );
                if let Some(reason_code) = phase.reason_code {
                    payload.insert(
                        "reason_code".to_string(),
                        Value::String(reason_code),
                    );
                }
                if let Some(reason) = phase.reason {
                    payload
                        .insert("reason".to_string(), Value::String(reason));
                }
                let event = RelayStreamEvent {
                    event_type: "delivery_outcome".to_string(),
                    target_session: canonical_session_id(
                        target_session.as_str(),
                        namespace.as_str(),
                    ),
                    created_at: outcomes::now_rfc3339(),
                    payload: Value::Object(payload),
                };
                stream_send_to_broadcast_status(send_event_to_registered_ui(
                    &delivery,
                    namespace.as_str(),
                    target_session.as_str(),
                    &event,
                ))
            })
        },
    }
}

/// Builds the [`DeliveryEnvelope`] for a UI-routed task from the same structured
/// [`DeliveryMessage`] coder transports receive; the UI transport reads its
/// attribution fields to build the `incoming_message` stream event instead of
/// rendering pane text. No timing knob is threaded through the envelope, and the
/// UI transport no longer keeps one of its own: a delivery resolves from the one
/// broadcast it attempts.
///
/// `created_at` is supplied rather than read here. Both delivery directions stamp
/// one entry once, at the point its payload is built and placed in the mailbox, so
/// a builder that read the clock itself would restamp whatever it was asked to
/// render — and the mailbox would then hold an envelope carrying a different
/// `Date` from the one that reached the target.
pub(super) fn build_ui_envelope(
    task: &AsyncDeliveryTask,
    created_at: &str,
) -> DeliveryEnvelope {
    let target_member = task
        .bundle
        .members
        .iter()
        .find(|member| member.id == task.target_session);
    let message = build_delivery_message(task, target_member, created_at);
    DeliveryEnvelope {
        message_id: task.message_id.clone(),
        message,
        append_enter: task.append_enter,
        choice_decider_sessions: task.choice_decider_sessions.clone(),
        is_receipt: task.is_receipt,
    }
}

/// Maps a relay stream-send result onto the transport-side [`UiBroadcastStatus`],
/// keeping the relay's `StreamEventSendOutcome` taxonomy out of `transports`.
fn stream_send_to_broadcast_status(
    result: Result<StreamEventSendOutcome, std::io::Error>,
) -> UiBroadcastStatus {
    match result {
        Ok(StreamEventSendOutcome::Delivered) => UiBroadcastStatus::Delivered,
        Ok(
            StreamEventSendOutcome::NoUiEndpoint
            | StreamEventSendOutcome::Disconnected,
        ) => UiBroadcastStatus::NoUi,
        Err(source) => UiBroadcastStatus::Failed(format!(
            "failed to emit relay stream event: {source}"
        )),
    }
}

/// Builds the registry mirror closure for one elected Pty attempt.
///
/// Factored so the owner binding is unit-testable without constructing a
/// transport: the closure captures the electing owner and the returned
/// closure refuses to write once the entry names anyone else.
#[cfg(feature = "pty")]
fn pty_mirror_closure(
    relay: &Arc<DeliveryContext>,
    owner: WorkerOwner,
    namespace: &str,
    runtime_directory: &std::path::Path,
    target_session: &str,
) -> crate::pty::PtyMirrorStateFn {
    let namespace = namespace.to_string();
    let runtime_directory = runtime_directory.to_path_buf();
    let target_session = target_session.to_string();
    let relay = Arc::clone(relay);
    Arc::new(move |state| {
        set_worker_readiness_if_owner(
            relay.async_registry(),
            owner,
            namespace.as_str(),
            runtime_directory.as_path(),
            target_session.as_str(),
            state,
        );
    })
}

#[cfg(all(test, feature = "pty"))]
mod mirror_owner_tests {
    use super::super::super::async_worker::{
        build_worker_key, get_worker_readiness, register_worker,
    };
    use super::*;
    use crate::transports::WorkerReadinessState;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::mpsc::unbounded_channel;

    /// A superseded mirror callback cannot change the successor's entry:
    /// the stale closure publishes nothing, while a closure built for
    /// the current owner publishes normally. The prime wait therefore
    /// never reads another attempt's state as its waited result.
    #[test]
    fn superseded_callback_leaves_successor_untouched() {
        let delivery = Arc::new(crate::relay::delivery::DeliveryContext::new(
            Default::default(),
        ));
        let registry = delivery.async_registry();
        let key = build_worker_key(
            "mirror-ns",
            std::path::Path::new("/mirror-rt"),
            "mirror-sess",
        );
        let install = |registry: &crate::relay::delivery::async_worker::AsyncDeliveryRegistry| {
            let (sender, _) =
                unbounded_channel::<crate::relay::AsyncDeliveryTask>();
            register_worker(
                registry,
                key.clone(),
                sender,
                Arc::new(AtomicUsize::new(0)),
                false,
            )
        };
        let first = install(registry);
        let stale = pty_mirror_closure(
            &delivery,
            first,
            "mirror-ns",
            std::path::Path::new("/mirror-rt"),
            "mirror-sess",
        );
        let second = install(registry);
        assert_ne!(second, first, "the test needs a successor");
        stale(WorkerReadinessState::Available);
        assert!(
            get_worker_readiness(
                registry,
                "mirror-ns",
                std::path::Path::new("/mirror-rt"),
                "mirror-sess",
            )
            .is_none(),
            "a superseded callback publishes nothing"
        );
        let current = pty_mirror_closure(
            &delivery,
            second,
            "mirror-ns",
            std::path::Path::new("/mirror-rt"),
            "mirror-sess",
        );
        current(WorkerReadinessState::Busy);
        assert_eq!(
            get_worker_readiness(
                registry,
                "mirror-ns",
                std::path::Path::new("/mirror-rt"),
                "mirror-sess",
            ),
            Some(WorkerReadinessState::Busy),
            "the current owner's callback publishes"
        );
    }
}
