//! Wire-backed transport: delivery through a supervised adapter
//! instance over the agent-adapter pipe.
//!
//! Implements the ordinary transport contract over an injected
//! [`AdapterChannel`] (implemented relay-side over the bound
//! generation): the shared delivery-executor loop drives submit
//! (declare-before-effect unchanged), the `OutputView` look handle
//! polls the adapter, choices raised by the adapter reach the
//! relay `Chooser` registered at startup, and the fence steps
//! delegate to the bound generation. Terminal rendering reuses
//! the in-process pane renderer (`render_paste_text`) so a wire
//! pane shows exactly what an in-process pane would; ACP-kind
//! members carry canonical envelope bytes for the adapter to
//! render agent-side when its lane lands.
//!
//! One entry per submit unit: no coalescing/batching relay-side.
//! Receipt separation and per-entry evidence are preserved
//! trivially; token budgeting was a pane-paste concern, not a
//! wire concern. Prompt-readiness predicates are adapter-internal
//! concerns from the re-freeze onward and are not re-implemented
//! here — readiness is channel reachability.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Instant;

use base64::{Engine as _, engine::general_purpose::STANDARD as Base64};
use serde_json::Value;

use crate::configuration::SessionType;
use crate::protocol::mailbox::{MailboxEntry, MailboxPayload};
use crate::protocol::{
    LookFreshness, LookSnapshotPayload, LookSnapshotSource, StructuredEntry,
    SubmissionEvidence, ToolCallStatus,
};

use super::{
    AdapterChannel, ChannelChoiceOutcome, ChannelChoiceRequest,
    ChannelLookFreshness, ChannelLookSnapshot, ChannelLookSource,
    ChannelSubmitMember, ChannelSubmitOutcome, ChoiceMade, ChoiceToMake,
    DeliveryExecutorContext, DeliveryWriter, GenerationFence, LookMode,
    OutputView, PeekDimensions, PlannedWrite, StartupContext, ThingToChoose,
    Transport, TransportError, TransportHealth, TransportReadiness,
    TransportStatus, UnreachableSince, run_delivery_executor,
};

/// Delivery transport over one supervised adapter instance.
///
/// Held by `TransportImpl::Wire`. Its executor submits peeked
/// entries through the channel one unit at a time; fence steps
/// delegate to the bound generation through the same channel.
pub struct WireTransport {
    channel: Arc<dyn AdapterChannel>,
    /// Member target kind (Tmux/Pty/Acp): selects rendering and
    /// the session-type surface. Fixed at construction.
    kind: SessionType,
    /// What the relay injected so the executor can reach the
    /// target's mailbox. Consumed at `startup`.
    delivery: Option<DeliveryExecutorContext>,
    /// Stop flag shared with the delivery executor.
    stop: Arc<AtomicBool>,
    /// Reachability latch shared with the executor writer.
    health: Arc<UnreachableSince>,
    /// The look handle published for the relay look path.
    look_view: Arc<WireOutputView>,
    /// Local choice-request mint for `ChoiceToMake::request_id`.
    choice_ids: Arc<AtomicU64>,
    /// The generation's one delivery executor, retained so its
    /// cessation stays observable to the fence.
    executor: Option<thread::JoinHandle<()>>,
}

impl std::fmt::Debug for WireTransport {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter
            .debug_struct("WireTransport")
            .field("kind", &self.kind)
            .field("executor_started", &self.executor.is_some())
            .finish_non_exhaustive()
    }
}

impl WireTransport {
    #[must_use]
    pub fn new(
        kind: SessionType,
        channel: Arc<dyn AdapterChannel>,
        delivery: DeliveryExecutorContext,
    ) -> Self {
        Self {
            channel: Arc::clone(&channel),
            kind,
            delivery: Some(delivery),
            stop: Arc::new(AtomicBool::new(false)),
            health: Arc::new(UnreachableSince::default()),
            look_view: Arc::new(WireOutputView {
                channel: Arc::clone(&channel),
                correlations: Arc::new(AtomicU64::new(1)),
            }),
            choice_ids: Arc::new(AtomicU64::new(1)),
            executor: None,
        }
    }

    /// The member target kind this wire transport serves.
    #[must_use]
    pub fn kind(&self) -> SessionType {
        self.kind
    }

    /// Whether adapters of this kind can raise operator choices
    /// (ACP-kind only today; the handler is registered regardless
    /// so a terminal adapter raising one still resolves typed
    /// instead of hanging).
    #[must_use]
    pub fn can_give_choices(&self) -> bool {
        self.kind == SessionType::Acp
    }

    fn content_type(&self) -> Option<String> {
        pick_content_type(&self.channel.content_types())
    }
}

/// Declared content-type selection: the adapter-declared
/// `default` when present, else the sole declared type, else
/// none (the writer then never reports ready and health folds
/// unreachable — entries resolve through the dwell, never
/// through a guessed type).
fn pick_content_type(declared: &[String]) -> Option<String> {
    if declared.iter().any(|kind| kind == "default") {
        Some("default".to_string())
    } else if declared.len() == 1 {
        declared.first().cloned()
    } else {
        None
    }
}

impl GenerationFence for WireTransport {
    fn fence_generation(&mut self) {
        // Bound-side mark first (payload capture precedes any
        // signal there), then ask the executor to stop so its
        // cessation is observable without termination.
        self.channel.fence_generation();
        self.stop.store(true, Ordering::Release);
    }

    fn terminate_generation(&mut self) {
        self.channel.terminate_generation();
    }

    fn generation_ceased(&self) -> bool {
        // Transport-fence cessation: executor finished and the
        // child exited (pipe at EOF). The full group-empty /
        // sweep proof is the owner retire's to make before any
        // replacement admits — this answer only ever gates
        // reaching that retire, never admission itself.
        let executor_done = self
            .executor
            .as_ref()
            .is_none_or(thread::JoinHandle::is_finished);
        executor_done && self.channel.generation_exited()
    }
}

impl Transport for WireTransport {
    fn startup(
        &mut self,
        context: StartupContext,
    ) -> Result<TransportStatus, TransportError> {
        if self.executor.is_some() {
            return Ok(TransportStatus {
                readiness: TransportReadiness::Ready,
            });
        }
        // Choice handler: wire correlation → relay Chooser →
        // channel outcome. The Chooser blocks this dispatch
        // thread (never the pipe reader) until the operator
        // decides or the relay invalidates it.
        {
            let choose = Arc::clone(&context.choose);
            let choice_ids = Arc::clone(&self.choice_ids);
            self.channel.set_choice_handler(Arc::new(
                move |request: ChannelChoiceRequest| {
                    let request_id =
                        choice_ids.fetch_add(1, Ordering::Relaxed);
                    let made = choose(ChoiceToMake {
                        request_id,
                        message_id: request.message_id.clone(),
                        target_session: request.target_session.clone(),
                        decider_sessions: request.decider_sessions.clone(),
                        title: request.title.clone(),
                        species: request.species.clone(),
                        details: request.details.clone(),
                        options: request
                            .options
                            .iter()
                            .map(|option| ThingToChoose {
                                option_id: option.option_id.clone(),
                                name: option.name.clone(),
                                species: option.species.clone(),
                            })
                            .collect(),
                    });
                    match made {
                        ChoiceMade::Chosen {
                            option_id,
                            decided_by,
                        } => ChannelChoiceOutcome::Chosen {
                            option_id,
                            decided_by,
                        },
                        ChoiceMade::Cancelled {
                            decided_by,
                            reason_code,
                            reason,
                        } => ChannelChoiceOutcome::Cancelled {
                            decided_by: Some(decided_by),
                            reason_code,
                            reason,
                        },
                    }
                },
            ));
        }
        let Some(delivery) = self.delivery.take() else {
            return Ok(TransportStatus {
                readiness: TransportReadiness::Ready,
            });
        };
        let writer = WireWriter {
            channel: Arc::clone(&self.channel),
            kind: self.kind,
            content_type: self.content_type(),
            stop: Arc::clone(&self.stop),
            health: Arc::clone(&self.health),
            correlations: Arc::new(AtomicU64::new(1)),
        };
        self.executor = Some(thread::spawn(move || {
            run_delivery_executor(writer, delivery);
        }));
        Ok(TransportStatus {
            readiness: TransportReadiness::Ready,
        })
    }

    fn health(&self) -> TransportHealth {
        self.health
            .fold(self.channel.reachable() && self.content_type().is_some())
    }

    fn shutdown(&mut self) {
        // Keep the executor handle (see the UI transport's
        // reasoning): a dropped handle reads as ceased while the
        // executor may still be between its stop check and exit.
        self.stop.store(true, Ordering::Release);
    }

    fn give_output(&self) -> Option<Arc<dyn OutputView>> {
        Some(self.look_view.clone())
    }
}

/// The delivery-loop writer: renders one peeked entry per unit
/// and submits it through the channel.
struct WireWriter {
    channel: Arc<dyn AdapterChannel>,
    kind: SessionType,
    content_type: Option<String>,
    stop: Arc<AtomicBool>,
    health: Arc<UnreachableSince>,
    correlations: Arc<AtomicU64>,
}

impl WireWriter {
    fn render(
        &self,
        entry: &MailboxEntry,
        content_type: &str,
    ) -> ChannelSubmitMember {
        let payload: Vec<u8> = match &entry.payload {
            MailboxPayload::Raw {
                content,
                append_enter,
            } => {
                let mut bytes = content.clone().into_bytes();
                if *append_enter {
                    bytes.push(b'\n');
                }
                bytes
            },
            MailboxPayload::Mail(envelope) => match self.kind {
                // Provisional until the ACP lane lands its
                // authoritative rendering: the pane-envelope text
                // the in-process ACP transport prompts with.
                SessionType::Acp => envelope
                    .message
                    .render_pane_envelope(&envelope.message_id)
                    .into_bytes(),
                _ => {
                    let mut text = crate::tmux::render_paste_text(envelope);
                    text.push('\n');
                    text.into_bytes()
                },
            },
        };
        ChannelSubmitMember {
            message_id: entry.message_id.clone(),
            content_type: content_type.to_string(),
            payload,
        }
    }
}

impl DeliveryWriter for WireWriter {
    type Plan = Vec<ChannelSubmitMember>;

    fn peek_dimensions(&self) -> PeekDimensions {
        PeekDimensions::for_session_type(self.kind)
            .expect("wire kinds declare peek dimensions")
    }

    fn health(&self) -> TransportHealth {
        self.health
            .fold(self.channel.reachable() && self.content_type.is_some())
    }

    fn is_ready(&mut self) -> bool {
        self.content_type.is_some()
            && self.channel.reachable()
            && !self.channel.fenced()
    }

    fn plan(
        &mut self,
        entries: &[MailboxEntry],
    ) -> Option<PlannedWrite<Self::Plan>> {
        let content_type = self.content_type.as_deref()?;
        let head = entries.first()?;
        Some(PlannedWrite {
            entry_count: 1,
            rendered: vec![self.render(head, content_type)],
        })
    }

    fn write(
        &mut self,
        planned: PlannedWrite<Self::Plan>,
    ) -> Vec<SubmissionEvidence> {
        let members = planned.entry_count;
        let evidence = |value| vec![value; members];
        let correlation = format!(
            "wire-{}",
            self.correlations.fetch_add(1, Ordering::Relaxed)
        );
        match self.channel.submit(&planned.rendered, &correlation, None) {
            Ok(ChannelSubmitOutcome::Submitted) => {
                evidence(SubmissionEvidence::Submitted)
            },
            Ok(
                ChannelSubmitOutcome::RefusedBusy
                | ChannelSubmitOutcome::TransportUnavailable,
            ) => evidence(SubmissionEvidence::NotSubmitted),
            Ok(ChannelSubmitOutcome::SubmissionUnknown { .. }) => {
                evidence(SubmissionEvidence::SubmissionUnknown)
            },
            Err(_) => evidence(SubmissionEvidence::SubmissionUnknown),
        }
    }

    fn stop_requested(&mut self) -> bool {
        self.stop.load(Ordering::Acquire) || self.channel.fenced()
    }
}

/// Concurrent look handle over the same channel.
struct WireOutputView {
    channel: Arc<dyn AdapterChannel>,
    correlations: Arc<AtomicU64>,
}

impl OutputView for WireOutputView {
    fn look(
        &self,
        mode: LookMode,
    ) -> Result<LookSnapshotPayload, TransportError> {
        let correlation = format!(
            "wire-look-{}",
            self.correlations.fetch_add(1, Ordering::Relaxed)
        );
        let prime_ms =
            u64::try_from(mode.prime_timeout.as_millis()).unwrap_or(u64::MAX);
        let deadline =
            Instant::now() + mode.prime_timeout + self.channel.look_window();
        let snapshot = self.channel.look(
            &correlation,
            mode.lines
                .map(|lines| u32::try_from(lines).unwrap_or(u32::MAX)),
            mode.offset,
            prime_ms,
            deadline,
        )?;
        Ok(map_look_snapshot(snapshot))
    }
}

fn decode_entry_text(entry: &super::ChannelLookEntry) -> String {
    let bytes = Base64
        .decode(entry.text_base64.as_str())
        .unwrap_or_default();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Maps one wire look snapshot onto the relay look payload.
/// Text-only snapshots ride `Lines` (the terminal shape relay
/// consumers already understand); anything structured rides
/// `StructuredEntries` with `entry_meta` fields lifted where the
/// relay vocabulary has slots for them.
fn map_look_snapshot(snapshot: ChannelLookSnapshot) -> LookSnapshotPayload {
    let freshness = match snapshot.freshness {
        ChannelLookFreshness::Fresh
            if snapshot.source != ChannelLookSource::Synthetic =>
        {
            LookFreshness::Fresh
        },
        // Initializing is never fresh; synthetic is never fresh.
        _ => LookFreshness::Stale,
    };
    let source = match snapshot.source {
        ChannelLookSource::Live | ChannelLookSource::Cache => {
            LookSnapshotSource::LiveBuffer
        },
        ChannelLookSource::Synthetic | ChannelLookSource::None => {
            LookSnapshotSource::None
        },
    };
    let all_text = snapshot.entries.iter().all(|entry| entry.kind == "text");
    if all_text {
        return LookSnapshotPayload::Lines {
            snapshot_lines: snapshot
                .entries
                .iter()
                .map(decode_entry_text)
                .collect(),
        };
    }
    let entries = snapshot
        .entries
        .iter()
        .map(|entry| {
            let lines = vec![decode_entry_text(entry)];
            let meta = entry.entry_meta.as_ref();
            let meta_str = |key: &str| {
                meta.and_then(|meta| meta.get(key))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            match entry.kind.as_str() {
                "user" => StructuredEntry::User { lines },
                "agent" => StructuredEntry::Agent { lines },
                "cognition" => StructuredEntry::Cognition { lines },
                "invocation" => StructuredEntry::Invocation {
                    call_id: meta_str("call_id"),
                    status: match meta_str("status").as_str() {
                        "Completed" => ToolCallStatus::Completed,
                        _ => ToolCallStatus::Pending,
                    },
                    invocation: meta
                        .and_then(|meta| meta.get("invocation"))
                        .cloned()
                        .unwrap_or(Value::Null),
                    result: meta.and_then(|meta| meta.get("result")).cloned(),
                },
                "update" => StructuredEntry::Update {
                    update_kind: meta_str("update_kind"),
                    lines,
                },
                // `text` inside a structured snapshot: an update
                // named for its kind, never silently dropped.
                _ => StructuredEntry::Update {
                    update_kind: "text".to_string(),
                    lines,
                },
            }
        })
        .collect();
    LookSnapshotPayload::StructuredEntries {
        snapshot_entries: entries,
        entries_total: snapshot.entries_total as usize,
        returned_entries_count: snapshot.returned_entries_count as usize,
        freshness,
        snapshot_source: source,
        stale_reason_code: snapshot.stale_reason_code,
        snapshot_age_ms: snapshot.snapshot_age_ms,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use super::super::{
        ChannelChoiceHandler, ChannelLookEntry, ChannelLookFreshness,
        ChannelLookSnapshot, ChannelLookSource, ChannelSubmitOutcome,
    };
    use super::*;

    type SubmittedLog = Arc<Mutex<Vec<(String, Vec<ChannelSubmitMember>)>>>;

    struct FakeChannel {
        submitted: SubmittedLog,
        outcome: Arc<Mutex<ChannelSubmitOutcome>>,
        look_snapshot: Arc<Mutex<Option<ChannelLookSnapshot>>>,
        reachable: Arc<AtomicBool>,
        fenced: Arc<AtomicBool>,
        ceased: Arc<AtomicBool>,
        types: Vec<String>,
        handler: Arc<Mutex<Option<ChannelChoiceHandler>>>,
    }

    impl FakeChannel {
        fn new(types: Vec<String>) -> Self {
            Self {
                submitted: Arc::new(Mutex::new(Vec::new())),
                outcome: Arc::new(Mutex::new(ChannelSubmitOutcome::Submitted)),
                look_snapshot: Arc::new(Mutex::new(None)),
                reachable: Arc::new(AtomicBool::new(true)),
                fenced: Arc::new(AtomicBool::new(false)),
                ceased: Arc::new(AtomicBool::new(false)),
                types,
                handler: Arc::new(Mutex::new(None)),
            }
        }
    }

    impl AdapterChannel for FakeChannel {
        fn submit(
            &self,
            members: &[ChannelSubmitMember],
            correlation_id: &str,
            _deadline: Option<Instant>,
        ) -> Result<ChannelSubmitOutcome, TransportError> {
            self.submitted
                .lock()
                .expect("submitted poisoned")
                .push((correlation_id.to_string(), members.to_vec()));
            Ok(self.outcome.lock().expect("outcome poisoned").clone())
        }

        fn look(
            &self,
            _correlation_id: &str,
            _lines: Option<u32>,
            _offset: Option<u64>,
            _prime_timeout_ms: u64,
            _deadline: Instant,
        ) -> Result<ChannelLookSnapshot, TransportError> {
            self.look_snapshot
                .lock()
                .expect("look poisoned")
                .clone()
                .ok_or_else(|| TransportError {
                    code: "fake.no_look".to_string(),
                    reason: "no snapshot scripted".to_string(),
                    details: None,
                })
        }

        fn fence_generation(&self) {
            self.fenced.store(true, Ordering::SeqCst);
        }

        fn terminate_generation(&self) {}

        fn generation_ceased(&self) -> bool {
            self.ceased.load(Ordering::SeqCst)
        }

        fn generation_exited(&self) -> bool {
            self.ceased.load(Ordering::SeqCst)
        }

        fn fenced(&self) -> bool {
            self.fenced.load(Ordering::SeqCst)
        }

        fn reachable(&self) -> bool {
            self.reachable.load(Ordering::SeqCst)
        }

        fn content_types(&self) -> Vec<String> {
            self.types.clone()
        }

        fn look_window(&self) -> Duration {
            Duration::from_secs(5)
        }

        fn set_choice_handler(&self, handler: ChannelChoiceHandler) {
            *self.handler.lock().expect("handler poisoned") = Some(handler);
        }
    }

    fn writer(kind: SessionType, channel: Arc<FakeChannel>) -> WireWriter {
        WireWriter {
            content_type: pick_content_type(&channel.content_types()),
            channel,
            kind,
            stop: Arc::new(AtomicBool::new(false)),
            health: Arc::new(UnreachableSince::default()),
            correlations: Arc::new(AtomicU64::new(1)),
        }
    }

    fn raw_entry(content: &str, append_enter: bool) -> MailboxEntry {
        MailboxEntry {
            sequence: crate::protocol::mailbox::EntrySequence::first(),
            message_id: "m-1".to_string(),
            canonical_bytes: content.len() as u64,
            payload: MailboxPayload::Raw {
                content: content.to_string(),
                append_enter,
            },
        }
    }

    #[test]
    fn plan_renders_raw_with_enter_rule() {
        let channel = Arc::new(FakeChannel::new(vec!["default".to_string()]));
        let mut writer = writer(SessionType::Tmux, channel);
        let planned =
            writer.plan(&[raw_entry("hello", true)]).expect("raw plans");
        assert_eq!(planned.entry_count, 1);
        assert_eq!(planned.rendered[0].payload, b"hello\n");
        assert_eq!(planned.rendered[0].content_type, "default");
        let planned = writer
            .plan(&[raw_entry("hello", false)])
            .expect("raw plans");
        assert_eq!(planned.rendered[0].payload, b"hello");
    }

    #[test]
    fn write_maps_outcomes_to_evidence() {
        let channel = Arc::new(FakeChannel::new(vec!["default".to_string()]));
        let mut writer = writer(SessionType::Tmux, Arc::clone(&channel));
        let planned = writer.plan(&[raw_entry("x", false)]).expect("plans");
        let cases = [
            (
                ChannelSubmitOutcome::Submitted,
                SubmissionEvidence::Submitted,
            ),
            (
                ChannelSubmitOutcome::RefusedBusy,
                SubmissionEvidence::NotSubmitted,
            ),
            (
                ChannelSubmitOutcome::TransportUnavailable,
                SubmissionEvidence::NotSubmitted,
            ),
            (
                ChannelSubmitOutcome::SubmissionUnknown {
                    evidence_basis: Some("disconnect".to_string()),
                },
                SubmissionEvidence::SubmissionUnknown,
            ),
        ];
        for (outcome, expected) in cases {
            *channel.outcome.lock().expect("outcome poisoned") = outcome;
            let planned = PlannedWrite {
                entry_count: planned.entry_count,
                rendered: planned.rendered.clone(),
            };
            assert_eq!(writer.write(planned), vec![expected]);
        }
    }

    #[test]
    fn content_type_selection_rules() {
        assert_eq!(
            pick_content_type(&["default".to_string(), "other".to_string()]),
            Some("default".to_string())
        );
        assert_eq!(
            pick_content_type(&["only".to_string()]),
            Some("only".to_string())
        );
        assert_eq!(pick_content_type(&[]), None);
        assert_eq!(
            pick_content_type(&["a".to_string(), "b".to_string()]),
            None,
            "ambiguous declarations never guess"
        );
    }

    #[test]
    fn look_mapping_text_and_structured() {
        let text_snapshot = ChannelLookSnapshot {
            entries: vec![ChannelLookEntry {
                kind: "text".to_string(),
                seq: 1,
                text_base64: Base64.encode("pane line"),
                truncated: false,
                entry_meta: None,
            }],
            entries_total: 1,
            returned_entries_count: 1,
            freshness: ChannelLookFreshness::Fresh,
            source: ChannelLookSource::Live,
            stale: false,
            discontinuity: false,
            stale_reason_code: None,
            snapshot_age_ms: None,
        };
        match map_look_snapshot(text_snapshot) {
            LookSnapshotPayload::Lines { snapshot_lines } => {
                assert_eq!(snapshot_lines, ["pane line"]);
            },
            other => panic!("text snapshot rides Lines, got {other:?}"),
        }

        let structured = ChannelLookSnapshot {
            entries: vec![ChannelLookEntry {
                kind: "invocation".to_string(),
                seq: 2,
                text_base64: Base64.encode("tool call"),
                truncated: false,
                entry_meta: Some(serde_json::json!({
                    "call_id": "call-7",
                    "status": "Completed",
                    "invocation": {"tool": "read"},
                    "result": {"ok": true},
                })),
            }],
            entries_total: 1,
            returned_entries_count: 1,
            freshness: ChannelLookFreshness::Fresh,
            source: ChannelLookSource::Synthetic,
            stale: false,
            discontinuity: false,
            stale_reason_code: None,
            snapshot_age_ms: None,
        };
        match map_look_snapshot(structured) {
            LookSnapshotPayload::StructuredEntries {
                snapshot_entries,
                freshness,
                ..
            } => {
                assert_eq!(
                    freshness,
                    LookFreshness::Stale,
                    "synthetic is never presented fresh"
                );
                match &snapshot_entries[0] {
                    StructuredEntry::Invocation {
                        call_id,
                        status,
                        invocation,
                        result,
                    } => {
                        assert_eq!(call_id, "call-7");
                        assert_eq!(*status, ToolCallStatus::Completed);
                        assert_eq!(invocation["tool"], "read");
                        assert_eq!(
                            result.as_ref().expect("result")["ok"],
                            true
                        );
                    },
                    other => panic!("invocation kind maps, got {other:?}"),
                }
            },
            other => panic!(
                "structured snapshot rides StructuredEntries, got {other:?}"
            ),
        }
    }

    #[test]
    fn startup_registers_choice_handler_bridge() {
        use crate::transports::Chooser;

        let channel = Arc::new(FakeChannel::new(vec!["default".to_string()]));
        let mut transport = WireTransport::new(
            SessionType::Acp,
            channel.clone(),
            crate::transports::DeliveryExecutorContext {
                consumer: Arc::new(NeverConsumer),
                doorbell: crate::protocol::DeliveryDoorbell::new(),
                poll_interval: Duration::from_millis(10),
                unreachable_dwell: Duration::from_secs(60),
            },
        );
        let chooser: Chooser = Arc::new(|request: ChoiceToMake| {
            assert_eq!(request.title, "Deploy?");
            ChoiceMade::Chosen {
                option_id: request.options[0].option_id.clone(),
                decided_by: "operator".to_string(),
            }
        });
        let member = crate::configuration::BundleMember {
            id: "alpha".to_string(),
            name: None,
            working_directory: None,
            target: crate::configuration::TargetConfiguration::Ui,
            coder_session_id: None,
            policy_id: None,
            environment: Vec::new(),
            adapter: None,
        };
        transport
            .startup(StartupContext {
                namespace: "ns".to_string(),
                runtime_directory: PathBuf::from("/tmp"),
                target_member: member,
                choose: chooser,
            })
            .expect("startup registers handler and spawns executor");
        let handler = channel
            .handler
            .lock()
            .expect("handler poisoned")
            .clone()
            .expect("handler registered at startup");
        let outcome = handler(ChannelChoiceRequest {
            correlation_id: "corr-1".to_string(),
            message_id: "m-1".to_string(),
            target_session: "alpha".to_string(),
            decider_sessions: vec!["alpha".to_string()],
            title: "Deploy?".to_string(),
            species: "approval".to_string(),
            details: serde_json::json!("ship it"),
            options: vec![super::super::ChannelChoiceOption {
                option_id: "yes".to_string(),
                name: "Yes".to_string(),
                species: "confirm".to_string(),
            }],
        });
        assert_eq!(
            outcome,
            ChannelChoiceOutcome::Chosen {
                option_id: "yes".to_string(),
                decided_by: "operator".to_string(),
            }
        );
        transport.shutdown();
    }

    #[test]
    fn fence_lifecycle_reaches_ceased_after_exit() {
        use crate::transports::Chooser;

        let channel = Arc::new(FakeChannel::new(vec!["default".to_string()]));
        let mut transport = WireTransport::new(
            SessionType::Tmux,
            channel.clone(),
            crate::transports::DeliveryExecutorContext {
                consumer: Arc::new(NeverConsumer),
                doorbell: crate::protocol::DeliveryDoorbell::new(),
                poll_interval: Duration::from_millis(10),
                unreachable_dwell: Duration::from_secs(60),
            },
        );
        let chooser: Chooser = Arc::new(|_| ChoiceMade::Cancelled {
            decided_by: "relay".to_string(),
            reason_code: "shutdown".to_string(),
            reason: None,
        });
        let member = crate::configuration::BundleMember {
            id: "alpha".to_string(),
            name: None,
            working_directory: None,
            target: crate::configuration::TargetConfiguration::Ui,
            coder_session_id: None,
            policy_id: None,
            environment: Vec::new(),
            adapter: None,
        };
        transport
            .startup(StartupContext {
                namespace: "ns".to_string(),
                runtime_directory: PathBuf::from("/tmp"),
                target_member: member,
                choose: chooser,
            })
            .expect("startup");
        assert!(
            !transport.generation_ceased(),
            "live executor has not ceased"
        );
        transport.fence_generation();
        assert!(channel.fenced(), "fence marked through the channel");
        transport.terminate_generation();
        // Executor observes the stop flag and exits; the fake
        // child exit latches only when the test sets it.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !transport
            .executor
            .as_ref()
            .is_none_or(thread::JoinHandle::is_finished)
        {
            assert!(
                Instant::now() < deadline,
                "executor never exited after fence"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !transport.generation_ceased(),
            "executor done but child not exited: not ceased"
        );
        channel.ceased.store(true, Ordering::SeqCst);
        assert!(
            transport.generation_ceased(),
            "executor done + child exited: ceased"
        );
    }

    struct NeverConsumer;

    impl crate::transports::MailboxConsumer for NeverConsumer {
        fn peek(
            &self,
            _entry_max: usize,
            _canonical_bytes_max: u64,
        ) -> crate::protocol::PeekResult {
            Ok(crate::protocol::PeekResponse {
                entries: Vec::new(),
                cursor: crate::protocol::mailbox::CursorPosition::start(),
            })
        }

        fn declare(
            &self,
            _range: crate::protocol::mailbox::EntryRange,
        ) -> crate::protocol::DeclareResult {
            Err(crate::protocol::DeclareRejection::UnknownTarget)
        }

        fn ack(
            &self,
            _unit: crate::protocol::PackingUnitId,
            _members: &[crate::protocol::MemberAcknowledgment],
        ) -> crate::protocol::AckResult {
            Err(crate::protocol::AckRejection::UnknownTarget)
        }

        fn resolve_unreachable(&self) {}
    }

    use std::path::PathBuf;
}
