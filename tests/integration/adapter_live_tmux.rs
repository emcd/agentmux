//! Live tmux adapter wire test: the real binary against a
//! supervisor double — handshake, ping, terminated and
//! unterminated submits, live look, clean EOF exit.
//!
//! No scripted fixture: the pane runs the deterministic seed
//! script, and every assertion reads live pane effects.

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
/// (Procfs cmdline scraping cannot do this: it is absent on
/// stock macOS, where these unconditional tests also run.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PidState {
    Alive,
    Gone,
    Unknown,
}

fn recorded_pid(pidfile: &std::path::Path) -> Option<u32> {
    std::fs::read_to_string(pidfile).ok()?.trim().parse().ok()
}

fn pid_state(pid: u32) -> PidState {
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
fn wait_pid_alive(pidfile: &std::path::Path, bound: Duration) -> u32 {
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
fn wait_pid_gone(pid: u32, bound: Duration, what: &str) {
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
    env!("CARGO_BIN_EXE_agentmux-adapter-tmux").to_string()
}

struct Double {
    child: Child,
    stdin: Option<std::process::ChildStdin>,
    frames: mpsc::Receiver<Value>,
}

impl Double {
    fn spawn() -> Self {
        let seed =
            std::fs::canonicalize("tests/fixtures/adapter/panes/seed-tmux.sh")
                .expect("seed script exists");
        Self::spawn_inner(seed.to_str().expect("seed path is unicode"), None)
    }

    fn spawn_inner(
        initial_command: &str,
        path_env: Option<std::ffi::OsString>,
    ) -> Self {
        let binary = binary();
        let mut command = Command::new(&binary);
        if let Some(path) = path_env {
            command.env("PATH", path);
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
        }
    }

    fn send(&mut self, frame: &Value) {
        let line = serde_json::to_string(frame).expect("encode frame");
        let stdin = self.stdin.as_mut().expect("stdin open");
        stdin.write_all(line.as_bytes()).expect("write frame");
        stdin.write_all(b"\n").expect("write newline");
        stdin.flush().expect("flush frame");
    }

    /// Next frame of any kind, bounded: a silent adapter fails the
    /// wait instead of hanging the test.
    fn next_frame(&mut self) -> Value {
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

    /// Polls for `id` for at most `timeout`, discarding unrelated
    /// traffic. `None` on timeout (the assertable negative).
    fn poll_id(&mut self, id: &str, timeout: Duration) -> Option<Value> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.checked_duration_since(Instant::now())?;
            match self.frames.recv_timeout(remaining) {
                Ok(frame) => {
                    if frame.get("id").and_then(Value::as_str) == Some(id) {
                        return Some(frame);
                    }
                },
                Err(_) => return None,
            }
        }
    }

    fn hello_result(id: Value) -> Value {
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

    fn close_input(&mut self) {
        self.stdin.take();
    }

    fn wait_exit(mut self) -> std::process::ExitStatus {
        self.close_input();
        self.child.wait().expect("reap adapter")
    }
}

fn submit_params(correlation: &str, raw: &[u8]) -> Value {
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
fn live_tmux_handshake_submit_look_eof() {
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
        "params": submit_params("c-1", b"hello pane\n"),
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
        "params": submit_params("c-2", b"parked-partial"),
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
    for needle in
        ["SEED-TMUX-1", "SEED-TMUX-2", "hello pane", "parked-partial"]
    {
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

#[test]
fn explicit_socket_flag_is_rejected_without_touching_paths() {
    // There is no explicit socket path in the production entry
    // point: --socket is an unknown flag, refused at argument
    // parsing before anything is spawned. A foreign server and an
    // ordinary canary file at would-be paths survive untouched.
    let dir = std::env::temp_dir()
        .join(format!("adapter-live-socket-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let canary = dir.join("canary");
    std::fs::write(&canary, b"untouchable").expect("write canary");
    let foreign_sock = dir.join("foreign.sock");
    let status = Command::new("tmux")
        .arg("-S")
        .arg(&foreign_sock)
        .args([
            "new-session",
            "-d",
            "-s",
            "foreign",
            "-c",
            "/tmp",
            "sleep",
            "60",
        ])
        .status()
        .expect("foreign server starts");
    assert!(status.success(), "foreign server must start");
    let binary = binary();
    for path in [&canary, &foreign_sock] {
        let status = Command::new(&binary)
            .args([
                "--target",
                "seat-1",
                "--initial-command",
                "true",
                "--executable",
                binary.as_str(),
                "--socket",
                path.to_str().expect("path is unicode"),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("spawn adapter");
        assert_eq!(
            status.code(),
            Some(2),
            "explicit socket flag refuses for {}",
            path.display()
        );
    }
    assert_eq!(
        std::fs::read(&canary).expect("canary survives").as_slice(),
        b"untouchable",
        "canary file untouched"
    );
    let foreign = Command::new("tmux")
        .arg("-S")
        .arg(&foreign_sock)
        .arg("list-sessions")
        .output()
        .expect("probe foreign server");
    assert!(
        foreign.status.success(),
        "foreign server untouched by the refused flag"
    );
    let _ = Command::new("tmux")
        .arg("-S")
        .arg(&foreign_sock)
        .arg("kill-server")
        .status();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn term_during_held_startup_cleans_up() {
    // A shim `tmux` whose server mode sleeps (TERM-resistant)
    // holds backend startup in its publish wait. Supervision is
    // armed before the spawn, so TERM during that window still
    // exits promptly and the payload does not survive.
    let dir = std::env::temp_dir().join(format!(
        "adapter-held-startup-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::create_dir_all(&dir);
    let shim = dir.join("tmux");
    let pidfile = dir.join("payload.pid");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\nprintf '%s' \"$$\" > '{}'\ntrap '' TERM\nexec sleep 61\n",
            pidfile.display()
        ),
    )
    .expect("write fake tmux");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            &shim,
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("fake tmux executable");
    }
    let binary = binary();
    let path_env = {
        let existing = std::env::var_os("PATH")
            .unwrap_or_else(|| std::ffi::OsString::from("/usr/bin:/bin"));
        let mut joined = dir.as_os_str().to_owned();
        joined.push(":");
        joined.push(existing);
        joined
    };
    let mut child = Command::new(&binary)
        .args([
            "--target",
            "seat-1",
            "--initial-command",
            "true",
            "--executable",
            binary.as_str(),
        ])
        .env("PATH", path_env)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn adapter with held startup");
    let pid = child.id();
    let payload_pid = wait_pid_alive(&pidfile, Duration::from_secs(10));
    std::thread::sleep(Duration::from_millis(600));
    assert!(
        child.try_wait().expect("poll adapter").is_none(),
        "startup still held by the fake server"
    );
    let kill = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .expect("term adapter");
    assert!(kill.success(), "TERM sent");
    let deadline = Instant::now() + Duration::from_secs(15);
    let code = loop {
        if let Some(status) = child.try_wait().expect("poll adapter") {
            break status.code();
        }
        if Instant::now() >= deadline {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
            panic!("adapter did not exit within bound after TERM in startup");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        matches!(code, Some(143) | Some(2)),
        "refusal/signal exit, got {code:?}"
    );
    // The TERM-resistant fake server payload (receipt pid
    // recorded by the shim itself, positively alive before
    // TERM) is gone.
    wait_pid_gone(
        payload_pid,
        Duration::from_secs(10),
        "fake server payload survives TERM during startup",
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn term_during_delayed_startup_never_sweeps_under_pending_handoff() {
    // Distinct from the held-startup control above (which never
    // publishes): here the fake server publishes its socket
    // after a delay, so startup RESOLVES (then fails fast on the
    // client call). TERM lands mid-window. The signal worker
    // must wait for resolution — sweeping on a lapsed wait would
    // signal/reap a payload whose spawner still owns it. The
    // observable difference: well past the old two-second wait,
    // with startup still unresolved, BOTH the adapter and its
    // TERM-resistant payload are still alive; cleanup completes
    // only after the spawner resolves ownership.
    let dir = std::env::temp_dir().join(format!(
        "adapter-delayed-startup-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::create_dir_all(&dir);
    let shim = dir.join("tmux");
    let pidfile = dir.join("payload.pid");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\n\
             printf '%s' \"$$\" > '{}'\n\
             trap '' TERM\n\
             case \" $* \" in *\" -D \"*) ;; *) exit 1;; esac\n\
             for a in \"$@\"; do last=$a; done\n\
             sleep 3\n\
             : > \"$last\"\n\
             exec sleep 61\n",
            pidfile.display()
        ),
    )
    .expect("write delayed fake tmux");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            &shim,
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("fake tmux executable");
    }
    let binary = binary();
    let path_env = {
        let existing = std::env::var_os("PATH")
            .unwrap_or_else(|| std::ffi::OsString::from("/usr/bin:/bin"));
        let mut joined = dir.as_os_str().to_owned();
        joined.push(":");
        joined.push(existing);
        joined
    };
    let mut child = Command::new(&binary)
        .args([
            "--target",
            "seat-1",
            "--initial-command",
            "true",
            "--executable",
            binary.as_str(),
        ])
        .env("PATH", path_env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn adapter with delayed startup");
    let pid = child.id();
    let payload_pid = wait_pid_alive(&pidfile, Duration::from_secs(10));
    std::thread::sleep(Duration::from_millis(600));
    assert!(
        child.try_wait().expect("poll adapter").is_none(),
        "startup still held by the delayed server"
    );
    let kill = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .expect("term adapter");
    assert!(kill.success(), "TERM sent");
    // Past the old two-second wait: unresolved startup must be
    // left strictly alone — adapter running, payload running.
    std::thread::sleep(Duration::from_millis(2200));
    assert!(
        child.try_wait().expect("poll adapter").is_none(),
        "adapter exited under pending handoff (sweep raced the spawner)"
    );
    assert_eq!(
        pid_state(payload_pid),
        PidState::Alive,
        "payload was swept while startup ownership was unresolved"
    );
    // Resolution at ~3s (publish, then the client call fails and
    // the spawner reaps): exit follows promptly, payload gone.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if child.try_wait().expect("poll adapter").is_some() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
            panic!("adapter did not exit after delayed startup resolved");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    wait_pid_gone(
        payload_pid,
        Duration::from_secs(10),
        "delayed fake server payload survives resolved cleanup",
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn eof_unblocks_parked_tmux_client_without_fixture_release() {
    // Real-binary parked-client control: a shim `tmux` wraps the
    // real binary and parks its load-buffer client on a release
    // file before reading the submit's stdin. The submit worker
    // publishes per-call invocation custody on ITS thread, so
    // relay EOF drives teardown that latches the parked client:
    // both wrapper and adapter cease WITHOUT the fixture ever
    // being released. (Before per-call custody, the worker's
    // invocation published to nobody and teardown hung on the
    // invocation guard until the fixture was released.)
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "adapter-tmux-parked-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let release = dir.join("release");
    let real_tmux = {
        let output = Command::new("which")
            .arg("tmux")
            .output()
            .expect("resolve real tmux");
        assert!(output.status.success(), "tmux on PATH");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    let shim = dir.join("tmux");
    let pidfile = dir.join("wrapper.pid");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"-D\" ]; then exec '{real_tmux}' \"$@\"; fi\n\
             case \" $* \" in\n\
               *\" load-buffer \"*)\n\
                 printf '%s' \"$$\" > '{}'\n\
                 while [ ! -f '{}' ]; do sleep 0.05; done\n\
                 exec '{real_tmux}' \"$@\"\n\
                 ;;\n\
             esac\n\
             exec '{real_tmux}' \"$@\"\n",
            pidfile.display(),
            release.display()
        ),
    )
    .expect("write tmux shim");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            &shim,
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("shim executable");
    }
    let path_env = {
        let existing = std::env::var_os("PATH")
            .unwrap_or_else(|| std::ffi::OsString::from("/usr/bin:/bin"));
        let mut joined = dir.as_os_str().to_owned();
        joined.push(":");
        joined.push(existing);
        joined
    };
    let mut double = Double::spawn_inner("sleep 30", Some(path_env));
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
        "id": "11",
        "method": "adapter.submit",
        "params": {
            "protocol_major": 2,
            "protocol_minor": 0,
            "runtime_instance": "ri-1",
            "target_session": "seat-1",
            "adapter_generation": 1,
            "correlation_id": "c-parked",
            "members": [{
                "message_id": "m-parked",
                "target_session": "seat-1",
                "adapter_generation": 1,
                "content_type": "default",
                "payload_b64": STANDARD.encode(&payload),
            }],
        },
    }));
    assert!(
        double.poll_id("11", Duration::from_millis(600)).is_none(),
        "submit is parked in the load-buffer wrapper"
    );
    let wrapper_pid = wait_pid_alive(&pidfile, Duration::from_secs(10));
    assert_eq!(
        pid_state(wrapper_pid),
        PidState::Alive,
        "parked wrapper client is present before EOF"
    );
    // EOF without release: teardown must latch-kill the wrapper
    // and the adapter must exit on its own.
    double.close_input();
    let pid = double.child.id();
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = double.child.try_wait().expect("poll adapter") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
            panic!(
                "adapter did not exit after EOF with parked client \
                 (fixture never released)"
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(0), "clean EOF exit, got {status}");
    wait_pid_gone(
        wrapper_pid,
        Duration::from_secs(10),
        "parked wrapper client survives adapter EOF teardown",
    );
    let _ = std::fs::remove_dir_all(&dir);
}
