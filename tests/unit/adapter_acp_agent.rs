use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};

use serde_json::{Value, json};

use agentmux::adapter_acp::{
    agent::{AgentEvent, AgentPipe},
    bootstrap::{
        BOOTSTRAP_REQUEST_TIMEOUT, BootstrapError, CODE_MISSING_CAPABILITY,
        SessionSelect, bootstrap_session,
    },
};

/// One scripted agent reply, matched by method name.
struct ScriptedReply {
    method: &'static str,
    result: Value,
}

/// A fake ACP agent: reads framed requests off its socket, answers
/// from the script, records seen methods, then exits (closing the
/// sockets so the pipe's reader observes EOF).
struct FakeAgent {
    seen: Arc<Mutex<Vec<String>>>,
    release: Option<mpsc::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl FakeAgent {
    fn start(
        mut reader: BufReader<UnixStream>,
        mut writer: UnixStream,
        script: Vec<ScriptedReply>,
        prologue: Vec<Value>,
    ) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen);
        let mut script: VecDeque<ScriptedReply> = script.into_iter().collect();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let handle = thread::spawn(move || {
            for frame in prologue {
                let mut line = serde_json::to_string(&frame)
                    .expect("prologue serializes");
                line.push('\n');
                if writer.write_all(line.as_bytes()).is_err() {
                    return;
                }
            }
            let _ = writer.flush();
            let mut line = String::new();
            loop {
                if script.is_empty() {
                    // Script exhausted: park until the test releases
                    // us rather than exiting mid-conversation. A
                    // parked agent holding its sockets open is exactly
                    // the silence the timeout path must survive.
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
                seen_clone.lock().expect("seen mutex").push(method.clone());
                let Some(reply) = script.pop_front() else {
                    continue;
                };
                assert_eq!(
                    reply.method, method,
                    "script order diverged from agent traffic"
                );
                let response = json!({
                    "jsonrpc": "2.0",
                    "id": request.get("id").cloned().unwrap_or(Value::Null),
                    "result": reply.result,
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
        // Release first: a fake parked past its script holds the
        // sockets the pipe's reader is parked on, so joining before
        // releasing deadlocks both sides.
        self.release.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn full_capabilities() -> Value {
    json!({
        "agentCapabilities": {
            "loadSession": true,
            "promptSession": true,
        },
    })
}

/// Builds a pipe around a socket pair with the fake agent on the far
/// side. The fake parks once its script is exhausted; every test joins
/// it (releasing first) before dropping the pipe.
fn piped(
    script: Vec<ScriptedReply>,
    prologue: Vec<Value>,
) -> (AgentPipe, std::sync::mpsc::Receiver<AgentEvent>, FakeAgent) {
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
        script,
        prologue,
    );
    (pipe, events, agent)
}

/// A numbered request round-trips through the real framing.
#[test]
fn request_round_trips_through_framing() {
    let (pipe, _events, mut agent) = piped(
        vec![ScriptedReply {
            method: "initialize",
            result: full_capabilities(),
        }],
        vec![],
    );
    let result = pipe
        .request("initialize", json!({}), Duration::from_secs(5))
        .expect("initialize answers");
    assert_eq!(result, full_capabilities());
    agent.join();
}

/// Agent notifications surface as events with id and params.
#[test]
fn permission_and_update_surface_as_events() {
    let (pipe, events, mut agent) = piped(
        vec![ScriptedReply {
            method: "initialize",
            result: full_capabilities(),
        }],
        vec![
            json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {"sessionUpdate": "chunk"},
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "session/request_permission",
                "params": {"optionId": "o-1"},
            }),
        ],
    );
    let _ = pipe
        .request("initialize", json!({}), Duration::from_secs(5))
        .expect("initialize answers");
    let first = events
        .recv_timeout(Duration::from_secs(5))
        .expect("update arrives");
    assert!(matches!(first, AgentEvent::Update(_)));
    let second = events
        .recv_timeout(Duration::from_secs(5))
        .expect("permission arrives");
    match second {
        AgentEvent::Permission { id, params } => {
            assert_eq!(id, 7);
            assert_eq!(params, json!({"optionId": "o-1"}));
        },
        other => panic!("expected permission, got {other:?}"),
    }
    agent.join();
}

/// A silent agent resolves to a timeout, not a hang.
#[test]
fn silent_agent_times_out() {
    let (pipe, _events, mut agent) = piped(vec![], vec![]);
    let error = pipe
        .request("initialize", json!({}), Duration::from_millis(100))
        .expect_err("silence must time out");
    assert!(matches!(
        error,
        agentmux::adapter_acp::agent::AgentRequestError::Timeout(_)
    ));
    agent.join();
}

/// Configured id wins over hydrated id wins over new.
#[test]
fn session_select_prefers_configured_then_hydrated() {
    for (select, expected_method, expected_session) in [
        (
            SessionSelect {
                configured_session_id: Some("cfg".to_string()),
                hydrated_session_id: Some("hyd".to_string()),
            },
            "session/load",
            "cfg",
        ),
        (
            SessionSelect {
                configured_session_id: None,
                hydrated_session_id: Some("hyd".to_string()),
            },
            "session/load",
            "hyd",
        ),
    ] {
        let (pipe, _events, mut agent) = piped(
            vec![
                ScriptedReply {
                    method: "initialize",
                    result: full_capabilities(),
                },
                ScriptedReply {
                    method: "session/load",
                    result: json!({}),
                },
            ],
            vec![],
        );
        // Drive the real bootstrap over the pipe: selection order,
        // capability gates, and error codes are the bootstrap's own,
        // exercised here without spawning.
        let session_id =
            agentmux::adapter_acp::bootstrap::bootstrap_over_pipe(
                &pipe,
                std::path::Path::new("/tmp"),
                &select,
                Duration::from_secs(5),
            )
            .expect("bootstrap selects");
        let seen = agent.seen();
        assert_eq!(seen, vec!["initialize", expected_method]);
        assert_eq!(session_id, expected_session);
        agent.join();
    }
}

/// A fresh target with no ids creates a new session.
#[test]
fn session_select_creates_new_without_ids() {
    let (pipe, _events, mut agent) = piped(
        vec![
            ScriptedReply {
                method: "initialize",
                result: full_capabilities(),
            },
            ScriptedReply {
                method: "session/new",
                result: json!({"sessionId": "sess-new"}),
            },
        ],
        vec![],
    );
    let session_id = agentmux::adapter_acp::bootstrap::bootstrap_over_pipe(
        &pipe,
        std::path::Path::new("/tmp"),
        &SessionSelect {
            configured_session_id: None,
            hydrated_session_id: None,
        },
        Duration::from_secs(5),
    )
    .expect("bootstrap creates");
    assert_eq!(session_id, "sess-new");
    assert_eq!(agent.seen(), vec!["initialize", "session/new"]);
    agent.join();
}

/// A load the agent cannot honor is a permanent capability gap.
#[test]
fn load_without_capability_is_permanent() {
    let (pipe, _events, mut agent) = piped(
        vec![ScriptedReply {
            method: "initialize",
            result: json!({
                "agentCapabilities": {
                    "loadSession": false,
                    "promptSession": true,
                },
            }),
        }],
        vec![],
    );
    let error = agentmux::adapter_acp::bootstrap::bootstrap_over_pipe(
        &pipe,
        std::path::Path::new("/tmp"),
        &SessionSelect {
            configured_session_id: Some("cfg".to_string()),
            hydrated_session_id: None,
        },
        Duration::from_secs(5),
    )
    .expect_err("load without capability must fail");
    assert_eq!(error.code, CODE_MISSING_CAPABILITY);
    assert!(error.is_permanent());
    agent.join();
}

/// A failing load reports the load code, not a generic failure.
#[test]
fn bootstrap_reports_permanent_capability_gap() {
    let error = BootstrapError {
        code: CODE_MISSING_CAPABILITY.to_string(),
        reason: "x".to_string(),
    };
    assert!(error.is_permanent());
    let transient = BootstrapError {
        code: "runtime_startup_failed".to_string(),
        reason: "x".to_string(),
    };
    assert!(!transient.is_permanent());
}

/// A missing binary is permanent; the same command reproduces it.
#[test]
fn missing_agent_binary_is_permanent() {
    use agentmux::adapter_acp::agent::AgentLaunch;
    use std::path::PathBuf;
    let launch = AgentLaunch {
        command_template: "/nonexistent-bin-xyz/agent".to_string(),
        working_directory: PathBuf::from("/tmp"),
        environment: vec![],
        retry_on_text_busy: false,
    };
    let error = match bootstrap_session(
        &launch,
        &SessionSelect {
            configured_session_id: None,
            hydrated_session_id: None,
        },
        Duration::from_secs(5),
    ) {
        Ok(_) => panic!("missing binary must fail bootstrap"),
        Err(error) => error,
    };
    assert!(error.is_permanent(), "unexpected code {}", error.code);
}

/// The bootstrap timeout constant matches the frozen ACP default.
#[test]
fn bootstrap_timeout_is_thirty_seconds() {
    assert_eq!(BOOTSTRAP_REQUEST_TIMEOUT, Duration::from_secs(30),);
}

/// A chatty-but-valid child must not park bootstrap: stderr drains
/// from the spawn instant, so 256 KiB of pre-exec noise cannot fill
/// the pipe and deadlock `initialize`.
#[test]
fn chatty_child_bootstraps_without_deadlock() {
    use agentmux::adapter_acp::backend::AcpBackend;
    use std::path::PathBuf;
    let dir = tempfile::tempdir().expect("tempdir");
    let wrapper = dir.path().join("chatty-wrapper.py");
    let stub = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/adapter/agent-stub.py"
    );
    let wrapper_text = [
        "#!/usr/bin/env python3",
        "import os, sys",
        "chunk = 'x' * 65536 + '\\n'",
        "for _ in range(4):",
        "    sys.stderr.write(chunk)",
        "    sys.stderr.flush()",
        &format!("os.execvp('python3', ['python3', '{stub}'])"),
    ]
    .join("\n");
    std::fs::write(&wrapper, wrapper_text).expect("wrapper writes");
    let launch = agentmux::adapter_acp::agent::AgentLaunch {
        command_template: format!("python3 {}", wrapper.display()),
        working_directory: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        environment: vec![],
        retry_on_text_busy: false,
    };
    let backend = AcpBackend::spawn(
        "alpha".to_string(),
        launch,
        SessionSelect {
            configured_session_id: None,
            hydrated_session_id: None,
        },
        Duration::from_secs(15),
    );
    backend.bootstrap().expect("chatty child bootstraps");
    assert_eq!(backend.session_id().as_deref(), Some("stub-session"));
    assert!(backend.teardown());
}
