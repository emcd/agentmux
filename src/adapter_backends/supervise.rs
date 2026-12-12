//! Out-of-band supervision enforcement for live adapters.
//!
//! The supervisor observes cessation through the adapter process
//! itself (exit, stdout EOF, containment close, process-group
//! absence) — but a payload that escapes the adapter's process
//! group (a setsid pty child, a daemonized tmux server, or any
//! descendant that ignores the fence signal) can outlive every one
//! of those signals while remaining fully capable. Killing only the
//! adapter group then reports a clean cessation that never
//! happened.
//!
//! This module narrows that gap adapter-side, without any
//! supervisor change, on a best-effort bounded basis:
//!
//! - At startup the adapter marks itself a child subreaper
//!   (Linux): orphaned descendants reparent to the adapter instead
//!   of init, so no payload can become unobservable by exiting its
//!   parent.
//! - A signal thread owns orderly teardown: a self-pipe carries
//!   SIGTERM/SIGINT out of the async-signal handler, and the thread
//!   runs the backend kill tree, sweeps unowned strays (proc-scan
//!   for live children of this process, SIGKILL by pid, reap by
//!   pid until the stray set is empty or the bound lapses), and
//!   exits only afterwards. Tracked direct children are excluded
//!   from both sweep signaling and sweep reaping — their backend
//!   owns their lifecycle. Setup failures (subreaper, pipe,
//!   handler, thread) are refused before any wire traffic, and an
//!   incomplete sweep is diagnosed on stderr with a refusal exit
//!   code; neither can mint a positive verdict, which remains the
//!   supervisor's predicate entirely.
//! - The sweep is best-effort and bounded: unknown pids are killed,
//!   never waited on blindly, and the bound, not the tree, decides
//!   when observation ends. Non-Linux platforms run the same shape
//!   without the subreaper/proc-scan steps (direct-child kill and
//!   group signal only).
//!
//! ## Cessation-evidence scope (residual, accepted)
//!
//! Cessation evidence — process exit, stdio EOF, containment-FD
//! closure, process-group absence — establishes that the supervised
//! adapter and every descendant that inherits its file descriptors
//! and process group have terminated. It does not cover payloads
//! that shed inherited file descriptors and leave the group by
//! design (setsid'd pty children, daemonized tmux servers) under
//! signals the adapter itself cannot observe — notably SIGKILL,
//! which no in-process handler survives. Such deliberate
//! fd-shedders under uncatchable signals are outside the cessation
//! evidence model; they are terminated opportunistically, never
//! proven terminated. The same honesty applies, one notch down, to
//! ordinary failures: a sweep that exhausts its bound reports
//! failure on stderr and in its exit code, but the supervisor's
//! four observables may still read ceased for a payload stuck in
//! an uninterruptible state — no adapter-side sweep can prove a
//! negative there either. Closing the residual entirely requires
//! supervisor-held per-payload observation (a Backend follow-on);
//! until then, every path this process can still observe is
//! handled, and the paths it cannot observe are named above
//! rather than claimed away.

use std::sync::Arc;
use std::time::{Duration, Instant};

/// Bound for the whole post-signal sweep: kill, reap, verify.
const SWEEP_BOUND: Duration = Duration::from_secs(5);

/// Startup ownership handoff for the dedicated executables:
/// supervision is armed BEFORE any payload is spawned, and the
/// backend is installed here the moment its construction
/// completes. A catchable fence during startup requests abort
/// and waits for the handoff to *resolve* instead of racing the
/// spawning thread: if the backend appears, teardown owns it; if
/// construction finishes without one, the spawner has already run
/// its own partial cleanup and the signal worker's sweep is safe.
/// A wait that merely lapses is NOT a resolution — the slot
/// reports it as [`StartupWait::Pending`], and no sweep may run
/// under unresolved startup ownership: the spawning thread is
/// the only owner until it installs or finishes. The slot is the
/// only bridge between the spawning thread and the signal
/// worker, and the abort flag has a production consumer: the
/// binaries check it immediately after construction and tear the
/// backend down before entering the wire loop.
/// Private slot state, held under one mutex with its condvar:
/// the Backend/FinishedEmpty decision is a single atomic
/// transition. (Splitting "backend present" and "finished" into
/// separately-read fields let a waiter read no-backend, then
/// observe a concurrent install's finished flag, and falsely
/// conclude FinishedEmpty — skipping the direct cleanup the
/// installed backend needed. One lock closes that window.)
enum StartupState<B> {
    Pending,
    Backend(Arc<B>),
    FinishedEmpty,
}

pub struct StartupSlot<B> {
    state: std::sync::Mutex<StartupState<B>>,
    resolved: std::sync::Condvar,
    aborted: std::sync::atomic::AtomicBool,
}

/// Outcome of one bounded wait on a [`StartupSlot`]: backend
/// installed, startup finished without a backend (the spawner
/// owns its partial cleanup), or still unresolved — the spawner
/// is mid-construction and remains sole owner of any payload it
/// created, so no sweep may run.
#[must_use]
pub enum StartupWait<B> {
    /// Construction completed and installed its backend.
    Backend(Arc<B>),
    /// Construction finished (failed) without installing.
    FinishedEmpty,
    /// Still unresolved: the bound lapsed with spawning ongoing.
    Pending,
}

impl<B> Default for StartupSlot<B> {
    fn default() -> Self {
        Self::new()
    }
}

impl<B> StartupSlot<B> {
    /// Creates an empty slot: spawning not yet done, no abort.
    pub fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(StartupState::Pending),
            resolved: std::sync::Condvar::new(),
            aborted: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Hands the constructed backend to the signal worker and
    /// closes the startup window, atomically with the decision.
    pub fn install(&self, backend: Arc<B>) {
        {
            let mut held = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *held = StartupState::Backend(backend);
        }
        self.resolved.notify_all();
    }

    /// Closes the startup window without a backend (construction
    /// failed; the spawner owns any partial cleanup itself). A
    /// backend already installed stays installed: finish never
    /// downgrades a resolved Backend decision.
    pub fn finish(&self) {
        {
            let mut held = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if matches!(*held, StartupState::Pending) {
                *held = StartupState::FinishedEmpty;
            }
        }
        self.resolved.notify_all();
    }

    /// Requests abort of the in-progress startup.
    pub fn request_abort(&self) {
        self.aborted
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether abort was requested during startup.
    #[must_use]
    pub fn aborted(&self) -> bool {
        self.aborted.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The installed backend, if handoff completed.
    pub fn backend(&self) -> Option<Arc<B>> {
        let held = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &*held {
            StartupState::Backend(backend) => {
                Some(std::sync::Arc::clone(backend))
            },
            StartupState::Pending | StartupState::FinishedEmpty => None,
        }
    }

    /// Waits up to `bound` for the handoff to resolve, reporting
    /// [`StartupWait::Pending`] when the bound lapses unresolved.
    /// Pending is never success and never empty: callers must not
    /// sweep, signal, or reap under it. The decision is read
    /// under the slot lock — never split across fields.
    pub fn wait_handoff(&self, bound: Duration) -> StartupWait<B> {
        let deadline = Instant::now() + bound;
        let mut held = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            match &*held {
                StartupState::Backend(backend) => {
                    return StartupWait::Backend(std::sync::Arc::clone(
                        backend,
                    ));
                },
                StartupState::FinishedEmpty => {
                    return StartupWait::FinishedEmpty;
                },
                StartupState::Pending => {},
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return StartupWait::Pending;
            }
            held = self
                .resolved
                .wait_timeout(held, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
    }

    /// Blocks until the handoff resolves (backend installed or
    /// startup finished without one). Used by the signal worker:
    /// spawners resolve through their own internal bounds, and
    /// the supervisor's fence escalation is the backstop for a
    /// spawner that never resolves — sweeping under Pending
    /// would kill a payload whose owner is still constructing
    /// it, which is exactly the race this slot exists to prevent.
    pub fn wait_resolved(&self) -> StartupWait<B> {
        let mut held = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            match &*held {
                StartupState::Backend(backend) => {
                    return StartupWait::Backend(std::sync::Arc::clone(
                        backend,
                    ));
                },
                StartupState::FinishedEmpty => {
                    return StartupWait::FinishedEmpty;
                },
                StartupState::Pending => {
                    held = self
                        .resolved
                        .wait(held)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                },
            }
        }
    }
}

/// Marks this process a child subreaper (Linux): orphaned
/// descendants reparent here instead of init, keeping every payload
/// observable and signalable until reaped. A failure here is a
/// refusal, not a shrug: callers must not enter the wire loop
/// unsupervised. Non-Linux platforms have no subreaper/proc-scan
/// equivalent and return `Ok` — the sweep there covers direct
/// children only, which the residual scope above already states.
pub fn become_subreaper() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: prctl with a constant option and value has no
        // memory effects; the return is checked, never dereferenced.
        let result =
            unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) };
        if result != 0 {
            return Err(format!(
                "cannot become child subreaper: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    Ok(())
}

/// Process-wide sweep — destructive by design: it signals and
/// reaps every unowned child of this process. Callers must own
/// the whole process (the dedicated adapter executables, whose
/// signal worker and EOF path are the only call sites). Library
/// backend teardown/shutdown/drop must never call it: in a host
/// process, unowned children may belong to anyone.
///
/// Reaps unowned descendants until none remain or the bound
/// lapses. `exclude` is consulted fresh on every pass and returns
/// the positively-owned pids (live direct children and foreign
/// invocation owners), or `None` when ownership cannot be
/// positively established this pass (lock contention, poison,
/// enumeration failure): an unknown pass signals and reaps
/// nothing and never counts as empty. The whole sweep runs under
/// one process-wide lock: concurrent teardown paths (EOF and
/// signal worker) serialize, so no stale pid list can be killed
/// by one sweep after another reaped it and the kernel recycled
/// it. Returns true only when no unowned children remain
/// observable; false means the bound lapsed with strays (or
/// unknowns) remaining, which callers must surface, never swallow.
pub fn reap_descendants(
    bound: Duration,
    exclude: &dyn Fn() -> Option<Vec<u32>>,
) -> bool {
    let _teardown_guard = teardown_guard();
    reap_descendants_locked(bound, exclude)
}

/// The sweep body, for callers already holding the teardown write
/// guard (backend `teardown()` sequences). Same contract as
/// [`reap_descendants`], without re-acquiring the guard.
fn reap_descendants_locked(
    bound: Duration,
    exclude: &dyn Fn() -> Option<Vec<u32>>,
) -> bool {
    let deadline = Instant::now() + bound;
    loop {
        if let Some(excluded) = exclude() {
            sweep_once(&excluded);
            if no_strays(&excluded) {
                return true;
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// One sweep pass: SIGKILL every unowned child of this process
/// found via proc-scan (Linux), then reap exactly those pids by
/// pid — never `waitpid(-1)`, which would reap tracked children
/// behind their owners' backs.
fn sweep_once(excluded: &[u32]) {
    let Some(pids) = child_pids() else {
        return;
    };
    let strays: Vec<i32> = pids
        .into_iter()
        .filter(|pid| *pid < 0 || !excluded.contains(&(*pid as u32)))
        .collect();
    for pid in &strays {
        if *pid < 0 || !still_our_child(*pid) {
            continue;
        }
        // SAFETY: kill with a constant signal number on an observed,
        // unowned, re-verified-as-ours pid; ESRCH (already gone) and
        // EPERM (not ours) are both fine — the per-pid reap below
        // is authoritative.
        unsafe {
            libc::kill(*pid, libc::SIGKILL);
        }
    }
    for pid in &strays {
        if *pid < 0 {
            continue;
        }
        let mut status = 0;
        // SAFETY: waitpid on one specific stray pid with WNOHANG
        // never blocks and can only reap that pid.
        let _ = unsafe { libc::waitpid(*pid, &mut status, libc::WNOHANG) };
    }
}

/// True when no unowned children remain observable. Tracked
/// children do not count (their owner reaps them), no
/// `waitpid(-1)` probe is taken — proc-scan only — and failed
/// enumeration is unknown, never empty.
fn no_strays(excluded: &[u32]) -> bool {
    match child_pids() {
        Some(pids) => pids
            .iter()
            .all(|pid| *pid >= 0 && excluded.contains(&(*pid as u32))),
        None => false,
    }
}

/// Process-wide teardown coordination. Invocation work (anything
/// that spawns a subprocess a sweep could mistake for a stray)
/// holds the read guard for its whole spawn-to-reap span;
/// teardown and sweeps hold the write guard, so the two can never
/// overlap: a sweep never sees a just-spawned, not-yet-published
/// invocation (its spawner holds read), and no invocation starts
/// during teardown (write held, admission closed inside it).
/// Concurrent teardown paths (EOF and signal worker) serialize on
/// the write guard instead of racing pid lists.
static TEARDOWN_RW: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// Read guard for invocation work: shared among invocations,
/// exclusive against teardown/sweeps.
pub fn invocation_guard() -> std::sync::RwLockReadGuard<'static, ()> {
    TEARDOWN_RW
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Write guard for a whole teardown sequence (backend shutdown
/// plus stray sweep): waits for in-flight invocations to finish
/// and reap their own children first.
pub fn teardown_guard() -> std::sync::RwLockWriteGuard<'static, ()> {
    TEARDOWN_RW
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Outcome of reading one `/proc/<pid>/stat` for ppid purposes:
/// a vanished entry is a normal race (skip it); anything else
/// unreadable or malformed is unknown (never treated as absent).
/// Linux-only: the proc scan is its sole consumer, and the
/// portable parser tests below pin `parse_stat_ppid` without it.
#[cfg(target_os = "linux")]
enum StatPpid {
    Pp(u32),
    Vanished,
    Unknown,
}

/// Parses the ppid field (the field after the state closing
/// right-paren) from raw stat bytes. Byte-oriented throughout:
/// a comm containing invalid UTF-8 or parentheses parses by the
/// last-paren rule exactly like the kernel layout, never by
/// string decoding that could silently drop the entry.
#[cfg(any(target_os = "linux", test))]
fn parse_stat_ppid(bytes: &[u8]) -> Option<u32> {
    let close = bytes.iter().rposition(|byte| *byte == b')')?;
    let rest = &bytes[close + 1..];
    let mut fields = rest
        .split(|byte| byte.is_ascii_whitespace())
        .filter(|f| !f.is_empty());
    fields.next()?; // state
    let ppid_raw = fields.next()?;
    let mut value: u32 = 0;
    for digit in ppid_raw {
        if !digit.is_ascii_digit() {
            return None;
        }
        value = value
            .checked_mul(10)?
            .checked_add(u32::from(digit - b'0'))?;
    }
    Some(value)
}

#[cfg(target_os = "linux")]
fn stat_ppid(pid: u32) -> StatPpid {
    match std::fs::read(format!("/proc/{pid}/stat")) {
        Ok(bytes) => match parse_stat_ppid(&bytes) {
            Some(ppid) => StatPpid::Pp(ppid),
            None => StatPpid::Unknown,
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            StatPpid::Vanished
        },
        Err(_) => StatPpid::Unknown,
    }
}

/// The procfs view must be this process's own namespace: our pid
/// as the kernel reports it in `/proc/self/stat` has to match
/// `process::id()`, or numeric ids from the scan cannot be
/// trusted for destructive use at all.
#[cfg(target_os = "linux")]
fn procfs_is_own_namespace() -> bool {
    let Ok(bytes) = std::fs::read("/proc/self/stat") else {
        return false;
    };
    let Some(space) = bytes.iter().position(|byte| *byte == b' ') else {
        return false;
    };
    let Ok(text) = std::str::from_utf8(&bytes[..space]) else {
        return false;
    };
    text.parse::<u32>() == Ok(std::process::id())
}

/// Live pids whose parent is this process. Linux proc-scan;
/// `None` when enumeration or any per-entry read fails for a
/// reason other than the entry vanishing (unknown, never empty),
/// empty elsewhere (direct-child kill only; no procfs to scan).
#[cfg(target_os = "linux")]
fn child_pids() -> Option<Vec<i32>> {
    if !procfs_is_own_namespace() {
        return None;
    }
    let me = std::process::id();
    let mut found = Vec::new();
    let entries = std::fs::read_dir("/proc").ok()?;
    for entry in entries {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        if pid == me {
            continue;
        }
        match stat_ppid(pid) {
            StatPpid::Pp(ppid) if ppid == me => found.push(pid as i32),
            StatPpid::Pp(_) | StatPpid::Vanished => {},
            StatPpid::Unknown => return None,
        }
    }
    Some(found)
}

#[cfg(not(target_os = "linux"))]
fn child_pids() -> Option<Vec<i32>> {
    Some(Vec::new())
}

/// Re-verifies one candidate pid immediately before destructive
/// use: it must still be our direct child in this namespace.
#[cfg(target_os = "linux")]
fn still_our_child(pid: i32) -> bool {
    if pid < 0 || !procfs_is_own_namespace() {
        return false;
    }
    matches!(stat_ppid(pid as u32), StatPpid::Pp(ppid) if ppid == std::process::id())
}

#[cfg(not(target_os = "linux"))]
fn still_our_child(_pid: i32) -> bool {
    false
}

/// Creates a CLOEXEC pipe pair, portably: `pipe2` where it
/// exists, otherwise `pipe` plus `fcntl` close-on-exec.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn cloexec_pipe() -> Option<[libc::c_int; 2]> {
    let mut fds = [0; 2];
    let ok = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    if ok == 0 { Some(fds) } else { None }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn cloexec_pipe() -> Option<[libc::c_int; 2]> {
    let mut fds = [0; 2];
    // SAFETY: pipe with two valid out-slots; both ends flagged
    // close-on-exec below so spawned children never inherit them.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return None;
    }
    for fd in fds {
        // SAFETY: fcntl F_GETFD/F_SETFD on an owned open fd.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags == -1
            || unsafe {
                libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC)
            } == -1
        {
            unsafe {
                libc::close(fds[0]);
                libc::close(fds[1]);
            }
            return None;
        }
    }
    Some(fds)
}
/// Installs orderly signal teardown: SIGTERM/SIGINT run `shutdown`
/// on a dedicated thread (never in signal context). The closure
/// owns direct-child cleanup and reports whether it completed
/// (verified reap); an incomplete direct cleanup exits with the
/// refusal code even when the stray sweep is clean, because the
/// sweep deliberately excludes the still-living direct child.
/// `exclude` supplies positively-owned pids per sweep pass.
/// Handlers are installed before the thread spawns so a spawn
/// failure can restore default dispositions cleanly.
///
/// # Errors
///
/// Returns a reason when the pipe, handlers, or thread cannot be
/// established; callers must refuse startup rather than run
/// unsupervised.
pub fn install_signal_supervision(
    shutdown: impl Fn() -> bool + Send + Sync + 'static,
    exclude: impl Fn() -> Option<Vec<u32>> + Send + Sync + 'static,
) -> Result<(), String> {
    use std::os::unix::io::FromRawFd;

    let Some(fds) = cloexec_pipe() else {
        return Err("cannot create signal pipe".to_string());
    };
    // Handlers first: on any later failure the defaults are restored
    // below and no thread is left blocked on the pipe.
    unsafe {
        extern "C" fn on_signal(signal: libc::c_int) {
            let byte = [signal as u8];
            // write(2) is async-signal-safe; the fd is CLOEXEC-held
            // by the supervision thread for the process lifetime. A
            // short write only drops a duplicate notification.
            unsafe {
                let _ = libc::write(SIGNAL_PIPE, byte.as_ptr().cast(), 1);
            }
        }

        SIGNAL_PIPE = fds[1];
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_signal as *const () as usize;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        let term_failed =
            libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut()) != 0
                || libc::sigaction(
                    libc::SIGINT,
                    &action,
                    std::ptr::null_mut(),
                ) != 0;
        if term_failed {
            libc::signal(libc::SIGTERM, libc::SIG_DFL);
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::close(fds[0]);
            libc::close(fds[1]);
            return Err(format!(
                "cannot install signal handlers: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    let shutdown = Arc::new(shutdown);
    let exclude = Arc::new(exclude);
    let spawned = std::thread::Builder::new()
        .name("adapter-signal-supervision".to_string())
        .spawn(move || {
            // SAFETY: read end owned by this thread; blocks until a
            // signal byte arrives or every write end closes.
            let mut file = unsafe { std::fs::File::from_raw_fd(fds[0]) };
            let mut byte = [0u8; 1];
            use std::io::Read;
            let code = match file.read_exact(&mut byte) {
                Ok(()) if byte[0] == libc::SIGTERM as u8 => 143,
                Ok(()) if byte[0] == libc::SIGINT as u8 => 130,
                _ => 143,
            };
            let teardown_ok = shutdown();
            let swept = reap_descendants(SWEEP_BOUND, &*exclude);
            if !teardown_ok {
                eprintln!(
                    "adapter supervision: teardown incomplete (direct cleanup or sweep)"
                );
                std::process::exit(2);
            }
            if !swept {
                eprintln!(
                    "adapter supervision: descendant sweep incomplete at bound; strays may remain"
                );
                std::process::exit(2);
            }
            std::process::exit(code);
        });
    if let Err(cause) = spawned {
        unsafe {
            libc::signal(libc::SIGTERM, libc::SIG_DFL);
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
        return Err(format!(
            "cannot spawn signal supervision thread: {cause}"
        ));
    }
    Ok(())
}

/// Watches the transport fd (stdin in the dedicated executables)
/// for hangup independently of the engine reader thread. The
/// reader can be parked on its depth-one handoff delivering a
/// frame while the dispatch loop is blocked in a submit, unable
/// to read the EOF that follows — so disconnect observation
/// cannot live behind that handoff. This observer polls the fd
/// directly and observes peer closure separately from draining
/// already-buffered input: hangup means every write end is gone
/// and no further bytes will ever arrive, so loss is marked the
/// moment hangup is seen — including when unread frame bytes are
/// still buffered in the pipe. That is safe by construction of
/// the consumers: marking loss breaks the parked effect (unknown
/// outcome), after which the loop retains its bounded frame
/// processing over the buffered bytes, answering from the
/// single-flight gate with no queued effect. Requiring the pipe
/// to drain first would reintroduce exactly the dependency this
/// observer exists to remove — a parked reader cannot drain.
/// Polling never consumes bytes, so framing and byte bounds are
/// untouched; readable-without-hangup backs off instead of
/// spinning on the level-triggered always-ready fd.
///
/// # Errors
///
/// Returns a reason when the observer thread cannot be spawned;
/// callers must refuse startup rather than run with a loss path
/// silently missing. Non-unix platforms have no pollable-stdin
/// equivalent here and return `Ok` — the reader's own terminal
/// mark remains the loss path there.
pub fn watch_fd_hangup(
    loss: Arc<crate::adapter::frame::TransportLoss>,
) -> Result<(), String> {
    #[cfg(unix)]
    {
        std::thread::Builder::new()
            .name("adapter-stdin-hangup-observer".to_string())
            .spawn(move || {
                let mut pfd = libc::pollfd {
                    fd: 0,
                    events: libc::POLLIN,
                    revents: 0,
                };
                loop {
                    pfd.revents = 0;
                    // SAFETY: poll on stdin (a valid fd for the
                    // process lifetime) with one valid out-slot.
                    let rc = unsafe { libc::poll(&mut pfd, 1, 100) };
                    if rc < 0 {
                        let error = std::io::Error::last_os_error();
                        if error.raw_os_error() == Some(libc::EINTR) {
                            continue;
                        }
                        break;
                    }
                    if rc == 0 {
                        continue;
                    }
                    if pfd.revents & libc::POLLNVAL != 0 {
                        break;
                    }
                    if pfd.revents & (libc::POLLHUP | libc::POLLERR) != 0 {
                        // Peer closure, observed directly: mark
                        // loss now, whatever bytes remain buffered
                        // (see the fn documentation for why the
                        // consumers make this safe).
                        loss.mark_lost();
                        break;
                    }
                    if pfd.revents & libc::POLLIN != 0 {
                        // Readable, peer still open: the reader
                        // owns draining. A level-triggered poll
                        // returns instantly on an always-readable
                        // fd (e.g. reader parked on its handoff
                        // with bytes pending) — back off so this
                        // observer cannot busy-spin a core.
                        std::thread::sleep(Duration::from_millis(25));
                    }
                }
            })
            .map(|_| ())
            .map_err(|cause| format!("cannot spawn hangup observer: {cause}"))
    }
    #[cfg(not(unix))]
    {
        let _ = loss;
        Ok(())
    }
}

static mut SIGNAL_PIPE: libc::c_int = -1;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ppid_handles_non_utf8_comm() {
        // comm may contain arbitrary bytes (here 0xFF 0xFE); the
        // last-paren rule still locates state and ppid exactly.
        let stat: &[u8] = b"123 (weird \xff\xfe comm) S 456 0 0";
        assert_eq!(parse_stat_ppid(stat), Some(456));
        let nested: &[u8] = b"7 (a (b) c) R 9 0";
        assert_eq!(parse_stat_ppid(nested), Some(9));
    }

    #[test]
    fn parse_ppid_rejects_malformed_without_guessing() {
        assert_eq!(parse_stat_ppid(b"no parens at all"), None);
        assert_eq!(parse_stat_ppid(b"1 (x) S notanumber 0"), None);
        assert_eq!(parse_stat_ppid(b"1 (x) S"), None);
        assert_eq!(parse_stat_ppid(b""), None);
        assert_eq!(
            parse_stat_ppid(b"1 (x) S 99999999999999999999 0"),
            None,
            "overflow is unknown, never truncated"
        );
    }

    // Linux-only: the proc scan it exercises does not exist
    // elsewhere (`child_pids` is the empty stub off Linux), so
    // this must compile out rather than fail at runtime there.
    // The parser cases above stay portable.
    #[cfg(target_os = "linux")]
    #[test]
    fn child_scan_finds_our_sleep_child_and_forgets_it_after_reap() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("sleep child");
        let pid = child.id() as i32;
        let found = child_pids().expect("scan succeeds");
        assert!(
            found.contains(&pid),
            "scan sees our direct child: {found:?}"
        );
        assert!(still_our_child(pid));
        let _ = child.kill();
        let _ = child.wait();
        let found = child_pids().expect("scan succeeds after reap");
        assert!(
            !found.contains(&pid),
            "reaped child no longer scanned: {found:?}"
        );
        assert!(!still_our_child(pid));
    }

    #[test]
    fn startup_slot_hands_off_and_abort_is_observable() {
        let slot: StartupSlot<u32> = StartupSlot::new();
        assert!(!slot.aborted());
        // An unresolved wait reports Pending — never collapsed
        // into finished-empty (the sweep-under-pending race).
        assert!(matches!(
            slot.wait_handoff(Duration::from_millis(30)),
            StartupWait::Pending
        ));
        let installer = std::sync::Arc::new(StartupSlot::new());
        let installer_clone = std::sync::Arc::clone(&installer);
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            installer_clone.install(std::sync::Arc::new(7));
        });
        let waited = installer.wait_resolved();
        assert!(
            matches!(waited, StartupWait::Backend(backend) if *backend == 7)
        );
        handle.join().expect("installer thread");
        slot.request_abort();
        assert!(slot.aborted());
        slot.finish();
        assert!(matches!(
            slot.wait_handoff(Duration::from_millis(50)),
            StartupWait::FinishedEmpty
        ));
        assert!(matches!(slot.wait_resolved(), StartupWait::FinishedEmpty));
    }

    #[test]
    fn install_wait_interleaving_never_reports_finished_empty() {
        // The decision must be atomic: a waiter racing an install
        // may see Backend or (before install) Pending, but never
        // FinishedEmpty — that false reading is what skipped
        // direct cleanup under the old split fields. Drive the
        // real wait_resolved/install path back-to-back; every
        // round installs, so every round must resolve Backend.
        for round in 0..64 {
            let slot = std::sync::Arc::new(StartupSlot::new());
            let waiter_slot = std::sync::Arc::clone(&slot);
            let waiter =
                std::thread::spawn(move || waiter_slot.wait_resolved());
            // Vary the collision point across rounds without a
            // timer: spin lengths differ per round.
            let spins = round * 977 % 4096;
            let mut sink = 0u64;
            for i in 0..spins {
                sink = sink.wrapping_add(i);
            }
            std::hint::black_box(sink);
            slot.install(std::sync::Arc::new(round));
            let resolved = waiter.join().expect("waiter thread");
            assert!(
                matches!(resolved, StartupWait::Backend(ref backend) if **backend == round),
                "round {round}: install raced wait must resolve Backend, \
                 got {}",
                match &resolved {
                    StartupWait::Backend(_) => "Backend(other)",
                    StartupWait::FinishedEmpty => "FinishedEmpty",
                    StartupWait::Pending => "Pending",
                }
            );
            // finish() after install never downgrades Backend.
            slot.finish();
            assert!(matches!(
                slot.wait_resolved(),
                StartupWait::Backend(backend) if *backend == round
            ));
        }
    }
}
