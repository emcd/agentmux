//! Live ACP agent child: spawn, framed JSON-RPC, and event dispatch.
//!
//! Owns the adapter side of the agent protocol (the wire the reference
//! adapter never speaks): spawning the agent executable directly (no
//! shell middleman), numbered requests with bounded waits, and a
//! reader thread that routes replies by numeric id and surfaces agent
//! notifications as [`AgentEvent`]s. Replies and notifications are the
//! only traffic; the supervisor-facing wire lives elsewhere.
//!
//! IO is injected: production builds the pipe around a spawned child's
//! stdio, tests around a socket pair with a thread playing the agent.
//! Framing, routing, and the pending table are the production code
//! paths in both cases. The pipe itself records no diagnostics: a
//! malformed agent frame is discarded, and transport failure surfaces
//! through request errors and reader cessation.

use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::Duration,
};

use serde_json::{Value, json};

/// How to launch the agent child: whitespace-split command template,
/// target working directory, explicit environment.
#[derive(Clone)]
pub struct AgentLaunch {
    pub command_template: String,
    pub working_directory: PathBuf,
    pub environment: Vec<(String, String)>,
    /// Retry the spawn on kernel ETXTBSY (parallel rebuild racing an
    /// exec). Production opts in; single-shot callers surface the
    /// failure immediately.
    pub retry_on_text_busy: bool,
}

/// Why an agent request did not return a result. Adapter-owned
/// failure taxonomy: evidence, not prose.
#[derive(Debug)]
pub enum AgentRequestError {
    /// The agent answered with an error payload.
    Failed(String),
    /// No answer within the bound.
    Timeout(Duration),
    /// The transport closed before answering.
    ConnectionClosed { reason: String },
    /// The request never reached the child.
    TransportUnavailable { reason: String },
}

/// One agent notification, read off the child's stdout by the reader
/// thread. Replies (numeric id) never surface here; they resolve the
/// pending table.
#[derive(Debug)]
pub enum AgentEvent {
    /// `session/update` params for the replay buffer.
    Update(Value),
    /// `session/request_permission` with its wire id and params.
    Permission { id: u64, params: Value },
    /// The child's stdout closed.
    Closed,
    /// A read failed; the reader thread is gone after this.
    ReadFailed(String),
}

const SPAWN_TEXT_BUSY_RETRIES: u8 = 2;
const SPAWN_TEXT_BUSY_RETRY_DELAY: Duration = Duration::from_millis(50);

fn is_text_busy(error: &io::Error) -> bool {
    error.raw_os_error() == Some(26)
}

fn spawn_command(
    parts: &[&str],
    working_directory: &Path,
    environment: &[(String, String)],
    retry_on_text_busy: bool,
    retries_remaining: u8,
) -> io::Result<Child> {
    let mut command = Command::new(parts[0]);
    command
        .args(&parts[1..])
        .current_dir(working_directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in environment {
        command.env(key, value);
    }
    command.env_remove(crate::protocol::PAYLOAD_ENVIRONMENT_VARIABLE);
    match command.spawn() {
        Ok(child) => Ok(child),
        Err(error)
            if retry_on_text_busy
                && retries_remaining > 0
                && is_text_busy(&error) =>
        {
            thread::sleep(SPAWN_TEXT_BUSY_RETRY_DELAY);
            spawn_command(
                parts,
                working_directory,
                environment,
                retry_on_text_busy,
                retries_remaining - 1,
            )
        },
        Err(source) => Err(source),
    }
}

fn write_frame(
    stdin: &Mutex<Box<dyn Write + Send>>,
    payload: &str,
) -> io::Result<()> {
    let mut guard = stdin
        .lock()
        .map_err(|_| io::Error::other("agent stdin poisoned"))?;
    guard.write_all(payload.as_bytes())?;
    guard.write_all(b"\n")?;
    guard.flush()
}

/// How a dispatched turn settled, observed after the framed write.
/// Target-health observability only: the member evidence was already
/// recorded at the write.
#[derive(Debug)]
pub enum PromptCompletion {
    Completed { stop_reason: String },
    ProtocolError(String),
    ConnectionClosed { reason: String },
}

/// Why a prompt never reached the agent.
#[derive(Debug)]
pub enum PromptSendError {
    /// A turn is already in flight; single-flight, never queued.
    Busy,
    /// Serialization failed; provably nothing was written.
    Serialize(String),
    /// The framed write failed; no proof either way.
    Transport(String),
}

/// A dispatched turn awaiting its completion: the request id naming
/// the turn, and the channel its completion arrives on. The waiter
/// polls in slices so fence and cancel traffic keep flowing; the
/// channel never blocks the run loop.
pub struct PromptTicket {
    pub request_id: u64,
    pub completion: mpsc::Receiver<PromptCompletion>,
}

/// The live agent child and its protocol pipe. The reader thread owns
/// the child's stdout; `AgentPipe` owns stdin and the pending table.
pub struct AgentPipe {
    stdin: Arc<Mutex<Box<dyn Write + Send>>>,
    pending: Arc<Mutex<HashMap<u64, mpsc::Sender<ResponseEnvelope>>>>,
    prompt_slot: PromptSlot,
    reader_ceased: Arc<AtomicBool>,
    reader_handle: Mutex<Option<thread::JoinHandle<()>>>,
    shutdown_child: Arc<Mutex<Option<Child>>>,
    next_id: AtomicU64,
}

enum ResponseEnvelope {
    Result(Value),
    Error(String),
}

/// The in-flight prompt: its wire id plus the channel its completion
/// arrives on. Shared between the pipe (which registers it) and the
/// reader (which routes the reply into it).
type PromptSlot = Arc<Mutex<Option<(u64, mpsc::Sender<PromptCompletion>)>>>;

impl AgentPipe {
    /// Spawns the agent child per `launch` and starts the reader.
    /// The child's stderr drains on its own thread from the spawn
    /// instant (stdout carries frames only): an undrained pipe parks
    /// a chatty child mid-bootstrap, which is exactly the failure
    /// the drain exists to prevent.
    pub fn spawn(
        launch: &AgentLaunch,
    ) -> io::Result<(Self, mpsc::Receiver<AgentEvent>)> {
        let parts: Vec<&str> =
            launch.command_template.split_whitespace().collect();
        if parts.is_empty() {
            return Err(io::Error::other("agent command template is empty"));
        }
        let mut child = spawn_command(
            &parts,
            &launch.working_directory,
            &launch.environment,
            launch.retry_on_text_busy,
            SPAWN_TEXT_BUSY_RETRIES,
        )?;
        let stdin = child.stdin.take().ok_or_else(|| {
            io::Error::other("agent child stdin unavailable")
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            io::Error::other("agent child stdout unavailable")
        })?;
        if let Some(stderr) = child.stderr.take() {
            spawn_stderr_drain(stderr);
        }
        Ok(Self::with_io(
            Box::new(stdin),
            Box::new(BufReader::new(stdout)),
            Some(child),
        ))
    }

    /// Builds a pipe around injected IO. Tests pass a socket-backed
    /// reader and writer with a thread playing the agent; `child` is
    /// `None` there and shutdown only joins the reader.
    pub fn with_io(
        stdin: Box<dyn Write + Send>,
        stdout: Box<dyn BufRead + Send>,
        child: Option<Child>,
    ) -> (Self, mpsc::Receiver<AgentEvent>) {
        let stdin = Arc::new(Mutex::new(stdin));
        let pending: Arc<Mutex<HashMap<u64, mpsc::Sender<ResponseEnvelope>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let prompt_slot: PromptSlot = Arc::new(Mutex::new(None));
        let (event_tx, event_rx) = mpsc::channel::<AgentEvent>();
        let reader_ceased = Arc::new(AtomicBool::new(false));
        let reader_handle = spawn_agent_reader(
            stdout,
            Arc::clone(&pending),
            Arc::clone(&prompt_slot),
            event_tx,
            Arc::clone(&reader_ceased),
        );
        (
            Self {
                stdin,
                pending,
                prompt_slot,
                reader_ceased,
                reader_handle: Mutex::new(Some(reader_handle)),
                shutdown_child: Arc::new(Mutex::new(child)),
                next_id: AtomicU64::new(1),
            },
            event_rx,
        )
    }

    /// Sends one numbered request and waits up to `timeout` for the
    /// agent's reply. Numeric ids start at 1 and never wrap: reaching
    /// the top fails fast as unreachable-in-practice.
    pub fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, AgentRequestError> {
        let request_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if request_id == u64::MAX {
            return Err(AgentRequestError::Failed(
                "agent wire id exhausted".to_string(),
            ));
        }
        let (tx, rx) = mpsc::channel::<ResponseEnvelope>();
        {
            let mut pending = self.pending.lock().expect("pending mutex");
            pending.insert(request_id, tx);
        }
        let message = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": method,
            "params": params,
        }))
        .map_err(|source| {
            self.pending
                .lock()
                .expect("pending mutex")
                .remove(&request_id);
            AgentRequestError::Failed(format!(
                "serialize agent request failed: {source}"
            ))
        })?;
        if let Err(source) = write_frame(&self.stdin, message.as_str()) {
            self.pending
                .lock()
                .expect("pending mutex")
                .remove(&request_id);
            return Err(AgentRequestError::TransportUnavailable {
                reason: format!("write agent request failed: {source}"),
            });
        }
        match rx.recv_timeout(timeout) {
            Ok(ResponseEnvelope::Result(value)) => Ok(value),
            Ok(ResponseEnvelope::Error(reason)) => {
                Err(AgentRequestError::Failed(reason))
            },
            Err(RecvTimeoutError::Timeout) => {
                self.pending
                    .lock()
                    .expect("pending mutex")
                    .remove(&request_id);
                Err(AgentRequestError::Timeout(timeout))
            },
            Err(RecvTimeoutError::Disconnected) => {
                Err(AgentRequestError::ConnectionClosed {
                    reason: "agent transport closed before response"
                        .to_string(),
                })
            },
        }
    }

    /// Dispatches one `session/prompt` turn. The framed write is the
    /// delivery boundary: `Ok` is returned immediately after the write
    /// succeeds, with the completion arriving later on the ticket.
    /// A turn already in flight refuses with [`PromptSendError::Busy`]
    /// (single-flight, never queued); serialization failure is
    /// provable no-effect; a write error proves nothing either way.
    pub fn send_prompt(
        &self,
        session_id: &str,
        prompt: &str,
    ) -> Result<PromptTicket, PromptSendError> {
        {
            let slot = self.prompt_slot.lock().expect("prompt mutex");
            if slot.is_some() {
                return Err(PromptSendError::Busy);
            }
        }
        let request_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel::<PromptCompletion>();
        {
            let mut slot = self.prompt_slot.lock().expect("prompt mutex");
            *slot = Some((request_id, tx));
        }
        let message = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{"type": "text", "text": prompt}],
            },
        }))
        .map_err(|source| {
            self.prompt_slot.lock().expect("prompt mutex").take();
            PromptSendError::Serialize(format!(
                "serialize ACP prompt failed: {source}"
            ))
        })?;
        if let Err(source) = write_frame(&self.stdin, message.as_str()) {
            self.prompt_slot.lock().expect("prompt mutex").take();
            return Err(PromptSendError::Transport(format!(
                "write ACP prompt failed: {source}"
            )));
        }
        Ok(PromptTicket {
            request_id,
            completion: rx,
        })
    }

    /// Answers one agent-originated call (a permission request) with
    /// a result payload. Fire-and-forget: a dead pipe fails open here
    /// and the failure surfaces through reader cessation, never as a
    /// second disposition on the choice.
    pub fn answer_agent_call(&self, id: u64, result: Value) {
        let message = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }));
        if let Ok(message) = message {
            let _ = write_frame(&self.stdin, message.as_str());
        }
    }

    /// Whether the reader thread has left its loop, by EOF or panic.
    /// Shared rather than derived from the join handle because the
    /// pipe moves into the driving thread while the fence observer
    /// stays outside: a flag survives the move, a handle does not.
    #[must_use]
    pub fn reader_ceased(&self) -> bool {
        self.reader_ceased.load(Ordering::Relaxed)
    }

    /// Kills the child (closing stdout unblocks the reader) and joins
    /// the reader thread. With no child (injected IO) joins the
    /// reader once its side closes.
    /// Kills and reaps the child without touching the writer/reader
    /// locks: fence authority stays reachable while a request is
    /// parked in a blocking read (bootstrap initialize above all),
    /// so cessation never waits on protocol timeouts.
    pub fn terminate_child(&self) -> bool {
        let child = self
            .shutdown_child
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        match child {
            Some(mut child) => {
                let _ = child.kill();
                child.wait().is_ok()
            },
            None => true,
        }
    }

    /// Terminates the child and joins the reader within `bound`.
    /// A descendant inheriting the child's stdout keeps the reader
    /// parked past the bound: that reports false (never success on
    /// expiry) and the caller runs its bounded sweep before
    /// retrying — the reader then observes EOF and joins.
    pub fn shutdown(&self) -> bool {
        let terminated = self.terminate_child();
        let handle = self
            .reader_handle
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        let joined = match handle {
            Some(handle) => join_bounded(handle, READER_JOIN_BOUND),
            None => true,
        };
        terminated && joined
    }
}

/// Bound on reader/pump joins during shutdown: past it the caller
/// sweeps descendants (which unblocks the parked reader by closing
/// its last writer) and retries, instead of waiting unboundedly.
pub const READER_JOIN_BOUND: Duration = Duration::from_secs(2);

/// Joins `handle` on a helper thread so the wait itself is bounded:
/// expiry reports false and abandons the thread (process exit
/// reclaims it); success is only ever a real join.
pub fn join_bounded(handle: thread::JoinHandle<()>, bound: Duration) -> bool {
    let (tx, rx) = mpsc::channel::<()>();
    thread::spawn(move || {
        let _ = handle.join();
        let _ = tx.send(());
    });
    matches!(rx.recv_timeout(bound), Ok(()))
}

impl Drop for AgentPipe {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

/// Routes a numeric-id reply to the in-flight prompt when the id
/// matches, returning true. The completion is target-health
/// observability: `Completed` carries the stop reason, an error
/// payload carries the protocol failure, and a dropped slot (reader
/// exit) surfaces as `ConnectionClosed` on the ticket channel.
fn route_prompt_reply(
    prompt_slot: &Mutex<Option<(u64, mpsc::Sender<PromptCompletion>)>>,
    id: u64,
    decoded: &Value,
) -> bool {
    let sender = {
        let mut slot = prompt_slot.lock().expect("prompt mutex");
        match slot.as_ref() {
            Some((active, _)) if *active == id => {
                slot.take().map(|(_, sender)| sender)
            },
            _ => None,
        }
    };
    let Some(sender) = sender else {
        return false;
    };
    let completion = if let Some(error) = decoded.get("error") {
        PromptCompletion::ProtocolError(error.to_string())
    } else {
        let stop_reason = decoded
            .get("result")
            .and_then(|result| result.get("stopReason"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        match stop_reason {
            Some(stop_reason) => PromptCompletion::Completed { stop_reason },
            None => PromptCompletion::ProtocolError(
                "ACP session/prompt response missing result.stopReason"
                    .to_string(),
            ),
        }
    };
    let _ = sender.send(completion);
    true
}

fn spawn_stderr_drain(stderr: std::process::ChildStderr) {
    thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {},
                Err(_) => break,
            }
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                eprintln!("agentmux-adapter-acp: agent: {trimmed}");
            }
        }
    });
}

fn spawn_agent_reader(
    reader: Box<dyn BufRead + Send>,
    pending: Arc<Mutex<HashMap<u64, mpsc::Sender<ResponseEnvelope>>>>,
    prompt_slot: PromptSlot,
    events: mpsc::Sender<AgentEvent>,
    ceased: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = reader;
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {},
                Err(_) => {
                    let _ = events.send(AgentEvent::ReadFailed(
                        "agent stdout read failed".to_string(),
                    ));
                    break;
                },
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let decoded: Value = match serde_json::from_str(trimmed) {
                Ok(value) => value,
                Err(_) => continue,
            };
            if let Some(method) = decoded.get("method").and_then(Value::as_str)
            {
                match method {
                    "session/update" => {
                        let _ = events.send(AgentEvent::Update(
                            decoded
                                .get("params")
                                .cloned()
                                .unwrap_or(Value::Null),
                        ));
                    },
                    "session/request_permission" => {
                        if let Some(id) =
                            decoded.get("id").and_then(Value::as_u64)
                        {
                            let _ = events.send(AgentEvent::Permission {
                                id,
                                params: decoded
                                    .get("params")
                                    .cloned()
                                    .unwrap_or(Value::Null),
                            });
                        }
                    },
                    _ => {},
                }
                continue;
            }
            if let Some(id) = decoded.get("id").and_then(Value::as_u64) {
                if route_prompt_reply(&prompt_slot, id, &decoded) {
                    continue;
                }
                let envelope = if let Some(error) = decoded.get("error") {
                    ResponseEnvelope::Error(error.to_string())
                } else {
                    ResponseEnvelope::Result(
                        decoded.get("result").cloned().unwrap_or(Value::Null),
                    )
                };
                let sender =
                    pending.lock().expect("pending mutex").remove(&id);
                if let Some(sender) = sender {
                    let _ = sender.send(envelope);
                }
                continue;
            }
        }
        pending.lock().expect("pending mutex").clear();
        // Dropping the prompt sender unblocks the ticket as
        // `Disconnected`, which the waiter reads as `ConnectionClosed`.
        prompt_slot.lock().expect("prompt mutex").take();
        ceased.store(true, Ordering::Relaxed);
        let _ = events.send(AgentEvent::Closed);
    })
}
