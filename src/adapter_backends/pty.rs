//! Pty effect boundary: one privately-owned portable-pty child per
//! adapter instance, one libghostty-vt terminal fed by a reader
//! thread.
//!
//! Spawn owns the effect set: the child runs under the pty slave,
//! the adapter holds the master, and the terminal lives on its own
//! thread (it is `!Send`, so the snapshot loop comes to it). The
//! child is a session leader (setsid for its controlling
//! terminal), so it sits outside the adapter's process group: the
//! supervisor's group fence cannot prove it gone, and cleanup is
//! adapter-owned instead — clean shutdown kills the tracked child
//! and stops the threads, the master is closed, and nothing
//! lingers. Under a signal the adapter cannot observe (SIGKILL) a
//! surviving child is the accepted residual in `supervise.rs`,
//! named there rather than claimed away here.
//!
//! Submit writes the unit's bytes straight to the master and honors
//! the terminator evidence rule the in-process pty transport keeps:
//! a successful write reports `Submitted` only for a unit ending in
//! a line terminator — master acceptance without one leaves receipt
//! unproven, so the unit reports `SubmissionUnknown`.

use std::io::Write;
use std::path::Path;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, Instant};

use crate::adapter::backend::{
    EffectBoundary, LiveEntry, SnapshotPoll, SubmitMember, SubmitTurn,
    terminal_write_evidence,
};
use crate::adapter::submit::{OutcomeLiteral, outcome_for_attempt};
use crate::adapter_backends::pty_terminal::{
    SnapshotCache, TerminalJob, run_reader, run_terminal,
};

/// Signaling/waiting seam for one pty child. Production wraps
/// portable-pty's child; tests substitute a fake whose signals are
/// recorded instead of issued. The custody layer never calls any
/// backend kill helper — portable-pty's own `kill()` sends a
/// numeric SIGHUP unconditionally, which is exactly the recycled
/// pid hazard the custody guard exists to prevent.
trait ChildHandle: Send {
    fn try_wait(&mut self) -> Result<Option<()>, std::io::Error>;
    fn pid(&self) -> Option<u32>;
    fn signal(&self, signal: i32);
}

/// Production handle: signals go directly to the pid captured at
/// spawn, never through a helper that re-derives it.
struct RealChild {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    pid: Option<u32>,
}

impl ChildHandle for RealChild {
    fn try_wait(&mut self) -> Result<Option<()>, std::io::Error> {
        self.child.try_wait().map(|status| status.map(|_| ()))
    }

    fn pid(&self) -> Option<u32> {
        self.pid
    }

    fn signal(&self, signal: i32) {
        if let Some(pid) = self.pid {
            // SAFETY: constant signal on the pid captured at spawn.
            // Callers (custody) guarantee the child is unreaped and
            // this call is under the custody lock.
            unsafe {
                libc::kill(pid as libc::pid_t, signal);
            }
        }
    }
}

/// Sole owner of one child's wait state: the handle and its
/// custody flags live under one lock, so no caller can check a
/// flag, lose a race with a reap, and then signal a recycled pid.
/// Every signal path re-observes under the lock and stops the
/// moment the child is seen exited or errored. Exit and lost
/// custody are distinct terminal states: either one revokes
/// numeric signaling forever, but only an observed exit counts
/// as cleanup completion.
struct ChildCustody<H: ChildHandle> {
    handle: H,
    exited: bool,
    revoked: bool,
}

/// One custody observation.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Observe {
    Running,
    Exited,
    Lost,
}

impl<H: ChildHandle> ChildCustody<H> {
    fn new(handle: H) -> Self {
        Self {
            handle,
            exited: false,
            revoked: false,
        }
    }

    /// Observes the child: an exit retires identity and records
    /// completion; a wait error revokes signaling without
    /// claiming completion — the child may still be alive, its
    /// state simply unknowable through this handle anymore.
    fn observe(&mut self) -> Observe {
        if self.exited {
            return Observe::Exited;
        }
        if self.revoked {
            return Observe::Lost;
        }
        match self.handle.try_wait() {
            Ok(Some(())) => {
                self.exited = true;
                self.revoked = true;
                Observe::Exited
            },
            Err(_) => {
                self.revoked = true;
                Observe::Lost
            },
            Ok(None) => Observe::Running,
        }
    }

    /// The positively tracked pid: present until an exit is
    /// observed, including after lost custody (wait error). The
    /// sweep excludes it in both states — signaling and reaping
    /// revocation are separate from ownership.
    fn tracked_pid(&self) -> Option<u32> {
        if self.exited { None } else { self.handle.pid() }
    }

    /// True only on an observed exit — never on lost custody.
    fn exited(&self) -> bool {
        self.exited
    }

    /// Signals only after a fresh under-lock observation that the
    /// child is still running. Returns whether a signal was sent.
    fn signal_if_alive(&mut self, signal: i32) -> bool {
        if self.observe() != Observe::Running {
            return false;
        }
        self.handle.signal(signal);
        true
    }

    /// TERM, brief grace, then KILL, then a bounded completion
    /// wait — stopping immediately on any exit or wait error, and
    /// never signaling after custody is revoked. Every signal
    /// goes through `signal_if_alive`, which re-observes under
    /// the custody lock first. Completion is an observed exit,
    /// not a sent signal: a child still running at the bound, or
    /// whose wait errored, stays visibly incomplete to the caller.
    fn kill_tree(&mut self) {
        if self.revoked {
            return;
        }
        if self.observe() != Observe::Running {
            return;
        }
        if !self.signal_if_alive(libc::SIGTERM) {
            return;
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            match self.observe() {
                Observe::Running => {},
                Observe::Exited | Observe::Lost => return,
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if !self.revoked {
            self.signal_if_alive(libc::SIGKILL);
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match self.observe() {
                    Observe::Running => {},
                    Observe::Exited | Observe::Lost => return,
                }
                if Instant::now() >= deadline {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// A privately-owned pty child and its terminal.
pub struct PtyBackend {
    target: String,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    child: Mutex<ChildCustody<RealChild>>,
    /// Reader-thread hint that the master reached EOF (child
    /// exiting or gone). Availability only: reap/signaling
    /// authority lives in the custody lock, never here.
    child_exited: Arc<AtomicBool>,
    /// Transport-loss source shared with the engine reader (set
    /// by the binary via `watch_transport`): a parked write
    /// abandons on loss exactly as on shutdown.
    loss: Option<Arc<crate::adapter::frame::TransportLoss>>,
    shutdown: Arc<AtomicBool>,
    feed_tx: mpsc::SyncSender<TerminalJob>,
    /// Chunks the reader has queued toward the terminal: the
    /// freshness yardstick (published renders must include all).
    feed_queued: Arc<AtomicU64>,
    /// A Snapshot nudge is already queued: coalescing flag so
    /// pollers never flood the bounded feed with hints.
    snapshot_queued: Arc<AtomicBool>,
    snapshot: Arc<Mutex<SnapshotCache>>,
}

impl PtyBackend {
    /// Spawns the child under a fresh pty pair and starts the reader
    /// and terminal threads. Fails closed when the pair, the
    /// command, or the terminal cannot be established.
    ///
    /// A command naming a path separator resolves against
    /// `directory`; bare names resolve via `PATH`.
    ///
    /// # Errors
    ///
    /// Returns a reason when any construction step fails.
    pub fn spawn(
        target: &str,
        initial_command: &str,
        directory: &Path,
        term_protocol: &str,
        cols: u16,
        rows: u16,
    ) -> Result<Self, String> {
        Self::spawn_inner(
            target,
            initial_command,
            directory,
            term_protocol,
            cols,
            rows,
            None,
        )
    }

    /// Spawn with custody established the instant the child exists:
    /// every fallible setup step after `spawn_command` kills and
    /// reaps through the custody before returning its error, so a
    /// failed spawn never leaves a live payload behind. The
    /// `fail_ready` seam exists for the directed post-spawn failure
    /// test only: when set, the injected failure fires once the
    /// child has signalled readiness by creating that path (bounded
    /// wait), so the control is deterministic against a child that
    /// has already recorded itself and armed its TERM resistance.
    fn spawn_inner(
        target: &str,
        initial_command: &str,
        directory: &Path,
        term_protocol: &str,
        cols: u16,
        rows: u16,
        fail_ready: Option<&Path>,
    ) -> Result<Self, String> {
        let pair = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|cause| format!("pty openpty failed: {cause}"))?;
        let (program, args) = crate::pty::program_and_args(initial_command)
            .map_err(|cause| {
                format!("pty command tokenize failed: {cause}")
            })?;
        // A command naming a path separator is a path, not a `PATH`
        // lookup: resolve relative paths against the session
        // directory, since portable-pty's spawn does `PATH` lookup
        // only and would otherwise fail a relative script path.
        // Bare names keep `PATH` resolution.
        let program_path = Path::new(&program);
        let program = if program_path.components().count() > 1
            && program_path.is_relative()
        {
            directory.join(program_path).display().to_string()
        } else {
            program
        };
        let mut cmd = portable_pty::CommandBuilder::new(program);
        for arg in &args {
            cmd.arg(arg);
        }
        cmd.env("TERM", term_protocol);
        cmd.env("COLORTERM", "truecolor");
        for (key, value) in super::payload_environment() {
            cmd.env(key, value);
        }
        cmd.env_remove(crate::transports::PAYLOAD_ENVIRONMENT_VARIABLE);
        if let Some(cwd) = directory.to_str() {
            cmd.cwd(cwd);
        }
        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|cause| format!("pty spawn failed: {cause}"))?;
        drop(pair.slave);
        // Custody first: from here on, every failure path kills
        // and reaps through the custody before returning.
        let pid = child.process_id();
        let mut custody = ChildCustody::new(RealChild { child, pid });
        let fail =
            |custody: &mut ChildCustody<RealChild>, cause: String| -> String {
                custody.kill_tree();
                cause
            };
        let reader = match pair.master.try_clone_reader() {
            Ok(reader) => reader,
            Err(cause) => {
                return Err(fail(
                    &mut custody,
                    format!("pty reader clone failed: {cause}"),
                ));
            },
        };
        let writer = match pair.master.take_writer() {
            Ok(writer) => writer,
            Err(cause) => {
                return Err(fail(
                    &mut custody,
                    format!("pty writer take failed: {cause}"),
                ));
            },
        };
        drop(pair.master);

        let child_exited = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));
        let (feed_tx, feed_rx) = mpsc::sync_channel::<TerminalJob>(64);
        let feed_queued = Arc::new(AtomicU64::new(0));
        let snapshot_queued = Arc::new(AtomicBool::new(false));
        let snapshot = Arc::new(Mutex::new(SnapshotCache::new()));

        let reader_exited = Arc::clone(&child_exited);
        let reader_shutdown = Arc::clone(&shutdown);
        let feed_for_reader = feed_tx.clone();
        let queued_for_reader = Arc::clone(&feed_queued);
        if let Err(cause) = thread::Builder::new()
            .name("pty-adapter-reader".to_string())
            .spawn(move || {
                run_reader(
                    reader,
                    feed_for_reader,
                    queued_for_reader,
                    reader_shutdown,
                    reader_exited,
                );
            })
        {
            shutdown.store(true, Ordering::SeqCst);
            return Err(fail(
                &mut custody,
                format!("pty reader spawn failed: {cause}"),
            ));
        }

        let writer_arc: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(writer));
        let writer_for_terminal = Arc::clone(&writer_arc);
        let snapshot_for_terminal = Arc::clone(&snapshot);
        let queued_for_terminal = Arc::clone(&snapshot_queued);

        if let Err(cause) = thread::Builder::new()
            .name("pty-adapter-terminal".to_string())
            .spawn(move || {
                run_terminal(
                    feed_rx,
                    writer_for_terminal,
                    snapshot_for_terminal,
                    queued_for_terminal,
                    cols,
                    rows,
                );
            })
        {
            shutdown.store(true, Ordering::SeqCst);
            return Err(fail(
                &mut custody,
                format!("pty terminal spawn failed: {cause}"),
            ));
        }

        if let Some(ready) = fail_ready {
            // Test seam only (see `spawn_inner`): wait, bounded,
            // for the child to record itself and arm TERM
            // resistance before the injected failure kills it.
            let deadline = Instant::now() + Duration::from_secs(10);
            while !ready.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            shutdown.store(true, Ordering::SeqCst);
            return Err(fail(
                &mut custody,
                "pty post-spawn setup failed (injected)".to_string(),
            ));
        }

        Ok(Self {
            target: target.to_string(),
            writer: writer_arc,
            child: Mutex::new(custody),
            child_exited,
            loss: None,
            shutdown,
            feed_tx,
            feed_queued,
            snapshot_queued,
            snapshot,
        })
    }

    /// Stops the threads and kills the child. Best-effort: the
    /// dedicated binary's supervision sweep is the backstop for
    /// anything this instance cannot reach (the child runs in its
    /// own session, outside the supervisor's fence group).
    pub fn shutdown(&self) {
        let _ = self.teardown();
    }

    /// Stops the effect set: graceful TERM to the child first (it
    /// runs in its own session, so the fence group signal cannot
    /// reach it), a brief grace for cooperative exits, then KILL —
    /// all under the custody lock, stopping the instant an exit or
    /// wait error is observed. Grandchildren the child leaves
    /// behind reparent to this process under the subreaper flag,
    /// where the supervision sweep finds and terminates them.
    pub fn kill_tree(&self) {
        if let Ok(mut custody) = self.child.lock() {
            custody.kill_tree();
            if custody.exited {
                self.child_exited.store(true, Ordering::Release);
            }
        }
    }

    /// Instance-confined teardown under the supervision write
    /// guard: admission closes first (in-flight parked writes
    /// abandon on the flag and release the invocation guard),
    /// then direct cleanup runs. Returns true only when the
    /// direct child was observed exited. This never sweeps the
    /// process: routine library shutdown/drop touches only this
    /// instance's handles. The process-wide stray sweep belongs
    /// to the dedicated adapter executable, which owns the whole
    /// process by construction.
    pub fn teardown(&self) -> bool {
        self.shutdown.store(true, Ordering::SeqCst);
        let _guard = crate::adapter_backends::supervise::teardown_guard();
        self.kill_tree();
        self.cleanup_complete()
    }

    /// The direct child's pid for sweep exclusion, if it has not
    /// been observed reaped. Takes the custody lock blocking: on
    /// contention it waits for the in-progress teardown to finish
    /// and then answers from settled state, never guessing `None`
    /// mid-teardown (which would misclassify the owned child as a
    /// stray for the sweep).
    pub fn direct_pid(&self) -> Option<u32> {
        self.child.lock().ok()?.tracked_pid()
    }

    /// Pids the supervision sweep must leave alone — positively
    /// established ownership only. `None` means custody could not
    /// be positively established (poisoned lock): the sweep must
    /// wait, never guess.
    pub fn sweep_exclusions(&self) -> Option<Vec<u32>> {
        let custody = self.child.lock().ok()?;
        Some(custody.tracked_pid().into_iter().collect())
    }

    /// True only when the direct child was observed exited.
    /// A sent signal is not completion and lost custody (wait
    /// error) is not completion either: until this holds, cleanup
    /// is incomplete however the sweep fared.
    pub fn cleanup_complete(&self) -> bool {
        self.child
            .lock()
            .map(|custody| custody.exited())
            .unwrap_or(false)
    }

    fn child_gone(&self) -> bool {
        // Reap check under the custody lock (nonblocking): a child
        // that exited without closing the master still counts as
        // departed, and observing the reap retires its numeric
        // identity in the same critical section. Lock contention
        // (teardown in progress) defers to the reader hint.
        match self.child.try_lock() {
            Ok(mut custody) => {
                if custody.observe() != Observe::Running {
                    self.child_exited.store(true, Ordering::Release);
                    return true;
                }
                self.child_exited.load(Ordering::Acquire)
            },
            Err(_) => self.child_exited.load(Ordering::Acquire),
        }
    }
}

impl PtyBackend {
    /// Writes one unit to the master, bounded against teardown.
    /// Every write goes to a detached helper thread: available
    /// queue space, not unit size, decides whether a write parks
    /// (a small unit parks just as hard on an already-full queue),
    /// so no size ever takes an uncancellable direct path. This
    /// caller abandons the write the moment shutdown begins,
    /// releasing the invocation guard for teardown to proceed; an
    /// abandoned write reports failure (unknown evidence: the
    /// child may hold a partial prefix), and the helper itself
    /// ends when teardown kills the child and the master errors.
    /// A helper that cannot even start writes nothing and fails
    /// closed — never a blocking fallback.
    /// Wires the engine transport-loss source: writes abandon on
    /// relay loss (EOF) with the same unknown evidence as on
    /// shutdown, releasing the invocation guard without needing
    /// a TERM first.
    pub fn watch_transport(
        &mut self,
        loss: Arc<crate::adapter::frame::TransportLoss>,
    ) {
        self.loss = Some(loss);
    }

    fn write_unit(&self, unit: &[u8]) -> bool {
        let writer = std::sync::Arc::clone(&self.writer);
        let owned = unit.to_vec();
        let (done_tx, done_rx) = mpsc::channel::<bool>();
        let spawned = thread::Builder::new()
            .name("pty-adapter-writer".to_string())
            .spawn(move || {
                let ok = writer
                    .lock()
                    .map(|mut writer| writer.write_all(&owned))
                    .unwrap_or(Err(std::io::Error::other("writer poisoned")))
                    .is_ok();
                let _ = done_tx.send(ok);
            });
        if spawned.is_err() {
            return false;
        }
        loop {
            match done_rx.recv_timeout(Duration::from_millis(10)) {
                Ok(ok) => return ok,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.shutdown.load(Ordering::Acquire)
                        || self.loss.as_ref().is_some_and(|loss| loss.lost())
                    {
                        return false;
                    }
                },
                Err(mpsc::RecvTimeoutError::Disconnected) => return false,
            }
        }
    }
}

impl Drop for PtyBackend {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl EffectBoundary for PtyBackend {
    fn submit(
        &self,
        _correlation: &str,
        members: &[SubmitMember],
    ) -> SubmitTurn {
        if self.shutdown.load(Ordering::Acquire) {
            // Teardown has begun: admission is closed regardless of
            // how far direct-child cleanup has progressed.
            return SubmitTurn {
                ack: OutcomeLiteral::TransportUnavailable,
                choice: None,
            };
        }
        // Invocation guard: teardown (write) waits for this write
        // to finish and reap its own way; no teardown can begin
        // mid-submit, and the flag recheck inside closes any submit
        // that arrived while teardown was completing.
        let _invocation =
            crate::adapter_backends::supervise::invocation_guard();
        if self.shutdown.load(Ordering::Acquire) {
            return SubmitTurn {
                ack: OutcomeLiteral::TransportUnavailable,
                choice: None,
            };
        }
        if self.child_gone() {
            // No child exists to accept the write: provably nothing
            // was delivered.
            return SubmitTurn {
                ack: OutcomeLiteral::TransportUnavailable,
                choice: None,
            };
        }
        let unit: Vec<u8> = members
            .iter()
            .flat_map(|member| member.payload.iter().copied())
            .collect();
        let write_ok = self.write_unit(&unit);
        let (outcome, _) =
            outcome_for_attempt(terminal_write_evidence(write_ok, &unit));
        SubmitTurn {
            ack: outcome,
            choice: None,
        }
    }

    fn poll_snapshot(
        &self,
        target: &str,
        _anchor_ms: u64,
        _now_ms: u64,
    ) -> SnapshotPoll {
        if target != self.target {
            return SnapshotPoll::Unavailable {
                reason: "no_snapshot_unbound_target",
            };
        }
        if self.shutdown.load(Ordering::Acquire) {
            return SnapshotPoll::Unavailable {
                reason: "pty_adapter_shutting_down",
            };
        }
        let _invocation =
            crate::adapter_backends::supervise::invocation_guard();
        if self.shutdown.load(Ordering::Acquire) {
            return SnapshotPoll::Unavailable {
                reason: "pty_adapter_shutting_down",
            };
        }
        if self.child_gone() {
            return SnapshotPoll::Unavailable {
                reason: "pty_child_unavailable",
            };
        }
        // Nonblocking by contract: the wire loop must never park
        // behind the terminal. The terminal thread publishes
        // rendered tails into the shared snapshot on its own loop;
        // this only reads the latest successfully rendered one (or
        // nudges the terminal when nothing fresh exists). A zero
        // prime timeout therefore answers from cache or stale,
        // never by waiting out the terminal. Freshness is the
        // latest render's success and recency — a failed render
        // revokes it at once, however good the previous snapshot
        // was, and idle time alone never renews it.
        let queued_total = self.feed_queued.load(Ordering::Acquire);
        let fresh = match self.snapshot.try_lock() {
            Ok(cache) => {
                cache.fresh_lines(queued_total).map(<[String]>::to_vec)
            },
            Err(_) => None,
        };
        match fresh {
            Some(lines) => SnapshotPoll::Available(
                lines
                    .into_iter()
                    .enumerate()
                    .map(|(index, text)| LiveEntry {
                        kind: "text".to_string(),
                        seq: index as u64 + 1,
                        text,
                        truncated: false,
                        entry_meta: None,
                    })
                    .collect(),
            ),
            None => {
                // Coalesced nudge: at most one Snapshot job is ever
                // queued; the terminal clears the flag as it
                // renders. A dead terminal's receiver is gone,
                // which reads as unavailable rather than not-yet.
                if !self.snapshot_queued.swap(true, Ordering::AcqRel)
                    && self.feed_tx.send(TerminalJob::Snapshot).is_err()
                {
                    self.snapshot_queued.store(false, Ordering::Release);
                    return SnapshotPoll::Unavailable {
                        reason: "pty_child_unavailable",
                    };
                }
                SnapshotPoll::NotYet
            },
        }
    }
}

#[cfg(test)]
mod custody_tests {
    use std::collections::VecDeque;

    use super::*;

    /// Fake child whose signals are recorded, never issued: the
    /// pid is fictitious, so no test here can signal a real process.
    struct FakeChild {
        waits: VecDeque<Result<Option<()>, std::io::Error>>,
        signals: Arc<Mutex<Vec<i32>>>,
        pid: u32,
    }

    impl ChildHandle for FakeChild {
        fn try_wait(&mut self) -> Result<Option<()>, std::io::Error> {
            self.waits.pop_front().unwrap_or(Ok(Some(())))
        }

        fn pid(&self) -> Option<u32> {
            Some(self.pid)
        }

        fn signal(&self, signal: i32) {
            self.signals.lock().expect("signal log").push(signal);
        }
    }

    fn custody(
        waits: Vec<Result<Option<()>, std::io::Error>>,
    ) -> (ChildCustody<FakeChild>, Arc<Mutex<Vec<i32>>>) {
        let signals = Arc::new(Mutex::new(Vec::new()));
        let fake = FakeChild {
            waits: waits.into(),
            signals: Arc::clone(&signals),
            pid: 424_242,
        };
        (ChildCustody::new(fake), signals)
    }

    fn recorded(signals: &Arc<Mutex<Vec<i32>>>) -> Vec<i32> {
        signals.lock().expect("signal log").clone()
    }

    #[test]
    fn already_exited_child_receives_no_signal() {
        let (mut custody, signals) = custody(vec![Ok(Some(()))]);
        custody.kill_tree();
        assert!(
            recorded(&signals).is_empty(),
            "no syscall on the real exit path: {:?}",
            recorded(&signals)
        );
        assert!(custody.exited(), "observed exit is completion");
        assert!(custody.tracked_pid().is_none());
    }

    #[test]
    fn errored_wait_receives_no_signal() {
        let (mut custody, signals) =
            custody(vec![Err(std::io::Error::other("wait failed"))]);
        custody.kill_tree();
        assert!(
            recorded(&signals).is_empty(),
            "no syscall on the real error path: {:?}",
            recorded(&signals)
        );
        assert!(!custody.exited(), "lost custody is not completion");
        assert_eq!(
            custody.tracked_pid(),
            Some(424_242),
            "lost custody still positively owns the pid for sweep exclusion"
        );
    }

    #[test]
    fn timeout_leaves_cleanup_incomplete_and_tracked() {
        // A child that never exits within either bound: TERM and
        // KILL were sent, yet completion stays false and the pid
        // stays tracked (never dropped, never claimed reaped).
        let waits: Vec<Result<Option<()>, std::io::Error>> =
            (0..200).map(|_| Ok(None)).collect();
        let (mut custody, signals) = custody(waits);
        custody.kill_tree();
        assert_eq!(recorded(&signals), vec![libc::SIGTERM, libc::SIGKILL]);
        assert!(!custody.exited(), "timeout is not completion");
        assert_eq!(
            custody.tracked_pid(),
            Some(424_242),
            "still tracked, never silently dropped"
        );
    }

    #[test]
    fn cooperative_child_gets_term_only() {
        let (mut custody, signals) =
            custody(vec![Ok(None), Ok(None), Ok(Some(()))]);
        custody.kill_tree();
        assert_eq!(recorded(&signals), vec![libc::SIGTERM]);
    }

    #[test]
    fn resistant_child_gets_term_then_kill() {
        let mut waits = vec![Ok(None)];
        waits.extend((0..20).map(|_| Ok(None)));
        waits.push(Ok(Some(())));
        let (mut custody, signals) = custody(waits);
        custody.kill_tree();
        assert_eq!(recorded(&signals), vec![libc::SIGTERM, libc::SIGKILL]);
    }

    #[test]
    fn signal_after_reap_is_a_noop_even_when_asked() {
        let (mut custody, signals) = custody(vec![Ok(Some(()))]);
        assert!(!custody.signal_if_alive(libc::SIGTERM));
        custody.kill_tree();
        assert!(recorded(&signals).is_empty());
    }

    #[test]
    fn post_spawn_failure_reaps_the_child() {
        // Directed post-spawn failure: setup fails after the
        // child exists; custody must kill and reap it (TERM
        // resistant) before the error returns.
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir()
            .join(format!("pty-spawn-fail-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let pidfile = dir.join("child.pid");
        let ready = dir.join("child.ready");
        let script = dir.join("seed-resistant.sh");
        // Record first, arm TERM resistance, then signal ready:
        // the injected failure waits for ready, so TERM can never
        // land before the pidfile exists (the race a naive
        // immediate kill would leave to scheduler luck).
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s' \"$$\" > '{}'\ntrap '' TERM\n: > '{}'\nexec sleep 122\n",
                pidfile.display(),
                ready.display()
            ),
        )
        .expect("write resistant seed");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                &script,
                std::fs::Permissions::from_mode(0o755),
            )
            .expect("seed executable");
        }
        let result = PtyBackend::spawn_inner(
            "failtarget",
            script.to_str().expect("script path is unicode"),
            std::path::Path::new("/tmp"),
            "xterm-256color",
            120,
            40,
            Some(ready.as_path()),
        );
        assert!(result.is_err(), "injected post-spawn failure returns Err");
        // The resistant child was reaped by custody cleanup: its
        // pid (recorded by the script itself) is fully gone.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(text) = std::fs::read_to_string(&pidfile)
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                assert!(
                    !std::path::Path::new(&format!("/proc/{pid}")).exists(),
                    "resistant child {pid} reaped after failed spawn"
                );
                break;
            }
            assert!(Instant::now() < deadline, "child pidfile never appeared");
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
