//! Live pty backend: real child, real terminal, real evidence.
//!
//! Requires the `pty` feature: the backend links portable-pty and
//! libghostty-vt. Snapshots poll for the seed markers with a bounded
//! wait — the reader pumps bytes asynchronously, so the first poll
//! may race the child's first output.

#![cfg(feature = "pty")]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use agentmux::adapter::backend::{EffectBoundary, SnapshotPoll, SubmitMember};
use agentmux::adapter::submit::OutcomeLiteral;
use agentmux::adapter_backends::pty::PtyBackend;

static BACKEND_COUNTER: AtomicU64 = AtomicU64::new(0);

fn spawn_backend() -> (PtyBackend, String) {
    let id = BACKEND_COUNTER.fetch_add(1, Ordering::SeqCst);
    let target = format!("seat-{id}");
    let seed =
        std::fs::canonicalize("tests/fixtures/adapter/panes/seed-pty.sh")
            .expect("seed script exists");
    let backend = PtyBackend::spawn(
        target.as_str(),
        seed.to_str().expect("seed path is unicode"),
        PathBuf::from("/tmp").as_path(),
        "xterm-256color",
        120,
        40,
    )
    .expect("spawn live pty backend");
    (backend, target)
}

fn submit_text(
    backend: &PtyBackend,
    correlation: &str,
    text: &[u8],
) -> OutcomeLiteral {
    let members = vec![SubmitMember {
        message_id: format!("m-{correlation}"),
        content_type: "default".to_string(),
        payload: text.to_vec(),
    }];
    let turn = backend.submit(correlation, &members);
    assert!(turn.choice.is_none(), "pty backend never raises choices");
    turn.ack
}

/// Polls until `needle` is visible in the bound target's snapshot or
/// the bound lapses. Returns the final snapshot lines.
fn await_texts(
    backend: &PtyBackend,
    target: &str,
    needle: &str,
) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match backend.poll_snapshot(target, 0, 0) {
            SnapshotPoll::Available(entries) => {
                let texts: Vec<String> =
                    entries.into_iter().map(|entry| entry.text).collect();
                if texts.iter().any(|line| line.contains(needle)) {
                    return texts;
                }
            },
            SnapshotPoll::Unavailable { reason } => {
                panic!("live child snapshot unavailable: {reason}")
            },
            SnapshotPoll::NotYet => {},
        }
        if Instant::now() >= deadline {
            panic!("snapshot never showed {needle:?}");
        }
        std::thread::sleep(Duration::from_millis(100));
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
    let (backend, target) = spawn_backend();
    await_texts(&backend, &target, "SEED-PTY-1");
    let ack = submit_text(&backend, "c-1", b"echo pty-hello\n");
    assert_eq!(ack, OutcomeLiteral::Submitted);
    let texts = await_texts(&backend, &target, "pty-hello");
    assert!(
        texts.iter().any(|line| line.contains("SEED-PTY-2")),
        "seed markers visible: {texts:?}"
    );
    backend.shutdown();
}

#[test]
fn unterminated_write_reports_unknown_while_visible() {
    let _serial = serial_guard();
    let (backend, target) = spawn_backend();
    await_texts(&backend, &target, "SEED-PTY-1");
    let ack = submit_text(&backend, "c-2", b"parked-pty-partial");
    assert_eq!(ack, OutcomeLiteral::SubmissionUnknown);
    // Held, not lost: the shell holds the partial line, and the
    // terminal shows it, even though the write reports unknown.
    let texts = await_texts(&backend, &target, "parked-pty-partial");
    assert!(
        texts.iter().any(|line| line.contains("SEED-PTY-2")),
        "seed markers visible: {texts:?}"
    );
    backend.shutdown();
}

#[test]
fn unbound_target_snapshot_is_unavailable_immediately() {
    let _serial = serial_guard();
    let (backend, _target) = spawn_backend();
    match backend.poll_snapshot("elsewhere", 0, 0) {
        SnapshotPoll::Unavailable { .. } => {},
        SnapshotPoll::Available(_) | SnapshotPoll::NotYet => {
            panic!("unbound target must never answer fresh or hold")
        },
    }
    backend.shutdown();
}

#[test]
fn dead_child_is_provable_no_effect() {
    let _serial = serial_guard();
    let (backend, target) = spawn_backend();
    // Shutdown closes admission and finishes direct-child cleanup
    // before returning: every later observation is deterministic,
    // never a race against a still-dying child.
    backend.shutdown();
    assert!(
        backend.cleanup_complete(),
        "direct child observed reaped before shutdown returns"
    );
    assert!(backend.direct_pid().is_none());
    let members = vec![SubmitMember {
        message_id: "m-dead".to_string(),
        content_type: "default".to_string(),
        payload: b"nowhere\n".to_vec(),
    }];
    let turn = backend.submit("c-dead", &members);
    assert_eq!(turn.ack, OutcomeLiteral::TransportUnavailable);
    match backend.poll_snapshot(target.as_str(), 0, 0) {
        SnapshotPoll::Unavailable { .. } => {},
        SnapshotPoll::Available(_) | SnapshotPoll::NotYet => {
            panic!("dead child must not answer fresh or hold")
        },
    }
}

#[test]
fn teardown_unblocks_a_blocked_large_write() {
    let _serial = serial_guard();
    // Reviewer control, backend form: a large submit to a child
    // that never reads parks in the master write. Teardown must
    // still complete promptly (admission closes, the write
    // abandons as unknown, the guard frees, the child dies) —
    // without anyone artificially unblocking the writer first.
    let seed = std::fs::canonicalize(
        "tests/fixtures/adapter/panes/seed-raw-sleep.sh",
    )
    .expect("raw sleep seed exists");
    let backend = std::sync::Arc::new(
        PtyBackend::spawn(
            "blocked289",
            seed.to_str().expect("seed path is unicode"),
            PathBuf::from("/tmp").as_path(),
            "xterm-256color",
            120,
            40,
        )
        .expect("spawn non-reading raw child"),
    );
    // Raw mode must be established before submitting: in the
    // canonical window before `stty raw` runs, echo drainage by
    // our own reader lets writes complete without parking.
    await_texts(&backend, "blocked289", "RAW-READY");
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let worker = std::sync::Arc::clone(&backend);
    let mut payload = vec![b'x'; 1024 * 1024];
    payload.push(b'\n');
    std::thread::spawn(move || {
        let ack = submit_text(&worker, "c-big", &payload);
        let _ = done_tx.send(ack);
    });
    assert!(
        done_rx.recv_timeout(Duration::from_millis(500)).is_err(),
        "large write to a non-reading child is still parked"
    );
    let started = Instant::now();
    assert!(
        backend.teardown(),
        "teardown completes under a parked writer"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "teardown is bounded, took {:?}",
        started.elapsed()
    );
    assert_eq!(
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("abandoned submit returns"),
        OutcomeLiteral::SubmissionUnknown
    );
    assert!(backend.cleanup_complete());
}

#[test]
fn teardown_unblocks_a_small_write_on_a_full_queue() {
    let _serial = serial_guard();
    // The size-cutoff mirror: a first 8KiB unit fills the raw
    // queue, a second 8KiB unit parks. Teardown must still
    // complete promptly — every write takes the cancellable
    // path, whatever its size.
    let seed = std::fs::canonicalize(
        "tests/fixtures/adapter/panes/seed-raw-sleep.sh",
    )
    .expect("raw sleep seed exists");
    let backend = std::sync::Arc::new(
        PtyBackend::spawn(
            "blocked-small",
            seed.to_str().expect("seed path is unicode"),
            PathBuf::from("/tmp").as_path(),
            "xterm-256color",
            120,
            40,
        )
        .expect("spawn non-reading raw child"),
    );
    await_texts(&backend, "blocked-small", "RAW-READY");
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let worker = std::sync::Arc::clone(&backend);
    std::thread::spawn(move || {
        let mut first_payload = vec![b'x'; 8191];
        first_payload.push(b'\n');
        let first = submit_text(&worker, "c-small-1", &first_payload);
        let _ = done_tx.send(first);
        let second = submit_text(&worker, "c-small-2", &vec![b'y'; 8192]);
        let _ = done_tx.send(second);
    });
    assert_eq!(
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first small write completes"),
        OutcomeLiteral::Submitted
    );
    assert!(
        done_rx.recv_timeout(Duration::from_millis(500)).is_err(),
        "second small write parks on the full queue"
    );
    assert!(
        backend.teardown(),
        "teardown completes under the parked write"
    );
    assert_eq!(
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("parked small write returns after abandonment"),
        OutcomeLiteral::SubmissionUnknown
    );
    assert!(backend.cleanup_complete());
}

#[test]
fn delayed_output_moves_not_yet_to_fresh() {
    let _serial = serial_guard();
    // A child that stays silent past the first polls: the backend
    // must report not-yet (never a fresh-empty snapshot for output
    // it has not rendered), then fresh once the output arrives.
    let id = BACKEND_COUNTER.fetch_add(1, Ordering::SeqCst);
    let target = format!("late-{id}");
    let seed =
        std::fs::canonicalize("tests/fixtures/adapter/panes/seed-delayed.sh")
            .expect("delayed seed exists");
    let backend = PtyBackend::spawn(
        target.as_str(),
        seed.to_str().expect("seed path is unicode"),
        PathBuf::from("/tmp").as_path(),
        "xterm-256color",
        120,
        40,
    )
    .expect("spawn delayed child");
    // The terminal has rendered nothing yet: the first poll must
    // not present fresh content it never computed.
    match backend.poll_snapshot(target.as_str(), 0, 0) {
        SnapshotPoll::NotYet => {},
        SnapshotPoll::Available(entries) => {
            panic!("unrendered snapshot must not read fresh: {entries:?}")
        },
        SnapshotPoll::Unavailable { reason } => {
            panic!("live child must stay observable: {reason}")
        },
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match backend.poll_snapshot(target.as_str(), 0, 0) {
            SnapshotPoll::Available(entries) => {
                let texts: Vec<String> =
                    entries.into_iter().map(|entry| entry.text).collect();
                if texts.iter().any(|line| line.contains("LATE-LINE-1")) {
                    break;
                }
            },
            SnapshotPoll::Unavailable { reason } => {
                panic!("live child must stay observable: {reason}")
            },
            SnapshotPoll::NotYet => {},
        }
        if Instant::now() >= deadline {
            panic!("delayed output never became fresh");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    backend.shutdown();
}

#[test]
fn silent_child_snapshot_returns_without_parking() {
    let _serial = serial_guard();
    // A live child with no output yet: polling must never block the
    // caller — the first polls may race the terminal thread and
    // report not-yet, but every poll returns immediately and the
    // empty snapshot arrives shortly after through re-polling.
    let backend = PtyBackend::spawn(
        "silent",
        "sleep 300",
        PathBuf::from("/tmp").as_path(),
        "xterm-256color",
        120,
        40,
    )
    .expect("spawn silent child");
    let start = Instant::now();
    let first = backend.poll_snapshot("silent", 0, 0);
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "a single poll never parks the caller: {first:?}"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match backend.poll_snapshot("silent", 0, 0) {
            SnapshotPoll::Available(entries) => {
                assert!(
                    entries.is_empty(),
                    "silent child has no output yet: {entries:?}"
                );
                break;
            },
            SnapshotPoll::Unavailable { reason } => {
                panic!("live child must be observable: {reason}")
            },
            SnapshotPoll::NotYet => {},
        }
        if Instant::now() >= deadline {
            panic!("empty snapshot never arrived");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    backend.shutdown();
}

#[test]
fn library_shutdown_and_drop_leave_sibling_children_alone() {
    let _serial = serial_guard();
    let (backend, _target) = spawn_backend();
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
