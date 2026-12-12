//! Live tmux backend: real server, real pane, real evidence.
//!
//! The backend owns its server: spawn creates it, shutdown reaps
//! it, and every assertion runs against live pane I/O.

use agentmux::adapter::backend::{EffectBoundary, SnapshotPoll, SubmitMember};
use agentmux::adapter::submit::OutcomeLiteral;
use agentmux::adapter_backends::tmux::TmuxBackend;

static RECEIPT_COUNTER: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

fn seed_script() -> String {
    std::fs::canonicalize("tests/fixtures/adapter/panes/seed-tmux.sh")
        .expect("seed script exists")
        .display()
        .to_string()
}

fn spawn_backend() -> TmuxBackend {
    TmuxBackend::spawn("seat-1", "/tmp", seed_script().as_str())
        .expect("spawn live tmux backend")
}

fn submit_text(
    backend: &TmuxBackend,
    correlation: &str,
    text: &[u8],
) -> OutcomeLiteral {
    let members = vec![SubmitMember {
        message_id: format!("m-{correlation}"),
        content_type: "default".to_string(),
        payload: text.to_vec(),
    }];
    let turn = backend.submit(correlation, &members);
    assert!(turn.choice.is_none(), "tmux backend never raises choices");
    turn.ack
}

fn snapshot_texts(backend: &TmuxBackend) -> Vec<String> {
    match backend.poll_snapshot("seat-1", 0, 0) {
        SnapshotPoll::Available(entries) => {
            entries.into_iter().map(|entry| entry.text).collect()
        },
        SnapshotPoll::NotYet => panic!("live pane snapshot never pending"),
        SnapshotPoll::Unavailable { reason } => {
            panic!("live pane snapshot unavailable: {reason}")
        },
    }
}

/// Polls until `needle` is visible in the bound pane or the bound
/// lapses. Submit effects are only asserted after the seed is
/// established, so a slow spawn can never reorder the evidence.
fn await_texts(backend: &TmuxBackend, needle: &str) -> Vec<String> {
    let deadline =
        std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let texts = snapshot_texts(backend);
        if texts.iter().any(|line| line.contains(needle)) {
            return texts;
        }
        if std::time::Instant::now() >= deadline {
            panic!("seed marker {needle:?} never appeared: {texts:?}");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Serializes live-backend tests in this process (see
/// `BACKEND_SERIAL` in the crate root): teardown sweeps kill
/// unowned children of the whole test process.
fn serial_guard() -> std::sync::MutexGuard<'static, ()> {
    crate::BACKEND_SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[test]
fn terminated_write_reports_submitted_and_arrives() {
    let _serial = serial_guard();
    let backend = spawn_backend();
    await_texts(&backend, "SEED-TMUX-1");
    let ack = submit_text(&backend, "c-1", b"hello pane\n");
    assert_eq!(ack, OutcomeLiteral::Submitted);
    let texts = await_texts(&backend, "hello pane");
    assert!(
        texts.iter().any(|line| line.contains("SEED-TMUX-2")),
        "seed markers visible: {texts:?}"
    );
    let socket = backend.socket().to_path_buf();
    backend.shutdown();
    assert!(
        backend.cleanup_complete(),
        "server child observed reaped before shutdown returns"
    );
    assert!(
        !socket.exists()
            || std::process::Command::new("tmux")
                .arg("-S")
                .arg(&socket)
                .arg("list-sessions")
                .output()
                .map(|output| !output.status.success())
                .unwrap_or(true),
        "shutdown reaps the private server"
    );
}

#[test]
fn unterminated_write_reports_unknown_while_visible() {
    let _serial = serial_guard();
    let backend = spawn_backend();
    await_texts(&backend, "SEED-TMUX-1");
    let ack = submit_text(&backend, "c-2", b"parked-partial");
    assert_eq!(ack, OutcomeLiteral::SubmissionUnknown);
    // Held, not lost: the partial line sits in the pane even though
    // the write reports unknown.
    let texts = await_texts(&backend, "parked-partial");
    assert!(
        texts.iter().any(|line| line.contains("SEED-TMUX-2")),
        "seed markers visible: {texts:?}"
    );
    backend.shutdown();
}

#[test]
fn unbound_target_snapshot_is_unavailable_immediately() {
    let _serial = serial_guard();
    let backend = spawn_backend();
    match backend.poll_snapshot("elsewhere", 0, 0) {
        SnapshotPoll::Unavailable { .. } => {},
        SnapshotPoll::Available(_) | SnapshotPoll::NotYet => {
            panic!("unbound target must never answer fresh or hold")
        },
    }
    backend.shutdown();
}

#[test]
fn dead_session_is_provable_no_effect() {
    let _serial = serial_guard();
    let backend = spawn_backend();
    // Kill the server out from under the backend: the next write
    // provably reaches nothing.
    let socket = backend.socket().to_path_buf();
    let _ = std::process::Command::new("tmux")
        .arg("-S")
        .arg(&socket)
        .arg("kill-server")
        .status();
    let members = vec![SubmitMember {
        message_id: "m-dead".to_string(),
        content_type: "default".to_string(),
        payload: b"nowhere\n".to_vec(),
    }];
    let turn = backend.submit("c-dead", &members);
    assert_eq!(turn.ack, OutcomeLiteral::TransportUnavailable);
    match backend.poll_snapshot("seat-1", 0, 0) {
        SnapshotPoll::Unavailable { .. } => {},
        SnapshotPoll::Available(_) | SnapshotPoll::NotYet => {
            panic!("dead session must not answer fresh or hold")
        },
    }
}

#[test]
fn declared_bytes_arrive_verbatim_at_the_child() {
    let _serial = serial_guard();
    // Raw child-side receipt: the pane child runs `cat` in raw
    // mode into a receipt file, so the bytes asserted are the
    // bytes the child received — terminal rendering never gets a
    // vote. Invalid UTF-8 (FF FE, NUL) must arrive byte-identical:
    // a lossy conversion would mint EF BF BD in its place and the
    // declared subsequence could never appear.
    let dir = std::env::temp_dir().join(format!(
        "adapter-backend-bytes-{}-{}",
        std::process::id(),
        RECEIPT_COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).expect("receipt dir");
    let receipt = dir.join("received.bin");
    let seed = dir.join("seed-receipt.sh");
    std::fs::write(
        &seed,
        format!(
            "#!/bin/sh\nstty raw -echo 2>/dev/null || true\nexec cat > '{}'\n",
            receipt.display()
        ),
    )
    .expect("write receipt seed");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            &seed,
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("receipt seed executable");
    }
    let backend = TmuxBackend::spawn(
        "seat-1",
        "/tmp",
        seed.to_str().expect("seed path is unicode"),
    )
    .expect("spawn receipt backend");
    // The child creates the receipt file at start; wait for it so
    // later absence cannot be mistaken for a slow pane.
    let deadline =
        std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !receipt.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "receipt file never created"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let ack = submit_text(&backend, "c-bytes", b"\xff\xfeBINARY\x00inside\n");
    assert_eq!(ack, OutcomeLiteral::Submitted);
    await_receipt(&receipt, b"\xff\xfeBINARY\x00inside");
    let bytes = std::fs::read(&receipt).expect("read receipt");
    assert!(
        !bytes.windows(3).any(|w| w == b"\xef\xbf\xbd"),
        "no replacement characters are minted: {bytes:02x?}"
    );
    // Valid UTF-8 multibyte round-trips verbatim through the same
    // receipt (c3 a9 is the two-byte form).
    let ack = submit_text(&backend, "c-utf8", "caf\u{e9}\n".as_bytes());
    assert_eq!(ack, OutcomeLiteral::Submitted);
    await_receipt(&receipt, "caf\u{e9}".as_bytes());
    backend.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn teardown_unblocks_a_parked_invocation() {
    let _serial = serial_guard();
    // A stopped tmux server parks any client invocation in its
    // reap wait. Teardown must still complete: the slot latch
    // terminates the parked client (its owner reaps it), the
    // invocation guard frees, and the stopped server dies to the
    // direct SIGKILL reap — no artificial release anywhere.
    let backend = std::sync::Arc::new(
        TmuxBackend::spawn("seat-1", "/tmp", "sleep 30")
            .expect("spawn backend with plain sleeper"),
    );
    let server_pid = backend.direct_pid().expect("server pid");
    let stopped = std::process::Command::new("kill")
        .args(["-STOP", &server_pid.to_string()])
        .status()
        .expect("stop server");
    assert!(stopped.success(), "server stopped");
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let worker = std::sync::Arc::clone(&backend);
    std::thread::spawn(move || {
        // No manual publication: submit itself establishes
        // per-call invocation custody on this thread (the
        // production path the binary's submit worker takes), so
        // the latch can reach a client parked on this thread.
        let ack = submit_text(&worker, "c-stop", b"hello pane\n");
        let _ = done_tx.send(ack);
    });
    assert!(
        done_rx
            .recv_timeout(std::time::Duration::from_millis(500))
            .is_err(),
        "invocation parks against the stopped server"
    );
    assert!(
        backend.teardown(),
        "teardown completes under a parked client"
    );
    assert_eq!(
        done_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("parked submit returns after latch"),
        OutcomeLiteral::TransportUnavailable
    );
    assert!(backend.cleanup_complete());
}

#[test]
fn teardown_waits_for_inflight_invocation_guard() {
    let _serial = serial_guard();
    // Synchronization control for the spawn/publication window:
    // while an invocation guard is held (the shape every submit
    // and poll holds across its whole spawn-to-reap span),
    // teardown cannot proceed; once released it completes and
    // the direct child is observably reaped.
    let backend = std::sync::Arc::new(spawn_backend());
    let held = agentmux::adapter_backends::supervise::invocation_guard();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<bool>();
    let worker = std::sync::Arc::clone(&backend);
    std::thread::spawn(move || {
        let _ = done_tx.send(worker.teardown());
    });
    assert!(
        done_rx
            .recv_timeout(std::time::Duration::from_millis(300))
            .is_err(),
        "teardown must wait for the in-flight invocation guard"
    );
    drop(held);
    assert!(
        done_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("teardown completes once the guard frees")
    );
    assert!(backend.cleanup_complete());
}

fn await_receipt(receipt: &std::path::Path, needle: &[u8]) {
    let deadline =
        std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let bytes = std::fs::read(receipt).unwrap_or_default();
        if bytes.windows(needle.len()).any(|w| w == needle) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "receipt never contained {needle:02x?}: {bytes:02x?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[test]
fn library_shutdown_and_drop_leave_sibling_children_alone() {
    let _serial = serial_guard();
    // The reviewer's control: an independent child owned by this
    // host process must survive routine library shutdown/drop —
    // the process-wide sweep belongs to the dedicated adapter
    // executable, never to library teardown.
    let backend = spawn_backend();
    let mut canary = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("canary sleep");
    assert!(matches!(canary.try_wait(), Ok(None)), "canary starts alive");
    backend.shutdown();
    assert!(
        matches!(canary.try_wait(), Ok(None)),
        "sibling survives library shutdown"
    );
    drop(backend);
    assert!(
        matches!(canary.try_wait(), Ok(None)),
        "sibling survives library drop"
    );
    let _ = canary.kill();
    let _ = canary.wait();
}
