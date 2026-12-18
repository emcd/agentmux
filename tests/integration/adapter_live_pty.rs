//! Live pty adapter wire test: the real binary against a
//! supervisor double — handshake, ping, terminated and
//! unterminated submits, live terminal look, clean EOF exit.
//!
//! No scripted fixture: the pty child runs the deterministic seed
//! script, and every assertion reads live terminal effects.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

/// Fixture liveness observed portably: a receipt pid the fixture
/// itself recorded in its private tempdir, probed with
/// kill(pid, 0). `Alive`/`Gone` are positive answers only;
/// anything else (missing receipt, unparseable, unexpected
/// errno) is `Unknown` and must never read as either — negative
/// cleanup checks wait for `Gone`, never for "not observed".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PidState {
    Alive,
    Gone,
    Unknown,
}

pub(crate) fn recorded_pid(pidfile: &std::path::Path) -> Option<u32> {
    std::fs::read_to_string(pidfile).ok()?.trim().parse().ok()
}

pub(crate) fn pid_state(pid: u32) -> PidState {
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return PidState::Alive;
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::ESRCH) => PidState::Gone,
        Some(libc::EPERM) => PidState::Alive,
        _ => PidState::Unknown,
    }
}

/// Waits for the fixture's receipt pid to exist and probe
/// `Alive` — the positive receipt every later negative check
/// is anchored on.
pub(crate) fn wait_pid_alive(
    pidfile: &std::path::Path,
    bound: Duration,
) -> u32 {
    let deadline = Instant::now() + bound;
    loop {
        if let Some(pid) = recorded_pid(pidfile)
            && pid_state(pid) == PidState::Alive
        {
            return pid;
        }
        assert!(
            Instant::now() < deadline,
            "fixture pid receipt never became alive at {}",
            pidfile.display()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Waits until the recorded pid probes `Gone`. `Unknown` never
/// passes: an unobservable pid is not a cleaned-up pid.
pub(crate) fn wait_pid_gone(pid: u32, bound: Duration, what: &str) {
    let deadline = Instant::now() + bound;
    loop {
        if pid_state(pid) == PidState::Gone {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{what} (pid {pid}) not gone within bound; state {:?}",
            pid_state(pid)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn binary() -> String {
    env!("CARGO_BIN_EXE_agentmux-adapter-pty").to_string()
}

pub(crate) struct Double {
    pub(crate) child: Child,
    stdin: Option<std::process::ChildStdin>,
    frames: mpsc::Receiver<Value>,
    /// Replies received while polling for a different id, kept in
    /// arrival order: async dispatch can answer busy for a later
    /// submit before the parked first submit resolves unknown, and
    /// discarding that earlier reply would lose it.
    pending: Vec<Value>,
}

impl Double {
    fn spawn() -> Self {
        let seed =
            std::fs::canonicalize("tests/fixtures/adapter/panes/seed-pty.sh")
                .expect("seed script exists");
        Self::spawn_with_initial(seed.to_str().expect("seed path is unicode"))
    }

    pub(crate) fn spawn_with_initial(initial_command: &str) -> Self {
        Self::spawn_with_initial_and_env(initial_command, &[])
    }

    pub(crate) fn spawn_with_initial_and_env(
        initial_command: &str,
        envs: &[(&str, &str)],
    ) -> Self {
        let binary = binary();
        let mut command = Command::new(&binary);
        for (key, value) in envs {
            command.env(key, value);
        }
        let mut child = command
            .args([
                "--target",
                "seat-1",
                "--initial-command",
                initial_command,
                "--directory",
                "/tmp",
                "--executable",
                binary.as_str(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn live tmux adapter");
        let stdin = child.stdin.take().expect("adapter stdin");
        let stdout = child.stdout.take().expect("adapter stdout");
        let (frames_tx, frames_rx) = mpsc::channel::<Value>();
        std::thread::Builder::new()
            .name("adapter-test-forwarder".to_string())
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
            pending: Vec::new(),
        }
    }

    pub(crate) fn send(&mut self, frame: &Value) {
        let line = serde_json::to_string(frame).expect("encode frame");
        let stdin = self.stdin.as_mut().expect("stdin open");
        stdin.write_all(line.as_bytes()).expect("write frame");
        stdin.write_all(b"\n").expect("write newline");
        stdin.flush().expect("flush frame");
    }

    /// Next frame of any kind, bounded: a silent adapter fails the
    /// wait instead of hanging the test. Buffered out-of-order
    /// replies (see `pending`) come first, in arrival order.
    pub(crate) fn next_frame(&mut self) -> Value {
        if !self.pending.is_empty() {
            return self.pending.remove(0);
        }
        match self.frames.recv_timeout(Duration::from_secs(15)) {
            Ok(frame) => frame,
            Err(_) => {
                match self.child.try_wait().expect("poll adapter child") {
                    Some(status) => {
                        panic!("adapter exited early: {status}")
                    },
                    None => panic!("timed out waiting for adapter frame"),
                }
            },
        }
    }

    /// The frame answering wire `id`, skipping unrelated traffic
    /// (lifecycle events, persist markers).
    fn expect_id(&mut self, id: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for reply id {id}"
            );
            let frame = self.next_frame();
            if frame.get("id").and_then(Value::as_str) == Some(id) {
                return frame;
            }
        }
    }

    /// Polls for `id` for at most `timeout`, buffering unrelated
    /// traffic for later polls (busy replies can land ahead of a
    /// parked submit's unknown). `None` on timeout (the
    /// assertable negative).
    pub(crate) fn poll_id(
        &mut self,
        id: &str,
        timeout: Duration,
    ) -> Option<Value> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(position) = self.pending.iter().position(|frame| {
                frame.get("id").and_then(Value::as_str) == Some(id)
            }) {
                return Some(self.pending.remove(position));
            }
            let remaining = deadline.checked_duration_since(Instant::now())?;
            match self.frames.recv_timeout(remaining) {
                Ok(frame) => {
                    if frame.get("id").and_then(Value::as_str) == Some(id) {
                        return Some(frame);
                    }
                    self.pending.push(frame);
                },
                Err(_) => return None,
            }
        }
    }

    pub(crate) fn hello_result(id: Value) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "runtime_instance": "ri-1",
                "adapter_generation": 1,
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
        })
    }

    pub(crate) fn close_input(&mut self) {
        self.stdin.take();
    }

    fn wait_exit(mut self) -> std::process::ExitStatus {
        self.close_input();
        self.child.wait().expect("reap adapter")
    }
}

pub(crate) fn submit_params(correlation: &str, raw: &[u8]) -> Value {
    json!({
        "protocol_major": 2,
        "protocol_minor": 0,
        "runtime_instance": "ri-1",
        "target_session": "seat-1",
        "adapter_generation": 1,
        "correlation_id": correlation,
        "members": [{
            "message_id": format!("m-{correlation}"),
            "target_session": "seat-1",
            "adapter_generation": 1,
            "content_type": "default",
            "payload_b64": STANDARD.encode(raw),
        }],
    })
}

fn entry_texts(result: &Value) -> Vec<String> {
    result
        .get("entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|entry| {
            entry
                .get("text_b64")
                .and_then(Value::as_str)
                .and_then(|text| STANDARD.decode(text).ok())
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_default()
        })
        .collect()
}

#[test]
fn live_pty_handshake_submit_look_eof() {
    let mut double = Double::spawn();
    // Adapter hello first.
    let hello = double.next_frame();
    assert_eq!(
        hello.get("method").and_then(Value::as_str),
        Some("adapter.handshakeHello")
    );
    let params = hello.get("params").expect("hello params");
    assert!(
        params.get("adapter_profile").is_none(),
        "the re-frozen hello carries no profile tag"
    );
    assert_eq!(
        params.get("target_session").and_then(Value::as_str),
        Some("seat-1")
    );
    assert_eq!(
        params
            .get("latency_declarations")
            .and_then(|declarations| declarations.get("default"))
            .and_then(Value::as_u64),
        Some(5000)
    );
    // Supervisor answers; adapter pongs ping.
    double.send(&Double::hello_result(
        hello.get("id").cloned().unwrap_or(Value::Null),
    ));
    double.send(&json!({
        "jsonrpc": "2.0",
        "id": "1",
        "method": "relay.ping",
        "params": {
            "protocol_major": 2,
            "protocol_minor": 0,
            "runtime_instance": "ri-1",
            "target_session": "seat-1",
            "adapter_generation": 1,
        },
    }));
    let pong = double.expect_id("1");
    assert_eq!(pong.get("result"), Some(&json!({})));
    // Terminated submit reports Submitted with no evidence basis.
    double.send(&json!({
        "jsonrpc": "2.0",
        "id": "2",
        "method": "adapter.submit",
        "params": submit_params("c-1", b"echo pty-hello\n"),
    }));
    let ack = double.expect_id("2");
    let result = ack.get("result").expect("submit result");
    assert_eq!(
        result.get("outcome").and_then(Value::as_str),
        Some("Submitted")
    );
    assert_eq!(
        result.get("correlation_id").and_then(Value::as_str),
        Some("c-1")
    );
    assert!(
        result.get("evidence_basis").is_none(),
        "Submitted carries no evidence basis"
    );
    // Unterminated submit reports SubmissionUnknown with basis.
    double.send(&json!({
        "jsonrpc": "2.0",
        "id": "3",
        "method": "adapter.submit",
        "params": submit_params("c-2", b"parked-pty-partial"),
    }));
    let ack = double.expect_id("3");
    let result = ack.get("result").expect("submit result");
    assert_eq!(
        result.get("outcome").and_then(Value::as_str),
        Some("SubmissionUnknown")
    );
    assert_eq!(
        result.get("evidence_basis").and_then(Value::as_str),
        Some("unproven_write")
    );
    // Live look shows seed markers and both delivered units.
    std::thread::sleep(Duration::from_secs(1));
    double.send(&json!({
        "jsonrpc": "2.0",
        "id": "4",
        "method": "relay.look",
        "params": {
            "protocol_major": 2,
            "protocol_minor": 0,
            "runtime_instance": "ri-1",
            "target_session": "seat-1",
            "adapter_generation": 1,
            "correlation_id": "l-1",
            "look_handle_id": "h-1",
            "prime_timeout_ms": 5000,
        },
    }));
    let look = double.expect_id("4");
    let result = look.get("result").expect("look result");
    assert_eq!(
        result.get("freshness").and_then(Value::as_str),
        Some("fresh")
    );
    assert_eq!(
        result.get("snapshot_source").and_then(Value::as_str),
        Some("live")
    );
    let texts = entry_texts(result);
    for needle in [
        "SEED-PTY-1",
        "SEED-PTY-2",
        "pty-hello",
        "parked-pty-partial",
    ] {
        assert!(
            texts.iter().any(|line| line.contains(needle)),
            "live snapshot shows {needle:?}: {texts:?}"
        );
    }
    // EOF closes the session cleanly.
    let status = double.wait_exit();
    assert!(status.success(), "clean EOF exit, got {status}");
}

#[test]
fn term_during_blocked_write_exits_promptly() {
    // The reviewer's wire control, binary form: a large submit to
    // a non-reading raw child parks the write; SIGTERM to the
    // adapter must still exit it promptly (teardown closes
    // admission first, the parked write abandons as unknown, the
    // child dies, the process exits) — no artificial release.
    let seed = std::fs::canonicalize(
        "tests/fixtures/adapter/panes/seed-raw-sleep.sh",
    )
    .expect("raw sleep seed exists");
    let pidfile = std::env::temp_dir().join(format!(
        "pty-term-pid-{}-{}.pid",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let pidfile_text = pidfile.to_str().expect("pidfile is unicode");
    let mut double = Double::spawn_with_initial_and_env(
        seed.to_str().expect("seed is unicode"),
        &[("AGENTMUX_SEED_PIDFILE", pidfile_text)],
    );
    let payload_pid = wait_pid_alive(&pidfile, Duration::from_secs(10));
    let hello = double.next_frame();
    assert_eq!(
        hello.get("method").and_then(Value::as_str),
        Some("adapter.handshakeHello")
    );
    double.send(&Double::hello_result(
        hello.get("id").cloned().unwrap_or(Value::Null),
    ));
    let mut payload = vec![b'x'; 256 * 1024];
    payload.push(b'\n');
    double.send(&json!({
        "jsonrpc": "2.0",
        "id": "2",
        "method": "adapter.submit",
        "params": submit_params("c-big", &payload),
    }));
    assert!(
        double.poll_id("2", Duration::from_secs(2)).is_none(),
        "large write to a non-reading child is still parked"
    );
    let pid = double.child.id();
    let kill = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .expect("term adapter");
    assert!(kill.success(), "TERM sent");
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = double.child.try_wait().expect("poll adapter") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
            panic!("adapter did not exit within bound after TERM");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(143), "clean signal teardown exit");
    // The non-reading payload (receipt pid positively recorded
    // before the submit) is gone with the adapter: no payload
    // survives the exit, and Gone is probed — never "not seen".
    wait_pid_gone(
        payload_pid,
        Duration::from_secs(10),
        "raw sleep payload survives adapter exit",
    );
    let _ = std::fs::remove_file(&pidfile);
}

#[test]
fn non_generic_profile_refuses_before_any_wire() {
    let binary = binary();
    let status = Command::new(&binary)
        .args([
            "--target",
            "seat-1",
            "--profile",
            "acp",
            "--initial-command",
            "true",
            "--executable",
            binary.as_str(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("spawn adapter");
    assert_eq!(
        status.code(),
        Some(2),
        "non-generic profile refuses with usage exit"
    );
}
