use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use agentmux::adapter::backend::{EffectBoundary, SnapshotPoll, SubmitMember};
use agentmux::adapter::choice::ChoiceResolution;
use agentmux::adapter::submit::OutcomeLiteral;
use agentmux::adapter_acp::agent::AgentPipe;
use agentmux::adapter_acp::backend::AcpBackend;

/// What the fake agent does on `session/prompt`.
#[derive(Clone, Copy)]
enum PromptBehavior {
    Complete,
    AskPermission,
    AskPermissionHeld,
    DoublePermission,
    LatePermission,
    DieAfterPrompt,
}

/// Scripted ACP agent over a socket pair: answers bootstrap methods,
/// then follows the prompt behavior. Records every frame it reads
/// (requests and the adapter's permission answer) for assertions.
struct FakeAgent {
    seen: Arc<Mutex<Vec<Value>>>,
    release: Option<mpsc::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl FakeAgent {
    fn start(
        mut reader: BufReader<UnixStream>,
        mut writer: UnixStream,
        behavior: PromptBehavior,
    ) -> Self {
        // Read with a short timeout so the release channel can stop
        // the thread while it is parked awaiting a request; without
        // it a join before any prompt would deadlock on read_line.
        let _ = reader
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(50)));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen);
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let handle = thread::spawn(move || {
            let mut line = String::new();
            let mut late_permission = false;
            loop {
                if matches!(
                    release_rx.try_recv(),
                    Ok(()) | Err(mpsc::TryRecvError::Disconnected)
                ) {
                    break;
                }
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {},
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        continue;
                    },
                    Err(_) => break,
                }
                let request: Value = match serde_json::from_str(line.trim()) {
                    Ok(value) => value,
                    Err(_) => continue,
                };
                seen_clone.lock().expect("seen mutex").push(request.clone());
                let method = request
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let id = request.get("id").cloned().unwrap_or(Value::Null);
                let result: Value = match method.as_str() {
                    "initialize" => json!({
                        "agentCapabilities": {
                            "loadSession": true,
                            "promptSession": true,
                        },
                    }),
                    "session/new" => json!({"sessionId": "sess-1"}),
                    "session/prompt" => {
                        match behavior {
                            PromptBehavior::Complete => {
                                write_frame(
                                    &mut writer,
                                    &json!({
                                        "jsonrpc": "2.0",
                                        "method": "session/update",
                                        "params": {
                                            "sessionId": "sess-1",
                                            "update": {
                                                "sessionUpdate": "agent_message_chunk",
                                                "content": {
                                                    "type": "text",
                                                    "text": "hi there",
                                                },
                                            },
                                        },
                                    }),
                                );
                                json!({"stopReason": "end_turn"})
                            },
                            PromptBehavior::AskPermission
                            | PromptBehavior::AskPermissionHeld => {
                                write_frame(
                                    &mut writer,
                                    &json!({
                                        "jsonrpc": "2.0",
                                        "id": 42,
                                        "method": "session/request_permission",
                                        "params": {
                                            "sessionId": "sess-1",
                                            "toolCall": {
                                                "toolCallId": "tc-1",
                                                "title": "Run ls",
                                            },
                                            "kind": "execute",
                                            "options": [
                                                {
                                                    "optionId": "allow",
                                                    "name": "Allow",
                                                    "kind": "allow_once",
                                                },
                                                {
                                                    "optionId": "deny",
                                                    "name": "Deny",
                                                    "kind": "reject_once",
                                                },
                                            ],
                                        },
                                    }),
                                );
                                // Park until the adapter answers, then
                                // record the answer and finish the turn.
                                // Reads time out in slices (release
                                // polling); retry until the answer lands.
                                let answer_line = loop {
                                    line.clear();
                                    match reader.read_line(&mut line) {
                                        Ok(0) => return,
                                        Ok(_) => break line.clone(),
                                        Err(error)
                                            if matches!(
                                                error.kind(),
                                                std::io::ErrorKind::WouldBlock
                                                    | std::io::ErrorKind::TimedOut
                                            ) =>
                                        {
                                            continue;
                                        },
                                        Err(_) => return,
                                    }
                                };
                                let answer: Value =
                                    serde_json::from_str(answer_line.trim())
                                        .unwrap_or(Value::Null);
                                seen_clone
                                    .lock()
                                    .expect("seen mutex")
                                    .push(answer);
                                if matches!(
                                    behavior,
                                    PromptBehavior::AskPermissionHeld
                                ) {
                                    // Hold the turn open: the test
                                    // asserts no completion/persist
                                    // signal exists in this window.
                                    let _ = release_rx.recv();
                                }
                                json!({"stopReason": "end_turn"})
                            },
                            PromptBehavior::DoublePermission => {
                                for permission_id in [42_u64, 43] {
                                    write_frame(
                                        &mut writer,
                                        &json!({
                                            "jsonrpc": "2.0",
                                            "id": permission_id,
                                            "method": "session/request_permission",
                                            "params": {
                                                "sessionId": "sess-1",
                                                "toolCall": {
                                                    "toolCallId": "tc-1",
                                                    "title": "Run ls",
                                                },
                                                "kind": "execute",
                                                "options": [{
                                                    "optionId": "allow",
                                                    "name": "Allow",
                                                    "kind": "allow_once",
                                                }],
                                            },
                                        }),
                                    );
                                    let answer_line = loop {
                                        line.clear();
                                        match reader.read_line(&mut line) {
                                            Ok(0) => return,
                                            Ok(_) => break line.clone(),
                                            Err(error)
                                                if matches!(
                                                    error.kind(),
                                                    std::io::ErrorKind::WouldBlock
                                                        | std::io::ErrorKind::TimedOut
                                                ) =>
                                            {
                                                continue;
                                            },
                                            Err(_) => return,
                                        }
                                    };
                                    let answer: Value = serde_json::from_str(
                                        answer_line.trim(),
                                    )
                                    .unwrap_or(Value::Null);
                                    seen_clone
                                        .lock()
                                        .expect("seen mutex")
                                        .push(answer);
                                }
                                json!({"stopReason": "end_turn"})
                            },
                            PromptBehavior::DieAfterPrompt => {
                                // Consumed the prompt; vanish without a
                                // response (thread exit drops the sockets).
                                return;
                            },
                            PromptBehavior::LatePermission => {
                                // Turn completes first; the stray permission
                                // follows the result (sent post-write below).
                                late_permission = true;
                                json!({"stopReason": "end_turn"})
                            },
                        }
                    },
                    other if !other.is_empty() => json!({}),
                    _ => continue,
                };
                write_frame(
                    &mut writer,
                    &json!({"jsonrpc": "2.0", "id": id, "result": result}),
                );
                if late_permission {
                    late_permission = false;
                    write_frame(
                        &mut writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": 99,
                            "method": "session/request_permission",
                            "params": {
                                "sessionId": "sess-1",
                                "toolCall": {
                                    "toolCallId": "tc-late",
                                    "title": "Late tool",
                                },
                                "kind": "execute",
                                "options": [{
                                    "optionId": "allow",
                                    "name": "Allow",
                                    "kind": "allow_once",
                                }],
                            },
                        }),
                    );
                    let answer_line = loop {
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) => return,
                            Ok(_) => break line.clone(),
                            Err(error)
                                if matches!(
                                    error.kind(),
                                    std::io::ErrorKind::WouldBlock
                                        | std::io::ErrorKind::TimedOut
                                ) =>
                            {
                                continue;
                            },
                            Err(_) => return,
                        }
                    };
                    let answer: Value =
                        serde_json::from_str(answer_line.trim())
                            .unwrap_or(Value::Null);
                    seen_clone.lock().expect("seen mutex").push(answer);
                }
                if method == "session/prompt"
                    && !matches!(behavior, PromptBehavior::LatePermission)
                {
                    // Script done: park holding the sockets until the
                    // test releases us (mirrors a live agent idling).
                    let _ = release_rx.recv();
                    break;
                }
            }
        });
        Self {
            seen,
            release: Some(release_tx),
            handle: Some(handle),
        }
    }

    fn seen(&self) -> Vec<Value> {
        self.seen.lock().expect("seen mutex").clone()
    }

    fn join(&mut self) {
        self.release.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn write_frame(writer: &mut UnixStream, frame: &Value) {
    let mut line = serde_json::to_string(frame).expect("frame serializes");
    line.push('\n');
    writer.write_all(line.as_bytes()).expect("fake write");
    writer.flush().expect("fake flush");
}

fn backend_with_fake(
    behavior: PromptBehavior,
) -> (Arc<AcpBackend>, FakeAgent) {
    let (pipe_to_agent_r, pipe_to_agent_w) =
        UnixStream::pair().expect("unix stream pair");
    let (agent_to_pipe_r, agent_to_pipe_w) =
        UnixStream::pair().expect("unix stream pair");
    let (pipe, events) = AgentPipe::with_io(
        Box::new(pipe_to_agent_w),
        Box::new(BufReader::new(agent_to_pipe_r)),
        None,
    );
    let agent = FakeAgent::start(
        BufReader::new(pipe_to_agent_r),
        agent_to_pipe_w,
        behavior,
    );
    let backend = AcpBackend::assemble(
        pipe,
        events,
        "sess-1".to_string(),
        "alpha".to_string(),
    );
    (backend, agent)
}

fn member(text: &str) -> SubmitMember {
    SubmitMember {
        message_id: "m-1".to_string(),
        content_type: "default".to_string(),
        payload: text.as_bytes().to_vec(),
    }
}

/// Happy turn: framed write acks Submitted, completion classifies,
/// look renders the prompt-path user entry and the agent chunk.
#[test]
fn happy_submit_acks_and_look_renders_entries() {
    let (backend, mut agent) = backend_with_fake(PromptBehavior::Complete);
    let turn = backend.submit("corr-1", &[member("hello agent")]);
    assert_eq!(turn.ack, OutcomeLiteral::Submitted);
    assert!(turn.choice.is_none());
    let deadline = Instant::now() + Duration::from_secs(5);
    let entries = loop {
        match backend.poll_snapshot("alpha", 0, 0) {
            SnapshotPoll::Available(entries) if entries.len() >= 2 => {
                break entries;
            },
            other => {
                assert!(
                    Instant::now() < deadline,
                    "snapshot never materialized: {other:?}"
                );
                thread::sleep(Duration::from_millis(10));
            },
        }
    };
    assert_eq!(entries[0].kind, "user");
    assert_eq!(entries[0].text, "hello agent");
    assert_eq!(entries[1].kind, "agent");
    assert_eq!(entries[1].text, "hi there");
    // Unbound target never renders fresh.
    assert!(matches!(
        backend.poll_snapshot("other", 0, 0),
        SnapshotPoll::Unavailable { .. }
    ));
    agent.join();
    assert!(backend.teardown());
}

/// Permission pre-empts completion: the spec crosses, the recorded
/// outcome answers the agent, and the turn then completes.
#[test]
fn permission_raises_choice_and_outcome_answers_agent() {
    let (backend, mut agent) =
        backend_with_fake(PromptBehavior::AskPermission);
    let turn = backend.submit("corr-1", &[member("run ls please")]);
    assert_eq!(turn.ack, OutcomeLiteral::Submitted);
    let spec = turn.choice.expect("permission raises a choice");
    assert_eq!(spec.title, "Run ls");
    assert_eq!(spec.species, "execute");
    assert_eq!(spec.options.len(), 2);
    assert_eq!(spec.options[0].option_id, "allow");
    backend.choice_resolved(&ChoiceResolution::Chosen {
        option_id: "allow".to_string(),
        decided_by: "op-9".to_string(),
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let answer = loop {
        let found = agent
            .seen()
            .into_iter()
            .find(|frame| frame.get("id") == Some(&json!(42)));
        if let Some(answer) = found {
            break answer;
        }
        assert!(
            Instant::now() < deadline,
            "agent never received the permission answer: {:?}",
            agent.seen()
        );
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(
        answer["result"]["outcome"],
        json!({"outcome": "selected", "optionId": "allow"})
    );
    agent.join();
    assert!(backend.teardown());
}

/// A cancelled outcome answers the agent with the cancelled shape.
#[test]
fn cancelled_outcome_answers_cancelled() {
    let (backend, mut agent) =
        backend_with_fake(PromptBehavior::AskPermission);
    let turn = backend.submit("corr-1", &[member("run ls please")]);
    assert!(turn.choice.is_some());
    backend.choice_resolved(&ChoiceResolution::Cancelled {
        decided_by: None,
        reason_code: "relay.shutdown".to_string(),
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let answer = loop {
        let found = agent
            .seen()
            .into_iter()
            .find(|frame| frame.get("id") == Some(&json!(42)));
        if let Some(answer) = found {
            break answer;
        }
        assert!(Instant::now() < deadline, "answer never landed");
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(answer["result"]["outcome"], json!({"outcome": "cancelled"}));
    agent.join();
    assert!(backend.teardown());
}

/// After teardown the backend refuses submits as no-effect.
#[test]
fn torn_down_backend_refuses_submit() {
    let (backend, mut agent) = backend_with_fake(PromptBehavior::Complete);
    agent.join();
    assert!(backend.teardown());
    let turn = backend.submit("corr-1", &[member("hello")]);
    assert_eq!(turn.ack, OutcomeLiteral::TransportUnavailable);
    assert!(turn.choice.is_none());
}

/// Held completion: no persist signal exists while the agent turn
/// is still open after the choice answer; completion queues it.
#[test]
fn held_completion_queues_persist_only_on_completion() {
    let (backend, mut agent) =
        backend_with_fake(PromptBehavior::AskPermissionHeld);
    let turn = backend.submit("corr-held", &[member("run ls please")]);
    assert_eq!(turn.ack, OutcomeLiteral::Submitted);
    assert!(turn.choice.is_some());
    assert!(
        !backend.persist_on_ack("corr-held"),
        "ACP markers are completion-driven, never ack-driven"
    );
    backend.choice_resolved(&ChoiceResolution::Chosen {
        option_id: "allow".to_string(),
        decided_by: "op-9".to_string(),
    });
    // The agent holds its completion: no completed-turn signal yet.
    thread::sleep(Duration::from_millis(200));
    assert!(
        backend.take_completed_turns().is_empty(),
        "persist must not precede genuine completion"
    );
    // A busy submit during the held turn refuses and marks nothing.
    let busy = backend.submit("corr-busy", &[member("second")]);
    assert_eq!(busy.ack, OutcomeLiteral::RefusedBusy);
    assert!(busy.choice.is_none());
    agent.join();
    // Release lets the stub complete the turn; the watcher queues it.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let done = backend.take_completed_turns();
        if done == vec!["corr-held".to_string()] {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "completion never queued: {done:?}"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert!(backend.teardown());
}

/// Second permission in one turn: answered cancelled locally, never
/// adopted as another choice.
#[test]
fn second_permission_answered_cancelled() {
    let (backend, mut agent) =
        backend_with_fake(PromptBehavior::DoublePermission);
    let turn = backend.submit("corr-1", &[member("run ls please")]);
    assert!(turn.choice.is_some());
    backend.choice_resolved(&ChoiceResolution::Chosen {
        option_id: "allow".to_string(),
        decided_by: "op-9".to_string(),
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let answers: Vec<Value> = loop {
        let found: Vec<Value> = agent
            .seen()
            .into_iter()
            .filter(|frame| frame.get("method").is_none())
            .collect();
        if found.len() >= 2 {
            break found;
        }
        assert!(
            Instant::now() < deadline,
            "second permission never answered: {:?}",
            agent.seen()
        );
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(answers[0]["id"], 42);
    assert_eq!(
        answers[0]["result"]["outcome"]["outcome"], "selected",
        "first permission takes the relay outcome"
    );
    assert_eq!(answers[1]["id"], 43);
    assert_eq!(
        answers[1]["result"]["outcome"],
        json!({"outcome": "cancelled"}),
        "second permission is gate-dropped locally"
    );
    agent.join();
    assert!(backend.teardown());
}

/// Late permission after classification: answered cancelled, and a
/// later submit never adopts it.
#[test]
fn late_permission_cancelled_and_never_adopted() {
    let (backend, mut agent) =
        backend_with_fake(PromptBehavior::LatePermission);
    let first = backend.submit("corr-1", &[member("one")]);
    assert_eq!(first.ack, OutcomeLiteral::Submitted);
    assert!(first.choice.is_none());
    // The stray permission (id 99) is answered cancelled locally.
    let deadline = Instant::now() + Duration::from_secs(5);
    let answer = loop {
        let found = agent
            .seen()
            .into_iter()
            .find(|frame| frame.get("id") == Some(&json!(99)));
        if let Some(answer) = found {
            break answer;
        }
        assert!(
            Instant::now() < deadline,
            "late permission never answered: {:?}",
            agent.seen()
        );
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(answer["result"]["outcome"], json!({"outcome": "cancelled"}));
    // Next submit runs its own turn; the stray never becomes its choice.
    let second = backend.submit("corr-2", &[member("two")]);
    assert_eq!(second.ack, OutcomeLiteral::Submitted);
    assert!(
        second.choice.is_none(),
        "late permission must not attach to the next submit"
    );
    agent.join();
    assert!(backend.teardown());
}

/// Abrupt agent exit after consuming the prompt: classification
/// settles on the disconnect signal immediately (write evidence
/// retained), never on the full signal bound, and no persist marks.
#[test]
fn agent_death_settles_submit_promptly() {
    let (backend, mut agent) =
        backend_with_fake(PromptBehavior::DieAfterPrompt);
    let started = Instant::now();
    let turn = backend.submit("corr-die", &[member("hello agent")]);
    assert_eq!(turn.ack, OutcomeLiteral::Submitted);
    assert!(turn.choice.is_none());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "disconnect must settle promptly, took {:?}",
        started.elapsed()
    );
    thread::sleep(Duration::from_millis(200));
    assert!(
        backend.take_completed_turns().is_empty(),
        "a disconnected turn never completed"
    );
    assert_eq!(
        backend.take_dead_turns(),
        vec!["corr-die".to_string()],
        "disconnect reports definitive non-completion"
    );
    agent.join();
    assert!(backend.teardown());
}
