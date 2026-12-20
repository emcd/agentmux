//! Live ACP effect boundary: the wire engine's submit/snapshot
//! calls against a real agent child.
//!
//! Construction is two-phase so startup custody exists before the
//! agent child does anything interesting: [`AcpBackend::spawn`]
//! builds an unbootstrapped backend (the supervisor startup slot
//! installs it immediately), then [`AcpBackend::bootstrap`] spawns
//! the child, publishes its pipe into shared state before the first
//! protocol request (a fence signal arriving mid-bootstrap reaches
//! the child), and runs the ordered ACP bootstrap. Bootstrap
//! failures refuse startup before wire traffic with the typed code
//! on stderr; the supervisor maps the pre-hello exit to its launch
//! refusal (typed-code carriage across bind is the named follow-on
//! in the change design).
//!
//! `submit` writes the framed `session/prompt` (the delivery
//! boundary), then waits only to classify the turn's first signal:
//! a permission pre-empts completion (the agent blocks its turn on
//! the answer, so completion cannot arrive first while one is
//! outstanding). The ack is fixed at the write in every branch; the
//! completion is health observability. When a permission wins, the
//! engine raises `requestChoice`, records the relay outcome, and
//! calls [`EffectBoundary::choice_resolved`] here, which answers
//! the agent — record-before-respond preserved across the seam.
//!
//! Choice ownership is keyed to the originating turn: permissions
//! carry the waiting turn's identity, a second permission during
//! the same wait is answered `Cancelled` at once (the in-process
//! single-flight gate-drop), and a permission arriving with no turn
//! waiting — or left over from a classified turn — is likewise
//! answered `Cancelled` with a diagnostic, never parked silently
//! and never attached to a later submit.
//!
//! Persistence is completion-driven, never ack-driven: the engine's
//! ack-time turn markers are suppressed for this backend
//! (`persist_on_ack` false), and a per-turn watcher queues the
//! submit correlation only when the agent's prompt completion
//! actually arrives; the engine drains the queue into genuine
//! per-completed-turn persist writes. Refused and unknown submits
//! never mark.
//!
//! A pump thread owns agent events between calls: updates ingest
//! into the replay buffer continuously (looks never wait on a
//! turn). Cleanup is adapter-owned: teardown kills and reaps the
//! agent child through the pipe; no descendants exist beyond it.

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::adapter::backend::{
    ChoiceOptionSpec, ChoiceRequestSpec, EffectBoundary, LiveEntry,
    SnapshotPoll, SubmitMember, SubmitTurn,
};
use crate::adapter::choice::ChoiceResolution;
use crate::adapter::lifecycle::StderrSink;
use crate::adapter::submit::OutcomeLiteral;
use crate::protocol::ToolCallStatus;
use crate::protocol::replay::{PendingToolCall, ReplayEntry};

use super::agent::{AgentEvent, AgentLaunch, AgentPipe, PromptCompletion};
use super::bootstrap::{
    BootstrapError, SessionSelect, bootstrap_over_pipe, spawn_failure,
};
use super::replay_buf::parse_replay_entries_from_params;
use super::turn::{SubmitReply, TurnGate, submit_turn};

/// How long a submit waits for the turn's permission-or-completion
/// signal before classifying on write evidence alone. Generous: the
/// supervisor-side watchdog bounds the ack from the declared latency
/// (published at 120s for prompts), and a permission that outlives
/// this bound belongs to a turn the agent has already abandoned.
pub const TURN_SIGNAL_WAIT: Duration = Duration::from_secs(120);

const SIGNAL_POLL_INTERVAL: Duration = Duration::from_millis(5);

struct BufferState {
    entries: Vec<ReplayEntry>,
    pending_calls: HashMap<String, PendingToolCall>,
}

struct PendingPermission {
    agent_id: u64,
    spec: ChoiceRequestSpec,
    turn: u64,
}

/// The bootstrapped child: pipe plus selected session id, published
/// into shared state the moment the child exists so teardown can
/// reach it mid-bootstrap.
struct Live {
    pipe: Arc<AgentPipe>,
    session_id: Mutex<String>,
}

type LiveSlot = Arc<Mutex<Option<Arc<Live>>>>;

/// Live ACP backend. [`AcpBackend::spawn`] is infallible and cheap;
/// [`AcpBackend::bootstrap`] owns every fallible startup step.
pub struct AcpBackend {
    target: String,
    launch: Option<AgentLaunch>,
    select: SessionSelect,
    bootstrap_timeout: Duration,
    live_state: LiveSlot,
    gate: Mutex<TurnGate>,
    buffer: Arc<Mutex<BufferState>>,
    permission_slot: Arc<Mutex<Option<PendingPermission>>>,
    waiting_turn: Arc<AtomicU64>,
    next_turn: AtomicU64,
    pending_agent_id: Mutex<Option<u64>>,
    completed_turns: Arc<Mutex<VecDeque<String>>>,
    dead_turns: Arc<Mutex<VecDeque<String>>>,
    disconnected: Arc<AtomicBool>,
    live: AtomicBool,
    pump: Mutex<Option<JoinHandle<()>>>,
}

impl AcpBackend {
    /// Builds an unbootstrapped backend; install it in startup
    /// custody, then call [`AcpBackend::bootstrap`].
    pub fn spawn(
        target: String,
        launch: AgentLaunch,
        select: SessionSelect,
        bootstrap_timeout: Duration,
    ) -> Arc<Self> {
        Arc::new(Self::bare(target, Some(launch), select, bootstrap_timeout))
    }

    /// Assembles an already-bootstrapped backend around injected
    /// IO: the hermetic-test seam, sharing every production path
    /// downstream of bootstrap.
    pub fn assemble(
        pipe: AgentPipe,
        events: mpsc::Receiver<AgentEvent>,
        session_id: String,
        target: String,
    ) -> Arc<Self> {
        let backend = Arc::new(Self::bare(
            target,
            None,
            SessionSelect {
                configured_session_id: None,
                hydrated_session_id: None,
            },
            Duration::from_secs(30),
        ));
        *backend.live_state.lock().expect("live state mutex") =
            Some(Arc::new(Live {
                pipe: Arc::new(pipe),
                session_id: Mutex::new(session_id),
            }));
        backend.start_pump(events);
        backend
    }

    fn bare(
        target: String,
        launch: Option<AgentLaunch>,
        select: SessionSelect,
        bootstrap_timeout: Duration,
    ) -> Self {
        Self {
            target,
            launch,
            select,
            bootstrap_timeout,
            live_state: Arc::new(Mutex::new(None)),
            gate: Mutex::new(TurnGate::new()),
            buffer: Arc::new(Mutex::new(BufferState {
                entries: Vec::new(),
                pending_calls: HashMap::new(),
            })),
            permission_slot: Arc::new(Mutex::new(None)),
            waiting_turn: Arc::new(AtomicU64::new(0)),
            next_turn: AtomicU64::new(1),
            pending_agent_id: Mutex::new(None),
            completed_turns: Arc::new(Mutex::new(VecDeque::new())),
            dead_turns: Arc::new(Mutex::new(VecDeque::new())),
            disconnected: Arc::new(AtomicBool::new(false)),
            live: AtomicBool::new(true),
            pump: Mutex::new(None),
        }
    }

    /// Spawns the agent child, publishes custody, and runs the
    /// ordered ACP bootstrap. Idempotent after success; a failed
    /// bootstrap tears the child down and clears custody.
    pub fn bootstrap(&self) -> Result<(), BootstrapError> {
        if self.live_state.lock().expect("live state mutex").is_some() {
            return Ok(());
        }
        let launch = self.launch.clone().ok_or_else(|| BootstrapError {
            code: super::bootstrap::CODE_STARTUP_FAILED.to_string(),
            reason: "ACP backend has no launch configuration".to_string(),
        })?;
        let (pipe, events) = AgentPipe::spawn(&launch)
            .map_err(|error| spawn_failure(&error))?;
        let live = Arc::new(Live {
            pipe: Arc::new(pipe),
            session_id: Mutex::new(String::new()),
        });
        // Publication serializes with teardown: if an abort landed
        // while the child was spawning, custody is refused here and
        // the just-spawned child is killed at once — never left
        // running under a backend that already reported teardown.
        {
            let mut slot = self.live_state.lock().expect("live state mutex");
            if !self.live.load(Ordering::Relaxed) {
                drop(slot);
                live.pipe.terminate_child();
                return Err(BootstrapError {
                    code: super::bootstrap::CODE_STARTUP_FAILED.to_string(),
                    reason: "bootstrap aborted by teardown".to_string(),
                });
            }
            *slot = Some(Arc::clone(&live));
        }
        self.start_pump(events);
        let result = bootstrap_over_pipe(
            &live.pipe,
            &launch.working_directory,
            &self.select,
            self.bootstrap_timeout,
        );
        match result {
            Ok(session_id) => {
                *live.session_id.lock().expect("session id mutex") =
                    session_id;
                Ok(())
            },
            Err(error) => {
                let _ = self.teardown();
                Err(error)
            },
        }
    }

    fn start_pump(&self, events: mpsc::Receiver<AgentEvent>) {
        let pump = spawn_pump(
            events,
            Arc::clone(&self.buffer),
            Arc::clone(&self.permission_slot),
            Arc::clone(&self.waiting_turn),
            Arc::clone(&self.disconnected),
            Arc::clone(&self.live_state),
        );
        *self.pump.lock().expect("pump mutex") = Some(pump);
    }

    /// The agent session id bootstrap selected, once bootstrapped.
    #[must_use]
    pub fn session_id(&self) -> Option<String> {
        let live =
            self.live_state.lock().expect("live state mutex").clone()?;
        let session_id = live.session_id.lock().expect("session id mutex");
        if session_id.is_empty() {
            None
        } else {
            Some(session_id.clone())
        }
    }

    /// Kills and reaps the direct agent child without joining any
    /// thread: the first shutdown phase, reachable while readers
    /// are still parked (a descendant holding stdout keeps the
    /// reader alive past the direct child's death).
    pub fn terminate_child(&self) -> bool {
        match self.current_live() {
            Some(live) => live.pipe.terminate_child(),
            None => true,
        }
    }

    /// Ordered teardown: close admission, terminate the direct
    /// child, then join reader/pump within bounds. A descendant
    /// inheriting stdout can hold the reader past the bound —
    /// teardown then reports false; the dedicated executable runs
    /// its bounded descendant sweep between terminate and teardown
    /// so the joins succeed (library Drop never sweeps).
    pub fn teardown(&self) -> bool {
        self.live.store(false, Ordering::Relaxed);
        self.waiting_turn.store(0, Ordering::Relaxed);
        let live = self.live_state.lock().expect("live state mutex").take();
        let mut ok = true;
        if let Some(live) = live {
            ok &= live.pipe.terminate_child();
            ok &= live.pipe.shutdown();
        }
        let handle =
            self.pump.lock().map(|mut slot| slot.take()).ok().flatten();
        if let Some(handle) = handle {
            ok &= super::agent::join_bounded(
                handle,
                super::agent::READER_JOIN_BOUND,
            );
        }
        ok
    }

    /// Exclusions for the descendant sweep: the agent child is the
    /// only descendant and teardown reaps it, so nothing remains
    /// unowned afterwards.
    #[must_use]
    pub fn sweep_exclusions(&self) -> Option<Vec<u32>> {
        Some(Vec::new())
    }

    fn is_live(&self) -> bool {
        self.live.load(Ordering::Relaxed)
            && !self.disconnected.load(Ordering::Relaxed)
    }

    fn current_live(&self) -> Option<Arc<Live>> {
        self.live_state.lock().expect("live state mutex").clone()
    }

    fn answer_agent_cancelled(&self, agent_id: u64, reason: &str) {
        eprintln!(
            "agentmux-adapter-acp: acp.permission_gate_drop_{reason} \
             agent permission {agent_id} answered cancelled \
             (no relay decision)"
        );
        if let Some(live) = self.current_live() {
            live.pipe.answer_agent_call(
                agent_id,
                json!({"outcome": {"outcome": "cancelled"}}),
            );
        }
    }

    fn release_gate(&self) {
        if let Ok(mut gate) = self.gate.lock() {
            gate.release();
        }
    }
}

impl Drop for AcpBackend {
    fn drop(&mut self) {
        let _ = self.teardown();
    }
}

impl EffectBoundary for AcpBackend {
    fn submit(
        &self,
        correlation: &str,
        members: &[SubmitMember],
    ) -> SubmitTurn {
        let Some(live) = self.current_live() else {
            return SubmitTurn {
                ack: OutcomeLiteral::TransportUnavailable,
                choice: None,
            };
        };
        if !self.is_live() {
            return SubmitTurn {
                ack: OutcomeLiteral::TransportUnavailable,
                choice: None,
            };
        }
        let prompt = members
            .iter()
            .map(|member| String::from_utf8_lossy(&member.payload))
            .collect::<Vec<_>>()
            .join("");
        let session_id =
            live.session_id.lock().expect("session id mutex").clone();
        // Register the waiting turn BEFORE the framed write: the
        // pump tags permissions with the waiting identity at
        // receipt, and a fast agent permission must never find
        // "no turn waiting" merely because registration lagged the
        // write by a thread hop.
        let my_turn = self.next_turn.fetch_add(1, Ordering::Relaxed);
        self.waiting_turn.store(my_turn, Ordering::Relaxed);
        let (reply, dispatched) = {
            let pipe = &live.pipe;
            let mut gate = self.gate.lock().expect("turn gate mutex");
            let mut buffer = self.buffer.lock().expect("buffer mutex");
            let BufferState {
                entries,
                pending_calls,
            } = &mut *buffer;
            submit_turn(
                &mut gate,
                pipe,
                &session_id,
                &prompt,
                entries,
                pending_calls,
            )
        };
        let ack = match &reply {
            SubmitReply::Submitted => OutcomeLiteral::Submitted,
            SubmitReply::RefusedBusy => OutcomeLiteral::RefusedBusy,
            SubmitReply::TransportUnavailable { .. } => {
                OutcomeLiteral::TransportUnavailable
            },
            SubmitReply::SubmissionUnknown { .. } => {
                OutcomeLiteral::SubmissionUnknown
            },
        };
        let Some(turn) = dispatched else {
            self.waiting_turn
                .compare_exchange(
                    my_turn,
                    0,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                )
                .ok();
            return SubmitTurn { ack, choice: None };
        };
        // The write proved submission. Hand the ticket to the
        // completion watcher (persist queues only on genuine
        // completion), then classify: permission pre-empts
        // completion because the agent blocks its turn on the
        // answer. A stale permission parked from an earlier turn
        // is answered cancelled here, never adopted.
        let completion_slot: Arc<Mutex<Option<PromptCompletion>>> =
            Arc::new(Mutex::new(None));
        spawn_completion_watcher(
            turn.ticket.completion,
            correlation.to_string(),
            Arc::clone(&self.completed_turns),
            Arc::clone(&self.dead_turns),
            Arc::clone(&completion_slot),
        );
        let deadline = Instant::now() + TURN_SIGNAL_WAIT;
        let outcome = loop {
            thread::sleep(SIGNAL_POLL_INTERVAL);
            // Completion checks first: the agent cannot raise a
            // permission after its turn completed, so a permission
            // parked beside a completion is late by construction
            // (the reader routes the result frame before any later
            // permission frame) and settles cancelled below.
            let completed = completion_slot
                .lock()
                .expect("completion slot mutex")
                .is_some();
            if completed {
                break PendingOutcome::Settled;
            }
            let mut slot =
                self.permission_slot.lock().expect("permission slot mutex");
            if let Some(pending) = slot.as_ref() {
                if pending.turn == my_turn {
                    let pending = slot.take().expect("checked above");
                    break PendingOutcome::Permission(pending);
                }
                // Stale: belongs to a classified turn. Answer it
                // cancelled and keep waiting for our own signal.
                let stale = slot.take().expect("checked above");
                drop(slot);
                self.answer_agent_cancelled(
                    stale.agent_id,
                    "stale_turn_permission",
                );
                continue;
            }
            drop(slot);
            if Instant::now() >= deadline {
                break PendingOutcome::Settled;
            }
        };
        // A permission that lost the race to completion above (or
        // arrived during the final polls) is late for this turn:
        // answer it cancelled instead of leaving it parked for the
        // next submit to adopt.
        if matches!(outcome, PendingOutcome::Settled)
            && let Some(stale) = self
                .permission_slot
                .lock()
                .expect("permission slot mutex")
                .take()
            && stale.turn == my_turn
        {
            self.answer_agent_cancelled(stale.agent_id, "late_permission");
        }
        self.waiting_turn
            .compare_exchange(my_turn, 0, Ordering::Relaxed, Ordering::Relaxed)
            .ok();
        match outcome {
            PendingOutcome::Permission(pending) => {
                *self.pending_agent_id.lock().expect("pending agent mutex") =
                    Some(pending.agent_id);
                SubmitTurn {
                    ack: OutcomeLiteral::Submitted,
                    choice: Some(pending.spec),
                }
            },
            PendingOutcome::Settled => {
                self.release_gate();
                SubmitTurn { ack, choice: None }
            },
        }
    }

    fn choice_resolved(&self, resolution: &ChoiceResolution) {
        let agent_id = self
            .pending_agent_id
            .lock()
            .expect("pending agent mutex")
            .take();
        let Some(agent_id) = agent_id else {
            return;
        };
        let outcome = match resolution {
            ChoiceResolution::Chosen { option_id, .. } => json!({
                "outcome": "selected",
                "optionId": option_id,
            }),
            ChoiceResolution::Cancelled { .. } => {
                json!({"outcome": "cancelled"})
            },
        };
        if let Some(live) = self.current_live() {
            live.pipe
                .answer_agent_call(agent_id, json!({"outcome": outcome}));
        }
        self.release_gate();
    }

    fn persist_on_ack(&self, _correlation: &str) -> bool {
        // ACP markers are completion-driven only (see the watcher):
        // an ack proves a write, not a completed turn.
        false
    }

    fn take_completed_turns(&self) -> Vec<String> {
        self.completed_turns
            .lock()
            .expect("completed turns mutex")
            .drain(..)
            .collect()
    }

    fn take_dead_turns(&self) -> Vec<String> {
        self.dead_turns
            .lock()
            .expect("dead turns mutex")
            .drain(..)
            .collect()
    }

    fn poll_snapshot(
        &self,
        target: &str,
        _anchor_ms: u64,
        _now_ms: u64,
    ) -> SnapshotPoll {
        if target != self.target {
            return SnapshotPoll::Unavailable {
                reason: "no_snapshot_unbound_target",
            };
        }
        if self.disconnected.load(Ordering::Relaxed) {
            return SnapshotPoll::Unavailable {
                reason: "acp_agent_disconnected",
            };
        }
        if !self.live.load(Ordering::Relaxed) {
            return SnapshotPoll::Unavailable {
                reason: "acp_adapter_shutting_down",
            };
        }
        if self.current_live().is_none() {
            // Bootstrap still running (or never ran): prime-wait.
            return SnapshotPoll::NotYet;
        }
        let buffer = self.buffer.lock().expect("buffer mutex");
        SnapshotPoll::Available(
            buffer
                .entries
                .iter()
                .enumerate()
                .map(|(index, entry)| live_entry(index as u64 + 1, entry))
                .collect(),
        )
    }
}

enum PendingOutcome {
    Permission(PendingPermission),
    Settled,
}

fn spawn_completion_watcher(
    completion: mpsc::Receiver<PromptCompletion>,
    correlation: String,
    completed_turns: Arc<Mutex<VecDeque<String>>>,
    dead_turns: Arc<Mutex<VecDeque<String>>>,
    slot: Arc<Mutex<Option<PromptCompletion>>>,
) {
    thread::spawn(move || {
        let outcome = completion.recv();
        if outcome.is_err() {
            // The reader dropped the prompt sender (agent gone):
            // publish the closed outcome so the classification
            // waiter settles now instead of at its full bound, and
            // report the turn definitively dead so deferred-persist
            // bookkeeping retires on evidence, not inference.
            dead_turns
                .lock()
                .expect("dead turns mutex")
                .push_back(correlation);
            *slot.lock().expect("completion slot mutex") =
                Some(PromptCompletion::ConnectionClosed {
                    reason: "agent disconnected during turn".to_string(),
                });
            return;
        }
        match &outcome {
            Ok(PromptCompletion::Completed { .. }) => {
                completed_turns
                    .lock()
                    .expect("completed turns mutex")
                    .push_back(correlation);
            },
            Ok(PromptCompletion::ProtocolError(_))
            | Ok(PromptCompletion::ConnectionClosed { .. })
            | Err(_) => {
                dead_turns
                    .lock()
                    .expect("dead turns mutex")
                    .push_back(correlation);
            },
        }
        if let Ok(outcome) = outcome {
            *slot.lock().expect("completion slot mutex") = Some(outcome);
        }
    });
}

fn live_entry(seq: u64, entry: &ReplayEntry) -> LiveEntry {
    match entry {
        ReplayEntry::User { lines, source } => LiveEntry {
            kind: "user".to_string(),
            seq,
            text: lines.join("\n"),
            truncated: false,
            entry_meta: Some(json!({
                "source": match source {
                    crate::protocol::replay::UserSource::PromptPath => {
                        "prompt_path"
                    },
                    crate::protocol::replay::UserSource::ReaderThread => {
                        "reader_thread"
                    },
                },
            })),
        },
        ReplayEntry::Agent { lines } => LiveEntry {
            kind: "agent".to_string(),
            seq,
            text: lines.join("\n"),
            truncated: false,
            entry_meta: None,
        },
        ReplayEntry::Cognition { lines } => LiveEntry {
            kind: "cognition".to_string(),
            seq,
            text: lines.join("\n"),
            truncated: false,
            entry_meta: None,
        },
        ReplayEntry::Invocation {
            call_id,
            status,
            invocation,
            result,
        } => LiveEntry {
            kind: "invocation".to_string(),
            seq,
            text: invocation
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or(call_id)
                .to_string(),
            truncated: false,
            entry_meta: Some(json!({
                "call_id": call_id,
                "status": match status {
                    ToolCallStatus::Pending => "pending",
                    ToolCallStatus::Completed => "completed",
                },
                "invocation": invocation,
                "result": result,
            })),
        },
        ReplayEntry::Update { update_kind, lines } => LiveEntry {
            kind: "update".to_string(),
            seq,
            text: lines.join("\n"),
            truncated: false,
            entry_meta: Some(json!({"update_kind": update_kind})),
        },
    }
}

fn permission_spec(params: &Value) -> ChoiceRequestSpec {
    let title = params
        .get("toolCall")
        .and_then(|tool_call| tool_call.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("unknown tool")
        .to_string();
    let species = params
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("other")
        .to_string();
    let options = params
        .get("options")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|opt| {
                    Some(ChoiceOptionSpec {
                        option_id: opt.get("optionId")?.as_str()?.to_string(),
                        name: opt
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        species: opt
                            .get("kind")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    ChoiceRequestSpec {
        title,
        species,
        details: params.to_string(),
        deciders: Vec::new(),
        options,
    }
}

fn answer_cancelled(live_state: &LiveSlot, agent_id: u64, reason: &str) {
    eprintln!(
        "agentmux-adapter-acp: acp.permission_gate_drop_{reason} \
         agent permission {agent_id} answered cancelled \
         (no relay decision)"
    );
    let live = live_state.lock().expect("live state mutex").clone();
    if let Some(live) = live {
        let pipe = &live.pipe;
        pipe.answer_agent_call(
            agent_id,
            json!({"outcome": {"outcome": "cancelled"}}),
        );
    }
}

fn spawn_pump(
    events: mpsc::Receiver<AgentEvent>,
    buffer: Arc<Mutex<BufferState>>,
    permission_slot: Arc<Mutex<Option<PendingPermission>>>,
    waiting_turn: Arc<AtomicU64>,
    disconnected: Arc<AtomicBool>,
    live_state: LiveSlot,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut sink = StderrSink;
        while let Ok(event) = events.recv() {
            match event {
                AgentEvent::Update(params) => {
                    let mut state = buffer.lock().expect("buffer mutex");
                    let BufferState {
                        entries,
                        pending_calls,
                    } = &mut *state;
                    parse_replay_entries_from_params(
                        &params,
                        pending_calls,
                        entries,
                        &mut sink,
                    );
                },
                AgentEvent::Permission { id, params } => {
                    let turn = waiting_turn.load(Ordering::Relaxed);
                    if turn == 0 {
                        answer_cancelled(&live_state, id, "no_turn_waiting");
                        continue;
                    }
                    let spec = permission_spec(&params);
                    let mut slot =
                        permission_slot.lock().expect("permission slot mutex");
                    if slot.is_none() {
                        *slot = Some(PendingPermission {
                            agent_id: id,
                            spec,
                            turn,
                        });
                    } else {
                        drop(slot);
                        answer_cancelled(
                            &live_state,
                            id,
                            "busy_already_pending",
                        );
                    }
                },
                AgentEvent::Closed | AgentEvent::ReadFailed(_) => {
                    disconnected.store(true, Ordering::Relaxed);
                    break;
                },
            }
        }
    })
}
