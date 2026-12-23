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

fn writer(format: PayloadFormat, channel: Arc<FakeChannel>) -> WireWriter {
    WireWriter {
        content_type: pick_content_type(&channel.content_types()),
        channel,
        format,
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
    let mut writer = writer(PayloadFormat::PasteText, channel);
    let planned = writer.plan(&[raw_entry("hello", true)]).expect("raw plans");
    assert_eq!(planned.entry_count, 1);
    assert_eq!(planned.rendered[0].payload, b"hello\n");
    assert_eq!(planned.rendered[0].content_type, "default");
    let planned = writer
        .plan(&[raw_entry("hello", false)])
        .expect("raw plans");
    assert_eq!(planned.rendered[0].payload, b"hello");
}

/// Payload-format branch pin: the same mail envelope renders
/// to exact, different bytes per format — pane-envelope bytes
/// for Mail, paste text plus LF for PasteText. Raw entries
/// (covered above) bypass both branches; this pin does not.
#[test]
fn plan_renders_mail_by_payload_format() {
    use crate::envelope::AddressIdentity;
    use crate::protocol::{DeliveryEnvelope, DeliveryMessage};
    let identity = |name: &str| AddressIdentity {
        session_name: name.to_string(),
        display_name: None,
    };
    let envelope = Arc::new(DeliveryEnvelope {
        message_id: "m-1".to_string(),
        message: DeliveryMessage {
            body: "hello body".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            namespace: "fixture".to_string(),
            sender: identity("sender@fixture"),
            target: identity("target@fixture"),
            cc: Vec::new(),
            authenticated_identity: None,
            on_behalf_of: None,
        },
        append_enter: true,
        choice_decider_sessions: Vec::new(),
        is_receipt: false,
    });
    let entry = MailboxEntry {
        sequence: crate::protocol::mailbox::EntrySequence::first(),
        message_id: "m-1".to_string(),
        canonical_bytes: 10,
        payload: MailboxPayload::Mail(Arc::clone(&envelope)),
    };

    let channel = Arc::new(FakeChannel::new(vec!["default".to_string()]));
    let mut mail_writer = writer(PayloadFormat::Mail, Arc::clone(&channel));
    let planned = mail_writer
        .plan(std::slice::from_ref(&entry))
        .expect("mail plans");
    let expected_mail = envelope
        .message
        .render_pane_envelope(&envelope.message_id)
        .into_bytes();
    assert_eq!(
        planned.rendered[0].payload, expected_mail,
        "mail format carries canonical envelope bytes"
    );

    let mut paste_writer = writer(PayloadFormat::PasteText, channel);
    let planned = paste_writer.plan(&[entry]).expect("paste plans");
    let mut expected_paste =
        crate::tmux::render_paste_text(&envelope).into_bytes();
    expected_paste.push(b'\n');
    assert_eq!(
        planned.rendered[0].payload, expected_paste,
        "paste format carries paste text plus LF"
    );
    assert_ne!(
        expected_mail, expected_paste,
        "the two formats genuinely differ on this envelope"
    );
}

#[test]
fn write_maps_outcomes_to_evidence() {
    let channel = Arc::new(FakeChannel::new(vec!["default".to_string()]));
    let mut writer = writer(PayloadFormat::PasteText, Arc::clone(&channel));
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
                    assert_eq!(result.as_ref().expect("result")["ok"], true);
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
        PayloadFormat::Mail,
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
        PayloadFormat::PasteText,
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
