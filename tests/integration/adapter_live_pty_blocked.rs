//! Blocked-write controls for the live pty adapter: submits
//! parked in the backend write against non-reading children,
//! across relay EOF (with saturated/unread reader backlogs),
//! live-peer single-flight refusal, and fence-hint resolution.
//! Split from `adapter_live_pty` for the line-count cap; shares
//! its supervisor double.

use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::adapter_live_pty::{
    Double, submit_params, wait_pid_alive, wait_pid_gone,
};

#[test]
fn eof_during_blocked_writes_resolves_unknown_then_busy_and_exits() {
    // The Tier-2 control, without any TERM rescue: a large submit
    // parks in the write to a non-reading raw child, a second
    // submit queues behind it, then the relay side vanishes
    // (stdin EOF). The loss watcher must drive teardown from its
    // own thread: the parked write abandons as unknown, the
    // queued second submit is refused busy (single-flight gate
    // still held by the unknown first turn — no queued effect),
    // and the adapter exits with the payload gone.
    let seed = std::fs::canonicalize(
        "tests/fixtures/adapter/panes/seed-raw-sleep.sh",
    )
    .expect("raw sleep seed exists");
    let pidfile = std::env::temp_dir().join(format!(
        "pty-raw-sleep-pid-{}-{}.pid",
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
        "id": "11",
        "method": "adapter.submit",
        "params": submit_params("c-big", &payload),
    }));
    double.send(&json!({
        "jsonrpc": "2.0",
        "id": "12",
        "method": "adapter.submit",
        "params": submit_params("c-small", b"second\n"),
    }));
    assert!(
        double.poll_id("11", Duration::from_millis(500)).is_none(),
        "first write is parked in the backend"
    );
    double.close_input();
    let first = double
        .poll_id("11", Duration::from_secs(10))
        .expect("parked submit resolves after EOF");
    assert_eq!(
        first["result"]["outcome"].as_str(),
        Some("SubmissionUnknown"),
        "abandoned write resolves unknown: {first}"
    );
    let second = double
        .poll_id("12", Duration::from_secs(10))
        .expect("queued submit answers busy, never executes");
    assert_eq!(
        second["result"]["outcome"].as_str(),
        Some("RefusedBusy"),
        "single-flight gate still held by the unknown turn: {second}"
    );
    let pid = double.child.id();
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = double.child.try_wait().expect("poll adapter") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
            panic!("adapter did not exit within bound after EOF");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(0), "clean EOF exit, got {status}");
    // The non-reading payload (the receipt pid the fixture
    // recorded for itself, positively alive before the submit)
    // is gone with the adapter.
    wait_pid_gone(
        payload_pid,
        Duration::from_secs(10),
        "raw sleep payload survives EOF teardown",
    );
    let _ = std::fs::remove_file(&pidfile);
}

#[test]
fn eof_with_saturated_reader_handoff_still_exits_promptly() {
    // The saturated-handoff variant of the control above: THREE
    // submits while the dispatch loop is parked in the first
    // write. The depth-one reader queues request 12 and parks
    // delivering 13, so it cannot itself read the EOF that
    // follows. Disconnect must still be observed independently
    // of that full handoff (the fd hangup observer): request 11
    // resolves unknown, 12 and 13 answer busy with no queued
    // effect, and the adapter exits promptly — nowhere near the
    // default 60s liveness bound that a dispatch-dependent
    // design would wait out.
    let seed = std::fs::canonicalize(
        "tests/fixtures/adapter/panes/seed-raw-sleep.sh",
    )
    .expect("raw sleep seed exists");
    let pidfile = std::env::temp_dir().join(format!(
        "pty-raw-sleep-pid-{}-{}.pid",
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
    // Raw mode must be established before the first submit:
    // inside the canonical window the line discipline
    // echo-drains/discards writes instead of parking them, so
    // the parked-write premise of this control races child
    // startup under load. The fixture records its pid only
    // after stty succeeds; wait for that receipt.
    let _payload_pid = wait_pid_alive(&pidfile, Duration::from_secs(10));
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
        "params": submit_params("c-big", &payload),
    }));
    double.send(&json!({
        "jsonrpc": "2.0",
        "id": "12",
        "method": "adapter.submit",
        "params": submit_params("c-small", b"second\n"),
    }));
    double.send(&json!({
        "jsonrpc": "2.0",
        "id": "13",
        "method": "adapter.submit",
        "params": submit_params("c-third", b"third\n"),
    }));
    assert!(
        double.poll_id("11", Duration::from_millis(500)).is_none(),
        "first write is parked in the backend"
    );
    let closed_at = Instant::now();
    double.close_input();
    let first = double
        .poll_id("11", Duration::from_secs(5))
        .expect("parked submit resolves after EOF despite saturated handoff");
    assert_eq!(
        first["result"]["outcome"].as_str(),
        Some("SubmissionUnknown"),
        "abandoned write resolves unknown: {first}"
    );
    for id in ["12", "13"] {
        let queued = double
            .poll_id(id, Duration::from_secs(5))
            .expect("queued submit answers busy, never executes");
        assert_eq!(
            queued["result"]["outcome"].as_str(),
            Some("RefusedBusy"),
            "single-flight gate still held by the unknown turn: {queued}"
        );
    }
    let pid = double.child.id();
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = double.child.try_wait().expect("poll adapter") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
            panic!("adapter did not exit promptly after EOF");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(0), "clean EOF exit, got {status}");
    assert!(
        closed_at.elapsed() < Duration::from_secs(5),
        "exit took {:?} after EOF — hangup observation must not \
         wait out the liveness bound",
        closed_at.elapsed()
    );
}

#[test]
fn eof_with_unread_bytes_in_pipe_still_breaks_parked_write() {
    // The outward-buffered variant: a FOURTH submit is sent after
    // the reader has parked on its saturated handoff, so its
    // bytes are still unread in the kernel pipe at EOF. Peer
    // closure must be observed separately from draining those
    // bytes: the parked write breaks immediately (unknown), the
    // queued submits answer busy with no queued effect as the
    // loop works through its bounded backlog, and the adapter
    // exits promptly — not on the liveness watchdog. (The
    // binary default liveness here is 60s, so a prompt exit can
    // only come from hangup observation.)
    let seed = std::fs::canonicalize(
        "tests/fixtures/adapter/panes/seed-raw-sleep.sh",
    )
    .expect("raw sleep seed exists");
    let pidfile = std::env::temp_dir().join(format!(
        "pty-raw-sleep-pid-{}-{}.pid",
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
    // Raw mode must be established before the first submit:
    // inside the canonical window the line discipline
    // echo-drains/discards writes instead of parking them, so
    // the parked-write premise of this control races child
    // startup under load. The fixture records its pid only
    // after stty succeeds; wait for that receipt.
    let _payload_pid = wait_pid_alive(&pidfile, Duration::from_secs(10));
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
        "params": submit_params("c-big", &payload),
    }));
    double.send(&json!({
        "jsonrpc": "2.0",
        "id": "12",
        "method": "adapter.submit",
        "params": submit_params("c-small", b"second\n"),
    }));
    double.send(&json!({
        "jsonrpc": "2.0",
        "id": "13",
        "method": "adapter.submit",
        "params": submit_params("c-third", b"third\n"),
    }));
    assert!(
        double.poll_id("11", Duration::from_millis(500)).is_none(),
        "first write is parked in the backend"
    );
    // Reader is parked delivering 13; this frame's bytes stay
    // unread in the pipe.
    double.send(&json!({
        "jsonrpc": "2.0",
        "id": "14",
        "method": "adapter.submit",
        "params": submit_params("c-fourth", b"fourth\n"),
    }));
    std::thread::sleep(Duration::from_millis(200));
    let closed_at = Instant::now();
    double.close_input();
    let first = double
        .poll_id("11", Duration::from_secs(5))
        .expect("parked submit resolves after EOF despite unread bytes");
    assert_eq!(
        first["result"]["outcome"].as_str(),
        Some("SubmissionUnknown"),
        "abandoned write resolves unknown: {first}"
    );
    for id in ["12", "13", "14"] {
        let queued = double
            .poll_id(id, Duration::from_secs(5))
            .expect("queued submit answers busy, never executes");
        assert_eq!(
            queued["result"]["outcome"].as_str(),
            Some("RefusedBusy"),
            "single-flight gate still held by the unknown turn: {queued}"
        );
    }
    let pid = double.child.id();
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = double.child.try_wait().expect("poll adapter") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
            panic!("adapter did not exit promptly after EOF");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(0), "clean EOF exit, got {status}");
    assert!(
        closed_at.elapsed() < Duration::from_secs(5),
        "exit took {:?} after EOF with unread bytes buffered",
        closed_at.elapsed()
    );
}

#[test]
fn second_submit_is_busy_while_first_write_held_then_succeeds_after_release() {
    // The live-peer single-flight control (Tier-2 reproduction):
    // the first write is HELD (child not reading), the peer stays
    // present, and a second submit arrives mid-effect. Admission
    // must refuse it RefusedBusy BEFORE the first write is
    // released — no second bytes, no persist — and the first
    // submit then succeeds on release. A genuinely later submit
    // after success is admitted normally. (Synchronous dispatch
    // failed this: both submits answered Submitted with both
    // payloads delivered.)
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir()
        .join(format!("pty-gated-cat-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let ready = dir.join("raw-ready");
    let marker = dir.join("release");
    let received = dir.join("received");
    let script = dir.join("seed-gated-cat.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             stty raw -echo || exit 1\n\
             : > '{}'\n\
             while [ ! -f '{}' ]; do sleep 0.05; done\n\
             exec cat > '{}'\n",
            ready.display(),
            marker.display(),
            received.display()
        ),
    )
    .expect("write gated-cat seed");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            &script,
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("seed executable");
    }
    let mut double = Double::spawn_with_initial(
        script.to_str().expect("script is unicode"),
    );
    // Raw mode must be established before the first submit:
    // bytes written inside the canonical window before stty
    // runs are echo-drained/discarded by the line discipline,
    // so the delivered byte count would race the child's
    // startup under load. The fixture signals ready only
    // after stty succeeds.
    {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(
                Instant::now() < deadline,
                "raw-mode ready receipt never appeared"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    let hello = double.next_frame();
    assert_eq!(
        hello.get("method").and_then(Value::as_str),
        Some("adapter.handshakeHello")
    );
    double.send(&Double::hello_result(
        hello.get("id").cloned().unwrap_or(Value::Null),
    ));
    let mut payload = vec![b'x'; 261_000];
    payload.push(b'\n');
    double.send(&json!({
        "jsonrpc": "2.0",
        "id": "11",
        "method": "adapter.submit",
        "params": submit_params("c-1", &payload),
    }));
    assert!(
        double.poll_id("11", Duration::from_millis(400)).is_none(),
        "first write is held by the non-reading child"
    );
    double.send(&json!({
        "jsonrpc": "2.0",
        "id": "12",
        "method": "adapter.submit",
        "params": submit_params("c-2", b"hello pane\n"),
    }));
    let busy = double
        .poll_id("12", Duration::from_secs(3))
        .expect("second submit refused while first is in flight");
    assert_eq!(
        busy["result"]["outcome"].as_str(),
        Some("RefusedBusy"),
        "concurrent submit is busy before any release: {busy}"
    );
    assert!(
        double.poll_id("11", Duration::from_millis(300)).is_none(),
        "first submit still held after the busy refusal"
    );
    // Release the child: it drains the master, the parked write
    // completes, and only the first payload lands.
    std::fs::write(&marker, "").expect("release marker");
    let first = double
        .poll_id("11", Duration::from_secs(10))
        .expect("first submit resolves after release");
    assert_eq!(
        first["result"]["outcome"].as_str(),
        Some("Submitted"),
        "held first write succeeds on release: {first}"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let held = std::fs::read(&received).unwrap_or_default();
        if held.len() == 261_001 {
            assert!(
                held.iter().take(261_000).all(|byte| *byte == b'x')
                    && held[261_000] == b'\n',
                "received file holds exactly the first payload"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "received file never reached the first payload size ({} bytes)",
            held.len()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // A genuinely later submit is admitted after success.
    double.send(&json!({
        "jsonrpc": "2.0",
        "id": "13",
        "method": "adapter.submit",
        "params": submit_params("c-3", b"later\n"),
    }));
    let later = double
        .poll_id("13", Duration::from_secs(10))
        .expect("later submit answered");
    assert_eq!(
        later["result"]["outcome"].as_str(),
        Some("Submitted"),
        "post-success submit is admitted: {later}"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let held = std::fs::read(&received).unwrap_or_default();
        if held.ends_with(b"later\n")
            && !held.windows(10).any(|w| w == b"hello pane")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "received file never settled to first+later payloads ({} bytes)",
            held.len()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fence_hint_during_held_write_resolves_unknown_and_keeps_serving() {
    // Fence-hint terminalization must not join the parked worker:
    // stdin stays OPEN, the write stays held, yet the submit
    // resolves SubmissionUnknown from available evidence, a ping
    // is answered, and the single-flight slot stays held — even
    // after the worker later completes (its late outcome is
    // discarded, never a second ack, never a reopened turn).
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir()
        .join(format!("pty-fence-held-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let ready = dir.join("raw-ready");
    let marker = dir.join("release");
    let received = dir.join("received");
    let script = dir.join("seed-gated-cat.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             stty raw -echo || exit 1\n\
             : > '{}'\n\
             while [ ! -f '{}' ]; do sleep 0.05; done\n\
             exec cat > '{}'\n",
            ready.display(),
            marker.display(),
            received.display()
        ),
    )
    .expect("write gated-cat seed");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            &script,
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("seed executable");
    }
    let mut double = Double::spawn_with_initial(
        script.to_str().expect("script is unicode"),
    );
    // Raw mode must be established before the first submit:
    // bytes written inside the canonical window before stty
    // runs are echo-drained/discarded by the line discipline,
    // so the delivered byte count would race the child's
    // startup under load. The fixture signals ready only
    // after stty succeeds.
    {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(
                Instant::now() < deadline,
                "raw-mode ready receipt never appeared"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    let hello = double.next_frame();
    assert_eq!(
        hello.get("method").and_then(Value::as_str),
        Some("adapter.handshakeHello")
    );
    double.send(&Double::hello_result(
        hello.get("id").cloned().unwrap_or(Value::Null),
    ));
    let mut payload = vec![b'x'; 261_000];
    payload.push(b'\n');
    double.send(&json!({
        "jsonrpc": "2.0",
        "id": "11",
        "method": "adapter.submit",
        "params": submit_params("c-1", &payload),
    }));
    assert!(
        double.poll_id("11", Duration::from_millis(400)).is_none(),
        "first write is held by the non-reading child"
    );
    // Fence hint (notification: no wire id), stdin still open.
    double.send(&json!({
        "jsonrpc": "2.0",
        "method": "relay.supervisionSignal",
        "params": {
            "protocol_major": 2,
            "protocol_minor": 0,
            "runtime_instance": "ri-1",
            "target_session": "seat-1",
            "adapter_generation": 1,
            "signal": "fence-hint",
        },
    }));
    let fenced = double
        .poll_id("11", Duration::from_secs(3))
        .expect("held submit terminalizes unknown at the hint, stdin open");
    assert_eq!(
        fenced["result"]["outcome"].as_str(),
        Some("SubmissionUnknown"),
        "unproven held write resolves unknown: {fenced}"
    );
    // Control stays runnable: ping answered immediately.
    double.send(&json!({
        "jsonrpc": "2.0",
        "id": "21",
        "method": "relay.ping",
        "params": {
            "protocol_major": 2,
            "protocol_minor": 0,
            "runtime_instance": "ri-1",
            "target_session": "seat-1",
            "adapter_generation": 1,
        },
    }));
    let pong = double
        .poll_id("21", Duration::from_secs(3))
        .expect("ping answered after fence terminalization");
    assert_eq!(pong.get("result"), Some(&json!({})), "pong: {pong}");
    // Slot retained: a new submit is busy, not executed.
    double.send(&json!({
        "jsonrpc": "2.0",
        "id": "32",
        "method": "adapter.submit",
        "params": submit_params("c-2", b"second\n"),
    }));
    let busy = double
        .poll_id("32", Duration::from_secs(3))
        .expect("post-fence submit answered busy");
    assert_eq!(
        busy["result"]["outcome"].as_str(),
        Some("RefusedBusy"),
        "fence-held slot stays held: {busy}"
    );
    // Release the worker: its late Submitted outcome is discarded
    // (no second ack for 11, slot does not reopen).
    std::fs::write(&marker, "").expect("release marker");
    std::thread::sleep(Duration::from_millis(700));
    assert!(
        double.poll_id("11", Duration::from_millis(300)).is_none(),
        "late worker completion never double-answers"
    );
    double.send(&json!({
        "jsonrpc": "2.0",
        "id": "33",
        "method": "adapter.submit",
        "params": submit_params("c-3", b"third\n"),
    }));
    let still_busy = double
        .poll_id("33", Duration::from_secs(3))
        .expect("post-release submit answered");
    assert_eq!(
        still_busy["result"]["outcome"].as_str(),
        Some("RefusedBusy"),
        "late completion does not reopen the fence-held turn: {still_busy}"
    );
    // Clean exit on EOF after terminalization.
    double.close_input();
    let pid = double.child.id();
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = double.child.try_wait().expect("poll adapter") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
            panic!("adapter did not exit after EOF post-fence");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(0), "clean EOF exit, got {status}");
    let _ = std::fs::remove_dir_all(&dir);
}
