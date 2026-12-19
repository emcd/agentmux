//! Pipe-traffic operations for a bound generation: submit, look,
//! and inbound choice/persist dispatch over the adapter wire.
//!
//! The reader thread (started once, after the bind ping proves
//! the peer) owns the stdout pipe and routes every inbound frame:
//! results/errors deposit into the pending map by wire id for the
//! op that minted it, lifecycle notifications latch, and
//! adapter-originated `requestChoice`/`persistState` dispatch off
//! the read path so a blocking operator choice never stalls
//! submit/look traffic. Writers share one lock behind the split
//! writer, so replies and ops interleave frame-atomically.
//!
//! Admission follows the frozen wire rules: responses admitted
//! only by pending match on (binding, wire id) after shape
//! validity; correlations echo-checked; submits resolve
//! `SubmissionUnknown` only on bounded triggers (disconnect,
//! fence-visible EOF, ack-deadline expiry) — never on silence.

use std::collections::{HashMap, VecDeque};
use std::process::ChildStdin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::super::bind::HandshakeSelection;
use super::super::pipe::{PipeReader, ReadError, write_frame_bounded};

/// The child's stdin behind the split writer lock. `None` once
/// teardown/drop has taken it (EOF signal to the child).
pub(crate) type FrameWriter = Arc<Mutex<Option<ChildStdin>>>;

/// Closed look entry-kind vocabulary (re-frozen v2).
const LOOK_KINDS: [&str; 6] =
    ["text", "user", "agent", "cognition", "invocation", "update"];

/// Lifecycle latch bound: authoritative transitions must never
/// drop under flood, so overflow sheds progress/heartbeat first
/// (the only coalescible kinds) and only then the oldest entry.
const LIFECYCLE_LATCH_MAX: usize = 1024;
const READER_POLL_SLICE: Duration = Duration::from_millis(100);

/// One adapter-originated choice request, validated off the wire.
#[derive(Clone, Debug, PartialEq)]
pub struct ChoiceRequest {
    pub correlation_id: String,
    pub message_id: String,
    pub target_session: String,
    pub decider_sessions: Vec<String>,
    pub title: String,
    pub species: String,
    pub details: Value,
    pub options: Vec<ChoiceOption>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceOption {
    pub option_id: String,
    pub name: String,
    pub species: String,
}

/// The relay's answer to one choice request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChoiceOutcome {
    Chosen {
        option_id: String,
        decided_by: String,
    },
    Cancelled {
        decided_by: Option<String>,
        reason_code: String,
        reason: Option<String>,
    },
}

/// Blocking operator-choice resolver injected by the transport at
/// startup. Runs on its own dispatch thread, never the reader.
pub type ChoiceHandler =
    Arc<dyn Fn(ChoiceRequest) -> ChoiceOutcome + Send + Sync>;

/// One inbound persist write, tag already validated by the core.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersistRequest {
    pub write_id: String,
    pub blob: Vec<u8>,
    pub tag_generation: u64,
}

/// The store's answer to one persist write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersistOutcome {
    Persisted,
    RefusedSuperseded,
    RefusedRetention,
    /// Validation failure (duplicate write id, binding) — answered
    /// as a wire error, never a persist refusal.
    Invalid(String),
}

/// Resume-store callback invoked off the reader thread.
pub type PersistHandler =
    Arc<dyn Fn(PersistRequest) -> PersistOutcome + Send + Sync>;

/// One submit member as the relay renders it for the wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmitMember {
    pub message_id: String,
    pub content_type: String,
    pub payload: Vec<u8>,
}

/// Terminal submit outcome literals from the frozen wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubmitOutcome {
    Submitted,
    RefusedBusy,
    TransportUnavailable,
    SubmissionUnknown { evidence_basis: Option<String> },
}

/// One structured look entry as validated off the wire.
#[derive(Clone, Debug, PartialEq)]
pub struct LookEntry {
    pub kind: String,
    pub seq: u64,
    pub text_base64: String,
    pub truncated: bool,
    pub entry_meta: Option<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LookFreshness {
    Fresh,
    Stale,
    Initializing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LookSource {
    Live,
    Cache,
    Synthetic,
    None,
}

/// A validated look result off the wire.
#[derive(Clone, Debug, PartialEq)]
pub struct LookSnapshot {
    pub entries: Vec<LookEntry>,
    pub entries_total: u64,
    pub returned_entries_count: u64,
    pub freshness: LookFreshness,
    pub source: LookSource,
    pub stale: bool,
    pub discontinuity: bool,
    pub stale_reason_code: Option<String>,
    pub snapshot_age_ms: Option<u64>,
}

/// Typed traffic failures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrafficFailure {
    /// Adapter-originated contract refusal (error frame data).
    Refused {
        code: String,
        reason: String,
    },
    Framing(String),
    /// Ack deadline elapsed with no bounded trigger beyond it
    /// (submits map this to `SubmissionUnknown` at the op layer;
    /// looks surface it directly).
    Timeout,
    Disconnected,
    NotStarted,
    WriteFailed(String),
}

impl TrafficFailure {
    pub fn to_transport_failure(
        &self,
        target: &str,
    ) -> super::super::failures::TransportFailure {
        let details = Some(json!({ "target_session": target }));
        match self {
            Self::Refused { code, reason } => {
                super::super::failures::TransportFailure::from_adapter_code(
                    code.clone(),
                    reason.clone(),
                    details,
                )
            },
            Self::Framing(reason) => {
                super::super::failures::TransportFailure::framing(
                    reason.clone(),
                    details,
                )
            },
            Self::Timeout => {
                super::super::failures::TransportFailure::framing(
                    "adapter ack deadline elapsed",
                    details,
                )
            },
            Self::Disconnected => {
                super::super::failures::TransportFailure::framing(
                    "adapter disconnected during traffic",
                    details,
                )
            },
            Self::NotStarted => {
                super::super::failures::TransportFailure::binding(
                    "adapter traffic not started for this generation",
                    details,
                )
            },
            Self::WriteFailed(reason) => {
                super::super::failures::TransportFailure::framing(
                    format!("adapter frame write failed: {reason}"),
                    details,
                )
            },
        }
    }
}

/// Binding identity the reader validates inbound tags against.
#[derive(Clone, Debug)]
pub(crate) struct ReaderBinding {
    pub instance: String,
    pub target: String,
    pub generation: u64,
}

/// Shared traffic state behind the reader thread and every op.
/// Enrollment and responses under ONE lock: register, deposit,
/// timeout, and retire are a single synchronized per-call
/// entry, so a deposit can never observe an id as open and
/// then land after its retirement (or replace a stored
/// first response with a duplicate).
struct PendingState {
    /// Wire ids with an open supervisor-originated call.
    /// Responses deposit only for registered ids (retired on
    /// every terminal path), so unknown/late ids can neither
    /// accumulate nor satisfy a later call.
    outstanding: std::collections::HashSet<String>,
    responses: HashMap<String, Value>,
}

pub(crate) struct PendingTraffic {
    pending: Mutex<PendingState>,
    changed: Condvar,
    disconnected: AtomicBool,
    stop: AtomicBool,
    started: AtomicBool,
    next_wire_id: AtomicU64,
    lifecycle: Mutex<VecDeque<Value>>,
    choice_queue: Mutex<VecDeque<Value>>,
    choice_handler: Mutex<Option<ChoiceHandler>>,
    frame_cap: Mutex<u64>,
    choice_cap: Mutex<usize>,
    selected_major: Mutex<u32>,
    selected_minor: Mutex<u16>,
    ack_deadlines: Mutex<HashMap<String, u64>>,
}

impl std::fmt::Debug for PendingTraffic {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter
            .debug_struct("PendingTraffic")
            .field("started", &self.started.load(Ordering::SeqCst))
            .field("disconnected", &self.disconnected.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

impl Default for PendingTraffic {
    fn default() -> Self {
        Self::new()
    }
}

impl PendingTraffic {
    pub(crate) fn new() -> Self {
        Self {
            pending: Mutex::new(PendingState {
                outstanding: std::collections::HashSet::new(),
                responses: HashMap::new(),
            }),
            changed: Condvar::new(),
            disconnected: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            started: AtomicBool::new(false),
            next_wire_id: AtomicU64::new(1),
            lifecycle: Mutex::new(VecDeque::new()),
            choice_queue: Mutex::new(VecDeque::new()),
            choice_handler: Mutex::new(None),
            frame_cap: Mutex::new(65_536),
            choice_cap: Mutex::new(16),
            selected_major: Mutex::new(2),
            selected_minor: Mutex::new(0),
            ack_deadlines: Mutex::new(HashMap::new()),
        }
    }

    /// Applies the negotiated selection at traffic start.
    pub(crate) fn configure(&self, selection: &HandshakeSelection) {
        *self.frame_cap.lock().expect("traffic poisoned") =
            selection.negotiated_limits.max_frame_bytes;
        *self.choice_cap.lock().expect("traffic poisoned") =
            selection.negotiated_limits.max_choices_in_flight as usize;
        *self.selected_major.lock().expect("traffic poisoned") =
            selection.selected_major;
        *self.selected_minor.lock().expect("traffic poisoned") =
            selection.selected_minor;
        *self.ack_deadlines.lock().expect("traffic poisoned") =
            selection.ack_deadlines_ms.clone();
        self.started.store(true, Ordering::SeqCst);
    }

    pub(crate) fn started(&self) -> bool {
        self.started.load(Ordering::SeqCst)
    }

    pub(crate) fn disconnected(&self) -> bool {
        self.disconnected.load(Ordering::SeqCst)
    }

    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn set_disconnected(&self) {
        self.disconnected.store(true, Ordering::SeqCst);
        let _pending = self.pending.lock().expect("traffic poisoned");
        self.changed.notify_all();
    }

    /// Originator-monotonic decimal wire ids (supervisor direction).
    pub(crate) fn mint_wire_id(&self) -> String {
        self.next_wire_id.fetch_add(1, Ordering::SeqCst).to_string()
    }

    pub(crate) fn frame_cap(&self) -> u64 {
        *self.frame_cap.lock().expect("traffic poisoned")
    }

    fn choice_cap(&self) -> usize {
        *self.choice_cap.lock().expect("traffic poisoned")
    }

    pub(crate) fn selected_versions(&self) -> (u32, u16) {
        (
            *self.selected_major.lock().expect("traffic poisoned"),
            *self.selected_minor.lock().expect("traffic poisoned"),
        )
    }

    /// Content types declared at bind, sorted for determinism.
    pub(crate) fn declared_content_types(&self) -> Vec<String> {
        let deadlines = self.ack_deadlines.lock().expect("traffic poisoned");
        let mut types: Vec<String> = deadlines.keys().cloned().collect();
        types.sort();
        types
    }

    /// Largest negotiated ack deadline (look outer grace).
    pub(crate) fn max_ack_window(&self) -> Duration {
        let deadlines = self.ack_deadlines.lock().expect("traffic poisoned");
        deadlines
            .values()
            .max()
            .map(|millis| Duration::from_millis(*millis))
            .unwrap_or(Duration::from_secs(30))
    }

    /// Ack deadline for one content type: declared + margin from
    /// the negotiated selection; unknown types fall back to the
    /// largest negotiated deadline (the adapter refusal path
    /// answers unknown types itself).
    pub(crate) fn ack_deadline_for(&self, content_type: &str) -> Duration {
        let deadlines = self.ack_deadlines.lock().expect("traffic poisoned");
        let millis = deadlines
            .get(content_type)
            .or_else(|| deadlines.values().max())
            .copied()
            .unwrap_or(30_000);
        Duration::from_millis(millis)
    }

    /// Registers one minted wire id before its frame is
    /// written. Deposits for unregistered ids drop silently.
    pub(crate) fn register_outstanding(&self, id: &str) {
        self.pending
            .lock()
            .expect("traffic poisoned")
            .outstanding
            .insert(id.to_string());
    }

    /// Retires one wire id on its terminal path (response
    /// consumed, timeout, disconnect, write failure).
    pub(crate) fn retire_outstanding(&self, id: &str) {
        let mut pending = self.pending.lock().expect("traffic poisoned");
        pending.outstanding.remove(id);
        pending.responses.remove(id);
    }

    fn deposit_response(&self, id: String, frame: Value) {
        let mut pending = self.pending.lock().expect("traffic poisoned");
        // First response wins: a duplicate deposit for an id
        // whose response is already stored is discarded, never
        // replacing what the waiter will consume. Unregistered
        // (unknown/late/retired) ids drop silently.
        if pending.outstanding.contains(&id)
            && !pending.responses.contains_key(&id)
        {
            pending.responses.insert(id, frame);
            self.changed.notify_all();
        }
    }

    /// Waits for one minted response until `deadline`, routing
    /// nothing itself (the reader thread deposits continuously).
    pub(crate) fn wait_response(
        &self,
        id: &str,
        deadline: Instant,
    ) -> Result<Value, TrafficFailure> {
        let mut pending = self.pending.lock().expect("traffic poisoned");
        loop {
            if let Some(frame) = pending.responses.remove(id) {
                pending.outstanding.remove(id);
                return Ok(frame);
            }
            if self.disconnected.load(Ordering::SeqCst) {
                pending.outstanding.remove(id);
                pending.responses.remove(id);
                return Err(TrafficFailure::Disconnected);
            }
            let now = Instant::now();
            if now >= deadline {
                pending.outstanding.remove(id);
                pending.responses.remove(id);
                return Err(TrafficFailure::Timeout);
            }
            let slice = deadline
                .saturating_duration_since(now)
                .min(READER_POLL_SLICE);
            let (guard, _timed_out) = self
                .changed
                .wait_timeout(pending, slice)
                .expect("traffic poisoned");
            pending = guard;
        }
    }

    fn push_lifecycle(&self, frame: Value) {
        let mut latch = self.lifecycle.lock().expect("traffic poisoned");
        if latch.len() >= LIFECYCLE_LATCH_MAX {
            // Shed coalescible kinds first; authoritative
            // transitions are never the first to go.
            if let Some(position) = latch.iter().position(|entry| {
                matches!(
                    entry
                        .get("params")
                        .and_then(|params| params.get("kind"))
                        .and_then(Value::as_str),
                    Some("progress" | "heartbeat")
                )
            }) {
                latch.remove(position);
            } else {
                latch.pop_front();
            }
        }
        latch.push_back(frame);
    }

    /// Drains latched lifecycle notifications in arrival order.
    pub fn drain_lifecycle(&self) -> Vec<Value> {
        self.lifecycle
            .lock()
            .expect("traffic poisoned")
            .drain(..)
            .collect()
    }

    /// Registers the choice handler and returns any queued
    /// inbound choice frames for dispatch by the caller.
    pub fn set_choice_handler(&self, handler: ChoiceHandler) -> Vec<Value> {
        let queued: Vec<Value> = {
            let mut handler_slot =
                self.choice_handler.lock().expect("traffic poisoned");
            *handler_slot = Some(handler);
            let mut queue =
                self.choice_queue.lock().expect("traffic poisoned");
            queue.drain(..).collect()
        };
        queued
    }

    fn take_choice_handler(&self) -> Option<ChoiceHandler> {
        self.choice_handler
            .lock()
            .expect("traffic poisoned")
            .clone()
    }

    /// Queues an inbound choice frame pre-handler; `Err` when the
    /// negotiated in-flight cap is already queued.
    fn enqueue_choice(&self, frame: Value) -> Result<(), ()> {
        let mut queue = self.choice_queue.lock().expect("traffic poisoned");
        if queue.len() >= self.choice_cap() {
            return Err(());
        }
        queue.push_back(frame);
        Ok(())
    }
}

/// Writes one frame through the split writer, best-effort for
/// reply paths (the op that owns the correlation observes the
/// failure as disconnect/timeout on its own bounded trigger).
pub(crate) fn write_frame(
    writer: &FrameWriter,
    frame: &Value,
    cap: u64,
    deadline: Instant,
) -> Result<(), TrafficFailure> {
    let text = frame.to_string();
    let mut guard = writer.lock().expect("writer poisoned");
    let Some(stdin) = guard.as_mut() else {
        return Err(TrafficFailure::WriteFailed(
            "stdin already taken".to_string(),
        ));
    };
    write_frame_bounded(stdin, &text, deadline, cap)
        .map_err(|error| TrafficFailure::WriteFailed(error.to_string()))
}

pub(crate) fn error_reply(id: &Value, code: &str, reason: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": -32000,
            "message": reason,
            "data": { "code": code, "reason": reason },
        },
    })
}

/// Spawns the reader thread owning `reader`. Exits on EOF, on an
/// unparseable/over-cap frame (latched disconnected so pending
/// ops resolve on bounded triggers), or on stop (handle drop).
pub(crate) fn spawn_reader_thread(
    mut reader: PipeReader,
    pending: Arc<PendingTraffic>,
    writer: FrameWriter,
    binding: ReaderBinding,
    persist: Option<PersistHandler>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("adapter-reader".to_string())
        .spawn(move || {
            let cap = pending.frame_cap();
            'outer: loop {
                if pending.stop_requested() {
                    break;
                }
                let deadline = Instant::now() + READER_POLL_SLICE;
                match reader.read_line_before(deadline, cap_usize(cap)) {
                    Ok(line) => {
                        if !route_frame_traffic(
                            &line, &pending, &writer, &binding, &persist,
                        ) {
                            pending.set_disconnected();
                            break 'outer;
                        }
                    },
                    Err(ReadError::Timeout) => continue,
                    Err(ReadError::Eof)
                    | Err(ReadError::OverCap(_))
                    | Err(ReadError::Io(_)) => {
                        pending.set_disconnected();
                        break 'outer;
                    },
                }
            }
        })
        .expect("adapter reader thread spawns")
}

fn cap_usize(cap: u64) -> usize {
    cap.min(usize::MAX as u64) as usize
}

/// Reader-side routing with the live pending set (choice dispatch
/// needs the real handler slot, unlike the free `route_frame`
/// shape kept for unit symmetry).
fn route_frame_traffic(
    text: &str,
    pending: &Arc<PendingTraffic>,
    writer: &FrameWriter,
    binding: &ReaderBinding,
    persist: &Option<PersistHandler>,
) -> bool {
    let frame: Value = match serde_json::from_str(text) {
        Ok(frame) => frame,
        Err(_) => return false,
    };
    let has_result = frame.get("result").is_some();
    let has_error = frame.get("error").is_some();
    if let Some(id) = frame.get("id").cloned() {
        if has_result || has_error {
            // Strict reply envelope before admission: JSON-RPC
            // marker present and exactly one outcome slot. A
            // reply failing either is dropped (never deposited
            // for a pending call); the waiting op resolves on
            // its own bounded trigger.
            if frame.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
                || (has_result && has_error)
            {
                return true;
            }
            pending.deposit_response(id_key(&id), frame);
            return true;
        }
        match frame.get("method").and_then(Value::as_str) {
            Some("adapter.requestChoice") => {
                if let Err(reason) = inbound::validate_inbound_params(
                    frame.get("params").unwrap_or(&Value::Null),
                    binding,
                    pending,
                ) {
                    let _ = write_frame(
                        writer,
                        &error_reply(&id, "relay.framing", &reason),
                        pending.frame_cap(),
                        Instant::now() + Duration::from_secs(5),
                    );
                    return true;
                }
                if pending.take_choice_handler().is_some() {
                    inbound::dispatch_choice_frame(
                        &frame,
                        pending,
                        writer,
                        &binding.target,
                    );
                } else if pending.enqueue_choice(frame).is_err() {
                    let _ = write_frame(
                        writer,
                        &error_reply(
                            &id,
                            "relay.queue_full",
                            "choice queue full",
                        ),
                        pending.frame_cap(),
                        Instant::now() + Duration::from_secs(5),
                    );
                }
                true
            },
            Some("adapter.persistState") => {
                if let Err(reason) = inbound::validate_inbound_params(
                    frame.get("params").unwrap_or(&Value::Null),
                    binding,
                    pending,
                ) {
                    let _ = write_frame(
                        writer,
                        &error_reply(&id, "relay.framing", &reason),
                        pending.frame_cap(),
                        Instant::now() + Duration::from_secs(5),
                    );
                    return true;
                }
                inbound::handle_persist_frame(
                    &frame,
                    binding,
                    persist,
                    writer,
                    pending.frame_cap(),
                );
                true
            },
            _ => {
                let _ = write_frame(
                    writer,
                    &error_reply(
                        &id,
                        "relay.framing",
                        "unknown adapter method",
                    ),
                    pending.frame_cap(),
                    Instant::now() + Duration::from_secs(5),
                );
                true
            },
        }
    } else if frame.get("method").and_then(Value::as_str)
        == Some("adapter.lifecycleEvent")
    {
        pending.push_lifecycle(frame);
        true
    } else {
        true
    }
}

pub(crate) mod inbound;
pub(crate) mod ops;

fn id_key(id: &Value) -> String {
    match id {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use serde_json::json;

    use super::super::traffic::PendingTraffic;
    use super::super::traffic::TrafficFailure;

    #[test]
    fn deposit_after_retire_is_dropped() {
        let pending = PendingTraffic::new();
        pending.register_outstanding("1");
        pending.retire_outstanding("1");
        pending.deposit_response("1".to_string(), json!({"late": true}));
        let outcome = pending
            .wait_response("1", Instant::now() + Duration::from_millis(30));
        assert!(
            matches!(outcome, Err(TrafficFailure::Timeout)),
            "retired id never admits a late deposit: {outcome:?}"
        );
    }

    #[test]
    fn duplicate_deposit_first_response_wins() {
        let pending = PendingTraffic::new();
        pending.register_outstanding("2");
        pending.deposit_response("2".to_string(), json!({"v": 1}));
        pending.deposit_response("2".to_string(), json!({"v": 2}));
        let frame = pending
            .wait_response("2", Instant::now() + Duration::from_secs(2))
            .expect("first deposit admits");
        assert_eq!(
            frame["v"], 1,
            "duplicate never replaces the stored first response"
        );
    }

    #[test]
    fn retire_clears_stored_response() {
        let pending = PendingTraffic::new();
        pending.register_outstanding("3");
        pending.deposit_response("3".to_string(), json!({"v": 1}));
        pending.retire_outstanding("3");
        let outcome = pending
            .wait_response("3", Instant::now() + Duration::from_millis(30));
        assert!(
            matches!(outcome, Err(TrafficFailure::Timeout)),
            "retirement clears any stored response: {outcome:?}"
        );
    }
}
