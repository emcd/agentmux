//! Live ACP adapter wire test: the real binary against a supervisor
//! double and the scripted stub agent — handshake, permission
//! choice round trip, and proof the agent itself received the
//! recorded outcome (record-before-respond across the engine seam).

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

struct Double {
    child: Child,
    stdin: Option<std::process::ChildStdin>,
    frames: mpsc::Receiver<Value>,
}

impl Double {
    fn spawn(record_path: &std::path::Path) -> Self {
        Self::spawn_scenario(record_path, "permission")
    }

    fn spawn_scenario(record_path: &std::path::Path, scenario: &str) -> Self {
        let binary = env!("CARGO_BIN_EXE_agentmux-adapter-acp");
        let mut child = Command::new(binary)
            .args([
                "--target",
                "seat-1",
                "--agent-command",
                "python3 tests/fixtures/adapter/agent-stub.py",
                "--agent-cwd",
                ".",
                "--agent-env",
                &format!("ACP_STUB_SCENARIO={scenario}"),
                "--executable",
                binary,
            ])
            .env("ACP_STUB_RECORD", record_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn live ACP adapter");
        let stdin = child.stdin.take().expect("adapter stdin");
        let stdout = child.stdout.take().expect("adapter stdout");
        let (frames_tx, frames_rx) = mpsc::channel::<Value>();
        std::thread::Builder::new()
            .name("adapter-acp-test-forwarder".to_string())
            .spawn(move || {
                for line in
                    BufReader::new(stdout).lines().map_while(Result::ok)
                {
                    if let Ok(frame) = serde_json::from_str::<Value>(&line)
                        && frames_tx.send(frame).is_err()
                    {
                        break;
                    }
                }
            })
            .expect("spawn forwarder");
        Self {
            child,
            stdin: Some(stdin),
            frames: frames_rx,
        }
    }

    fn send(&mut self, frame: Value) {
        let mut line = serde_json::to_string(&frame).expect("serializes");
        line.push('\n');
        self.stdin
            .as_mut()
            .expect("stdin open")
            .write_all(line.as_bytes())
            .expect("write to adapter");
    }

    fn next(&self, what: &str) -> Value {
        self.frames
            .recv_timeout(Duration::from_secs(15))
            .unwrap_or_else(|_| panic!("timed out awaiting {what}"))
    }

    fn close_and_wait(&mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    assert!(status.success(), "adapter exit: {status}");
                    return;
                },
                Ok(None) => {
                    assert!(
                        Instant::now() < deadline,
                        "adapter never exited after stdin close"
                    );
                    std::thread::sleep(Duration::from_millis(25));
                },
                Err(error) => panic!("wait failed: {error}"),
            }
        }
    }
}

fn common(generation: u64) -> Value {
    json!({
        "protocol_major": 2,
        "protocol_minor": 0,
        "runtime_instance": "test-instance-1",
        "target_session": "seat-1",
        "adapter_generation": generation,
    })
}

/// Full permission round trip: wire choice out, agent answer proven.
#[test]
fn live_acp_permission_round_trip_answers_agent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let record = dir.path().join("agent-answers.jsonl");
    let mut double = Double::spawn(&record);

    let hello = double.next("hello");
    assert_eq!(hello["method"], "adapter.handshakeHello");
    assert_eq!(hello["params"]["target_session"], "seat-1");
    assert_eq!(
        hello["params"]["latency_declarations"]["default"], 120000,
        "ACP declarations must cover the turn-signal bound"
    );
    let hello_id = hello["id"].clone();
    double.send(json!({
        "jsonrpc": "2.0",
        "id": hello_id,
        "result": {
            "runtime_instance": "test-instance-1",
            "adapter_generation": 7,
            "selected_major": 2,
            "selected_minor": 0,
            "negotiated_limits": {
                "max_frame_bytes": 1048576,
                "queue_tx_bytes": 16777216,
                "queue_rx_bytes": 16777216,
                "max_control_pending": 32,
                "max_events_per_second": 100,
                "window_seconds": 1,
                "max_submits_in_flight": 64,
                "max_choices_in_flight": 16,
                "max_looks_in_flight": 8,
                "drain_wait_ms": 250,
            },
            "snapshot_b64": "",
        },
    }));

    let mut submit_params = common(7);
    submit_params["correlation_id"] = json!("c-1");
    submit_params["members"] = json!([{
        "message_id": "m-c-1",
        "target_session": "seat-1",
        "adapter_generation": 7,
        "content_type": "default",
        "payload_b64": STANDARD.encode(b"run ls please"),
    }]);
    double.send(json!({
        "jsonrpc": "2.0",
        "id": "11",
        "method": "adapter.submit",
        "params": submit_params,
    }));

    let choice = double.next("requestChoice");
    assert_eq!(choice["method"], "adapter.requestChoice");
    assert_eq!(choice["params"]["title"], "Run ls");
    assert_eq!(choice["params"]["species"], "execute");
    assert!(
        choice["params"].get("acp_request_id").is_none(),
        "native ACP ids never route on the wire: {choice}"
    );
    let choice_id = choice["id"].clone();
    let choice_correlation = choice["params"]["correlation_id"].clone();
    double.send(json!({
        "jsonrpc": "2.0",
        "id": choice_id,
        "result": {
            "correlation_id": choice_correlation,
            "outcome": {
                "chosen": {"option_id": "allow", "decided_by": "op-9"},
            },
        },
    }));

    let ack = double.next("submit ack");
    assert_eq!(ack["id"], "11");
    assert_eq!(ack["result"]["outcome"], "Submitted");

    let persist = double.next("persistState");
    assert_eq!(persist["method"], "adapter.persistState");
    double.send(json!({
        "jsonrpc": "2.0",
        "id": persist["id"].clone(),
        "result": {
            "correlation_id": persist["params"]["correlation_id"].clone(),
            "persisted": true,
        },
    }));

    // The agent answer lands on the stub's stdin asynchronously:
    // poll the record until the stub has flushed it (bounded, loud
    // on expiry) BEFORE closing the adapter stdin — teardown kills
    // the stub, so reading only after exit races its final write.
    let answer = {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(recorded) = std::fs::read_to_string(&record)
                && let Ok(answer) =
                    serde_json::from_str::<Value>(recorded.trim())
            {
                break answer;
            }
            assert!(
                Instant::now() < deadline,
                "stub never recorded the permission answer"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    };

    double.close_and_wait();

    assert_eq!(answer["id"], 42);
    assert_eq!(
        answer["result"]["outcome"],
        json!({"outcome": "selected", "optionId": "allow"})
    );
}

fn supervisor_binary() -> String {
    let mut path = std::env::current_exe().expect("test executable path");
    path.pop();
    if path.file_name().and_then(|name| name.to_str()) == Some("deps") {
        path.pop();
    }
    path.join("agentmux-adapter-acp")
        .to_string_lossy()
        .into_owned()
}

fn supervisor_config(
    agent_command: &str,
) -> agentmux::relay::AdapterSupervisorConfig {
    let mut config = agentmux::relay::AdapterSupervisorConfig::minimal(
        supervisor_binary(),
        "seat-1",
    );
    config.args = vec![
        "--agent-command".to_string(),
        agent_command.to_string(),
        "--agent-cwd".to_string(),
        ".".to_string(),
    ];
    config
}

/// Task 1.2 receipt: the production supervisor spawns, binds, and
/// retires the real ACP binary against the stub agent.
#[test]
fn live_acp_binds_and_retires_through_real_supervisor() {
    let supervisor = agentmux::relay::Supervisor::new(supervisor_config(
        "python3 tests/fixtures/adapter/agent-stub.py",
    ))
    .expect("config validates");
    let bound = match supervisor.launch_and_bind() {
        Ok(bound) => bound,
        Err(other) => panic!("live ACP adapter must bind: {other:?}"),
    };
    assert_eq!(bound.generation(), 1);
    assert_eq!(bound.target(), "seat-1");
    match supervisor.retire(&bound, Duration::from_secs(15)) {
        Ok(retired) => {
            assert!(
                matches!(
                    retired.verdict(),
                    agentmux::relay::FenceVerdict::Positive
                ),
                "terminated child observes cessation"
            );
        },
        Err(other) => panic!("retire must succeed: {other:?}"),
    }
}

/// A missing agent binary refuses the bind before any wire traffic:
/// the child exits pre-hello and the supervisor reports the loss
/// (typed-code carriage across bind is the named follow-on).
#[test]
fn live_acp_missing_agent_refuses_bind() {
    let supervisor = agentmux::relay::Supervisor::new(supervisor_config(
        "/nonexistent-agent-xyz-binary",
    ))
    .expect("config validates");
    match supervisor.launch_and_bind() {
        Ok(_) => panic!("missing agent binary must not bind"),
        Err(agentmux::relay::BindRefusal::Lost(_)) => {},
        Err(other) => panic!("expected Lost refusal, got {other:?}"),
    }
}

fn hello_and_bind(double: &mut Double) {
    let hello = double.next("hello");
    assert_eq!(hello["method"], "adapter.handshakeHello");
    double.send(json!({
        "jsonrpc": "2.0",
        "id": hello["id"].clone(),
        "result": {
            "runtime_instance": "test-instance-1",
            "adapter_generation": 7,
            "selected_major": 2,
            "selected_minor": 0,
            "negotiated_limits": {
                "max_frame_bytes": 1048576,
                "queue_tx_bytes": 16777216,
                "queue_rx_bytes": 16777216,
                "max_control_pending": 32,
                "max_events_per_second": 100,
                "window_seconds": 1,
                "max_submits_in_flight": 64,
                "max_choices_in_flight": 16,
                "max_looks_in_flight": 8,
                "drain_wait_ms": 250,
            },
            "snapshot_b64": "",
        },
    }));
}

/// Fast completion racing independent relay traffic: the persist
/// marker must never precede its submit ack on the wire.
#[test]
fn persist_never_precedes_ack_under_ping_traffic() {
    let dir = tempfile::tempdir().expect("tempdir");
    let record = dir.path().join("agent-answers.jsonl");
    let mut double = Double::spawn_scenario(&record, "complete");
    hello_and_bind(&mut double);
    let mut submit_params = common(7);
    submit_params["correlation_id"] = json!("c-1");
    submit_params["members"] = json!([{
        "message_id": "m-c-1",
        "target_session": "seat-1",
        "adapter_generation": 7,
        "content_type": "default",
        "payload_b64": STANDARD.encode(b"hello agent"),
    }]);
    double.send(json!({
        "jsonrpc": "2.0",
        "id": "11",
        "method": "adapter.submit",
        "params": submit_params,
    }));
    for ping in ["21", "22", "23"] {
        let mut params = common(7);
        params["correlation_id"] = json!(format!("ping-{ping}"));
        double.send(json!({
            "jsonrpc": "2.0",
            "id": ping,
            "method": "relay.ping",
            "params": params,
        }));
    }
    let mut ack_at: Option<usize> = None;
    let mut persist_at: Option<usize> = None;
    let mut persist_frame = Value::Null;
    for index in 0..12 {
        let frame = double.next("ack/persist frame");
        if frame.get("id") == Some(&json!("11")) && ack_at.is_none() {
            ack_at = Some(index);
        }
        if frame.get("method") == Some(&json!("adapter.persistState")) {
            persist_at = Some(index);
            persist_frame = frame;
            break;
        }
    }
    let ack_at = ack_at.expect("submit ack arrived");
    let persist_at = persist_at.expect("persist marker arrived");
    assert!(
        ack_at < persist_at,
        "persist marker (#{persist_at}) preceded its ack (#{ack_at})"
    );
    double.send(json!({
        "jsonrpc": "2.0",
        "id": persist_frame["id"].clone(),
        "result": {
            "correlation_id": persist_frame["params"]["correlation_id"].clone(),
            "persisted": true,
        },
    }));
    double.close_and_wait();
}

/// SIGTERM during a held initialize: teardown reaches the agent
/// child through independent kill authority and cessation is
/// bounded by teardown, not by the 30s bootstrap timeout.
#[test]
fn term_during_held_initialize_kills_agent_promptly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pidfile = dir.path().join("stub.pid");
    let binary = env!("CARGO_BIN_EXE_agentmux-adapter-acp");
    let mut child = Command::new(binary)
        .args([
            "--target",
            "seat-1",
            "--agent-command",
            "python3 tests/fixtures/adapter/agent-stub.py",
            "--agent-cwd",
            ".",
            "--agent-env",
            "ACP_STUB_SCENARIO=hang-init",
            "--agent-env",
            &format!("ACP_STUB_PIDFILE={}", pidfile.display()),
            "--agent-bootstrap-timeout-ms",
            "30000",
            "--executable",
            binary,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn adapter with held initialize");
    // Wait until the stub is parked inside initialize.
    let deadline = Instant::now() + Duration::from_secs(10);
    let stub_pid: u32 = loop {
        if let Ok(text) = std::fs::read_to_string(&pidfile)
            && let Ok(pid) = text.trim().parse()
        {
            break pid;
        }
        assert!(Instant::now() < deadline, "stub never recorded its pid");
        std::thread::sleep(Duration::from_millis(25));
    };
    std::thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    let rc = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    assert_eq!(rc, 0, "SIGTERM delivery failed");
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                assert!(
                    started.elapsed() < Duration::from_secs(5),
                    "adapter exit outlived teardown bound (held by \
                     bootstrap timeout?)"
                );
                std::thread::sleep(Duration::from_millis(25));
            },
            Err(error) => panic!("wait failed: {error}"),
        }
    }
    // The agent child is gone independently of any protocol answer.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let rc = unsafe { libc::kill(stub_pid as libc::pid_t, 0) };
        if rc != 0
            && std::io::Error::last_os_error().raw_os_error()
                == Some(libc::ESRCH)
        {
            break;
        }
        if Instant::now() >= deadline {
            let _ =
                unsafe { libc::kill(stub_pid as libc::pid_t, libc::SIGKILL) };
            panic!("agent stub {stub_pid} survived adapter teardown");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn pid_gone(pid: u32) -> bool {
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc != 0
        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

fn wait_pid_gone(pid: u32, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if pid_gone(pid) {
            return;
        }
        if Instant::now() >= deadline {
            let _ = unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
            panic!("{what} (pid {pid}) never ceased");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Post-bind TERM with a stdout-inheriting helper alive: the
/// adapter terminates and reaps the agent, sweeps the helper
/// (which alone held the reader's pipe open), and exits — all
/// bounded, without releasing the fixture.
#[test]
fn term_after_bind_reaps_stdout_inheriting_helper() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pidfile = dir.path().join("stub.pid");
    let helper_pidfile = dir.path().join("helper.pid");
    let binary = env!("CARGO_BIN_EXE_agentmux-adapter-acp");
    let mut child = Command::new(binary)
        .args([
            "--target",
            "seat-1",
            "--agent-command",
            "python3 tests/fixtures/adapter/agent-stub.py",
            "--agent-cwd",
            ".",
            "--agent-env",
            "ACP_STUB_SCENARIO=spawn-helper",
            "--agent-env",
            &format!("ACP_STUB_PIDFILE={}", pidfile.display()),
            "--agent-env",
            &format!("ACP_STUB_HELPER_PIDFILE={}", helper_pidfile.display()),
            "--executable",
            binary,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn adapter");
    let mut stdin = child.stdin.take().expect("adapter stdin");
    let stdout = child.stdout.take().expect("adapter stdout");
    let (frames_tx, frames_rx) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(frame) = serde_json::from_str::<Value>(&line)
                && frames_tx.send(frame).is_err()
            {
                break;
            }
        }
    });
    let read_frame = |what: &str| {
        frames_rx
            .recv_timeout(Duration::from_secs(15))
            .unwrap_or_else(|_| panic!("timed out awaiting {what}"))
    };
    let hello = read_frame("hello");
    assert_eq!(hello["method"], "adapter.handshakeHello");
    let send = |stdin: &mut std::process::ChildStdin, frame: Value| {
        let mut line = serde_json::to_string(&frame).expect("serializes");
        line.push('\n');
        stdin.write_all(line.as_bytes()).expect("write to adapter");
    };
    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": hello["id"].clone(),
            "result": {
                "runtime_instance": "test-instance-1",
                "adapter_generation": 7,
                "selected_major": 2,
                "selected_minor": 0,
                "negotiated_limits": {
                    "max_frame_bytes": 1048576,
                    "queue_tx_bytes": 16777216,
                    "queue_rx_bytes": 16777216,
                    "max_control_pending": 32,
                    "max_events_per_second": 100,
                    "window_seconds": 1,
                    "max_submits_in_flight": 64,
                    "max_choices_in_flight": 16,
                    "max_looks_in_flight": 8,
                    "drain_wait_ms": 250,
                },
                "snapshot_b64": "",
            },
        }),
    );
    // Bind proof: ping answers.
    let mut ping_params = common(7);
    ping_params["correlation_id"] = json!("ping-1");
    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": "20",
            "method": "relay.ping",
            "params": ping_params,
        }),
    );
    assert_eq!(read_frame("ping proof")["id"], "20");
    let read_pid = |path: &std::path::Path, what: &str| -> u32 {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(text) = std::fs::read_to_string(path)
                && let Ok(pid) = text.trim().parse()
            {
                return pid;
            }
            assert!(Instant::now() < deadline, "{what} never recorded");
            std::thread::sleep(Duration::from_millis(25));
        }
    };
    let stub_pid = read_pid(&pidfile, "stub pid");
    let helper_pid = read_pid(&helper_pidfile, "helper pid");
    assert!(!pid_gone(helper_pid), "helper must be alive pre-TERM");
    let started = Instant::now();
    let rc = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    assert_eq!(rc, 0);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                assert!(
                    started.elapsed() < Duration::from_secs(10),
                    "adapter outlived bounded teardown with helper alive"
                );
                std::thread::sleep(Duration::from_millis(25));
            },
            Err(error) => panic!("wait failed: {error}"),
        }
    }
    wait_pid_gone(stub_pid, "agent stub");
    wait_pid_gone(helper_pid, "stdout-inheriting helper");
}
