use std::{
    collections::{HashMap, VecDeque},
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};

use serde_json::{Value, json};

use agentmux::adapter_acp::{
    agent::AgentPipe,
    turn::{SubmitReply, TurnGate, submit_turn},
};
use agentmux::protocol::replay::{PendingToolCall, ReplayEntry, UserSource};

/// A fake agent that answers `session/prompt` from a script, then
/// parks until released — same discipline as the bootstrap fake.
struct FakeAgent {
    seen: Arc<Mutex<Vec<String>>>,
    release: Option<mpsc::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl FakeAgent {
    fn start(
        mut reader: BufReader<UnixStream>,
        mut writer: UnixStream,
        script: Vec<Value>,
    ) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen);
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let mut script: VecDeque<Value> = script.into_iter().collect();
        let handle = thread::spawn(move || {
            let mut line = String::new();
            loop {
                if script.is_empty() {
                    let _ = release_rx.recv();
                    break;
                }
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {},
                    Err(_) => break,
                }
                let request: Value = match serde_json::from_str(line.trim()) {
                    Ok(value) => value,
                    Err(_) => continue,
                };
                let method = request
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                seen_clone.lock().expect("seen mutex").push(method);
                let Some(result) = script.pop_front() else {
                    continue;
                };
                let response = json!({
                    "jsonrpc": "2.0",
                    "id": request.get("id").cloned().unwrap_or(Value::Null),
                    "result": result,
                });
                let mut line = serde_json::to_string(&response)
                    .expect("response serializes");
                line.push('\n');
                if writer.write_all(line.as_bytes()).is_err() {
                    break;
                }
                let _ = writer.flush();
            }
        });
        Self {
            seen,
            release: Some(release_tx),
            handle: Some(handle),
        }
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("seen mutex").clone()
    }

    fn join(&mut self) {
        self.release.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Polls until the fake has seen the expected methods (the submit
/// path returns right after the framed write, ahead of the fake
/// thread's read — asserting immediately would race it).
fn wait_seen(agent: &FakeAgent, expected: &[&str]) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if agent
            .seen()
            .iter()
            .map(String::as_str)
            .eq(expected.iter().copied())
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "fake never saw {expected:?}, saw {:?}",
            agent.seen()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn piped(
    script: Vec<Value>,
) -> (
    AgentPipe,
    FakeAgent,
    Vec<ReplayEntry>,
    HashMap<String, PendingToolCall>,
) {
    let (pipe_to_agent_r, pipe_to_agent_w) =
        UnixStream::pair().expect("unix stream pair");
    let (agent_to_pipe_r, agent_to_pipe_w) =
        UnixStream::pair().expect("unix stream pair");
    let (pipe, _) = AgentPipe::with_io(
        Box::new(pipe_to_agent_w),
        Box::new(BufReader::new(agent_to_pipe_r)),
        None,
    );
    let agent = FakeAgent::start(
        BufReader::new(pipe_to_agent_r),
        agent_to_pipe_w,
        script,
    );
    (pipe, agent, Vec::new(), HashMap::new())
}

/// A framed write resolves Submitted and appends the prompt-path
/// entry after the evidence, never before.
#[test]
fn submitted_appends_prompt_path_entry() {
    let (mut pipe, mut agent, mut buffer, mut pending) = piped(vec![json!({
        "stopReason": "done",
    })]);
    let mut gate = TurnGate::new();
    let (reply, turn) = submit_turn(
        &mut gate,
        &mut pipe,
        "sess-1",
        "hello agent",
        &mut buffer,
        &mut pending,
    );
    assert_eq!(reply, SubmitReply::Submitted);
    let turn = turn.expect("submitted turn observes");
    wait_seen(&agent, &["session/prompt"]);
    assert_eq!(buffer.len(), 1);
    match &buffer[0] {
        ReplayEntry::User { lines, source } => {
            assert_eq!(*source, UserSource::PromptPath);
            assert_eq!(lines, &vec!["hello agent".to_string()]);
        },
        other => panic!("expected prompt-path user entry, got {other:?}"),
    }
    let completion = turn
        .ticket
        .completion
        .recv_timeout(Duration::from_secs(5))
        .expect("completion arrives");
    match completion {
        agentmux::adapter_acp::agent::PromptCompletion::Completed {
            stop_reason,
        } => assert_eq!(stop_reason, "done"),
        other => panic!("expected completion, got {other:?}"),
    }
    agent.join();
}

/// A second submit while a turn is in flight refuses without
/// touching the wire.
#[test]
fn second_submit_refuses_busy() {
    let (mut pipe, mut agent, mut buffer, mut pending) = piped(vec![json!({
        "stopReason": "done",
    })]);
    let mut gate = TurnGate::new();
    let (first, _turn) = submit_turn(
        &mut gate,
        &mut pipe,
        "sess-1",
        "one",
        &mut buffer,
        &mut pending,
    );
    assert_eq!(first, SubmitReply::Submitted);
    let (second, turn) = submit_turn(
        &mut gate,
        &mut pipe,
        "sess-1",
        "two",
        &mut buffer,
        &mut pending,
    );
    assert_eq!(second, SubmitReply::RefusedBusy);
    assert!(turn.is_none());
    wait_seen(&agent, &["session/prompt"]);
    assert_eq!(buffer.len(), 1);
    agent.join();
}

/// Releasing the gate admits the next turn.
#[test]
fn release_admits_next_submit() {
    let (mut pipe, mut agent, mut buffer, mut pending) = piped(vec![
        json!({"stopReason": "done"}),
        json!({"stopReason": "done"}),
    ]);
    let mut gate = TurnGate::new();
    let (first, _turn) = submit_turn(
        &mut gate,
        &mut pipe,
        "sess-1",
        "one",
        &mut buffer,
        &mut pending,
    );
    assert_eq!(first, SubmitReply::Submitted);
    // Drain the first turn's completion: the prompt slot frees when
    // the reply routes, and the second submit needs that slot.
    let first_turn = _turn.expect("first turn dispatched");
    let _ = first_turn
        .ticket
        .completion
        .recv_timeout(Duration::from_secs(5));
    gate.release();
    let (second, turn) = submit_turn(
        &mut gate,
        &mut pipe,
        "sess-1",
        "two",
        &mut buffer,
        &mut pending,
    );
    assert_eq!(second, SubmitReply::Submitted);
    assert!(turn.is_some());
    wait_seen(&agent, &["session/prompt", "session/prompt"]);
    agent.join();
}

/// A writer that always fails: the framed write proves nothing.
struct FailWrite;

impl Write for FailWrite {
    fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("pipe broken"))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::other("pipe broken"))
    }
}

/// A failed write resolves unknown with its basis, and the gate is
/// free for the next attempt.
#[test]
fn failed_write_resolves_unknown() {
    let (agent_to_pipe_r, agent_to_pipe_w) =
        UnixStream::pair().expect("unix stream pair");
    let (mut pipe, _) = AgentPipe::with_io(
        Box::new(FailWrite),
        Box::new(BufReader::new(agent_to_pipe_r)),
        None,
    );
    let mut gate = TurnGate::new();
    let mut buffer = Vec::new();
    let mut pending = HashMap::new();
    let (reply, turn) = submit_turn(
        &mut gate,
        &mut pipe,
        "sess-1",
        "hello",
        &mut buffer,
        &mut pending,
    );
    match reply {
        SubmitReply::SubmissionUnknown { basis } => {
            assert!(basis.contains("pipe broken"), "basis: {basis}");
        },
        other => panic!("expected unknown, got {other:?}"),
    }
    assert!(turn.is_none());
    assert!(buffer.is_empty());
    // Close the far end before shutdown: the parked reader only
    // leaves on EOF, and an unjoined reader hangs the test.
    drop(agent_to_pipe_w);
    pipe.shutdown();
}

/// A turn whose agent vanishes unblocks the ticket as a disconnect.
#[test]
fn vanished_agent_disconnects_ticket() {
    let (mut pipe, mut agent, mut buffer, mut pending) = piped(vec![]);
    let mut gate = TurnGate::new();
    let (reply, turn) = submit_turn(
        &mut gate,
        &mut pipe,
        "sess-1",
        "hello",
        &mut buffer,
        &mut pending,
    );
    assert_eq!(reply, SubmitReply::Submitted);
    let turn = turn.expect("dispatched");
    agent.join();
    let outcome = turn.ticket.completion.recv_timeout(Duration::from_secs(5));
    assert!(outcome.is_err(), "ticket must disconnect, got {outcome:?}");
}
