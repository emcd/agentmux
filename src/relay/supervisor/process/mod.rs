//! Spawning and owning the adapter child process.
//!
//! The supervisor launches every adapter process it supervises, in
//! its own process group with piped stdio, and owns termination:
//! no self-registration, no orphan adoption, no detach. Termination
//! is out-of-band (process-group signal), never a cooperative RPC
//! the child can wedge through; cessation is observed (child exit),
//! never declared.

use std::io;
#[cfg(unix)]
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use super::config::AdapterSupervisorConfig;
use super::failures::{TransportFailure, classify_spawn_error};

pub(crate) mod payload;
/// Conventional fd number for the containment pipe write end
/// inside the child. Chosen above stdio and well below anything
/// a normal adapter uses: descendants inherit it unknowingly, so
/// only a descendant that deliberately closes unknown fds
/// escapes it — closing stdout/stderr (like the holder scripts
/// do) is not enough. The number is targeted only when known
/// free at spawn; on collision the verified writer stays at its
/// opened descriptor (see the containment registration).
#[cfg(unix)]
const CONTAINMENT_FD: libc::c_int = 17;

/// FIFO-backed containment rendezvous. mkfifo creates no file
/// descriptor, and the parent opens its read end O_CLOEXEC
/// atomically while no other end exists — so no inheritable fd
/// ever appears in any thread.
static CONTAINMENT_COUNTER: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Securely created private directory for one rendezvous:
/// 0700 regardless of umask, unique per spawn, created with
/// fail-if-exists semantics and retried so a stale or squatted
/// path can never alias a live pair.
#[cfg(unix)]
/// Securely created private rendezvous directory: 0700 set
/// atomically at creation (DirBuilder mode; umask can only remove
/// permissions, never add them), fail-if-exists with retry. The
/// guard owns it from the moment creation succeeds, so no later
/// setup step runs without cleanup ownership.
fn containment_dir() -> io::Result<ContainmentSetup> {
    use std::os::unix::fs::DirBuilderExt;
    use std::sync::atomic::Ordering;
    use std::time::{SystemTime, UNIX_EPOCH};
    for _ in 0..8 {
        let id = CONTAINMENT_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(id as u128);
        let dir = std::env::temp_dir().join(format!(
            "agentmux-contain-{}-{}-{}",
            std::process::id(),
            nanos,
            id
        ));
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Ok(ContainmentSetup::new(dir)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                continue;
            },
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "containment directory keeps colliding",
    ))
}

/// The filesystem identity of an open fifo end: device, inode,
/// and fifo-ness. Both ends of one rendezvous must agree, or the
/// opens did not meet on the same object.
#[cfg(unix)]
struct FifoIdentity {
    device: u64,
    inode: u64,
}

/// Reads the identity of an open fd as a raw errno: no allocation
/// on any path, so this is async-signal-safe for pre_exec as well
/// as directly unit-testable. Callers add context.
#[cfg(unix)]
fn read_fifo_identity(fd: libc::c_int) -> Result<FifoIdentity, i32> {
    // SAFETY: fstat on a borrowed open fd; no allocation.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut stat) } != 0 {
        return Err(io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO));
    }
    if stat.st_mode as libc::mode_t & libc::S_IFMT != libc::S_IFIFO {
        return Err(libc::ENXIO);
    }
    #[allow(clippy::unnecessary_cast)]
    Ok(FifoIdentity {
        device: stat.st_dev as u64,
        inode: stat.st_ino as u64,
    })
}

/// Allocating wrapper for parent-side and test use: same check,
/// contextual error.
#[cfg(unix)]
fn fifo_identity(fd: libc::c_int) -> io::Result<FifoIdentity> {
    read_fifo_identity(fd).map_err(|errno| {
        if errno == libc::ENXIO {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "containment path is not a fifo",
            )
        } else {
            io::Error::from_raw_os_error(errno)
        }
    })
}

/// True exactly when `actual` names the same fifo the supervisor
/// opened: same device, same inode, and actually a fifo.
#[cfg(unix)]
fn fifo_identity_matches(
    actual: &FifoIdentity,
    expected_device: u64,
    expected_inode: u64,
) -> bool {
    actual.device == expected_device && actual.inode == expected_inode
}

/// Creates the private rendezvous directory and opens the read end
/// of its fifo (O_NONBLOCK so open never blocks, O_CLOEXEC
/// atomically via std). Returns the directory (for unlinking),
/// the read end, and the read end's identity for the child's
/// match check. The Drop-guarded setup owns the directory from
/// creation, so every failure below cleans up — no error path
/// runs before cleanup ownership exists.
#[cfg(unix)]
fn containment_pair()
-> io::Result<(std::path::PathBuf, std::fs::File, FifoIdentity)> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    let setup = containment_dir()?;
    // The directory is ours alone (0700, just created); the fifo
    // path inside it must not exist. Anything else is a refusal:
    // we never open an object we did not create fresh.
    let path = setup.fifo_path();
    if path.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "containment rendezvous is not fresh",
        ));
    }
    // SAFETY: NUL-terminated owned path; mkfifo creates an
    // inode, never a file descriptor.
    let created = {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let cpath =
            CString::new(path.as_os_str().as_bytes()).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "containment path is not NUL-clean",
                )
            })?;
        (unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }) == 0
    };
    if !created {
        return Err(io::Error::last_os_error());
    }
    let read = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&path)?;
    // std sets CLOEXEC on open: the read end is never
    // inheritable, atomically.
    let identity = fifo_identity(read.as_raw_fd())?;
    Ok(setup.hand_over(read, identity))
}

/// Opens the child write end and verifies it is the rendezvous the
/// supervisor opened: nonblocking open (never hangs, even with no
/// reader), then an identity match on the opened fd. Returns the
/// raw fd on success (the caller dups it to the fixed number) or a
/// raw errno on failure — no allocation on any path, so this is
/// async-signal-safe for pre_exec and directly unit-testable
/// without forking.
///
/// The open carries `O_CLOEXEC` atomically: in `pre_exec` the flag
/// is cleared on the fixed fd after the dup (so production
/// behavior is unchanged), while in multithreaded test use no
/// concurrent spawn can inherit the transient fd and wedge a
/// later EOF observation with a phantom write end.
#[cfg(unix)]
fn child_open_containment(
    path: &std::ffi::CStr,
    expected: &FifoIdentity,
) -> Result<libc::c_int, libc::c_int> {
    // SAFETY: async-signal-safe syscalls only; borrowed NUL path.
    // O_CLOEXEC is async-signal-safe (a single open flag).
    let fd = unsafe {
        libc::open(
            path.as_ptr(),
            libc::O_WRONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO));
    }
    let actual = match read_fifo_identity(fd) {
        Ok(identity) => identity,
        Err(errno) => {
            unsafe { libc::close(fd) };
            return Err(errno);
        },
    };
    if !fifo_identity_matches(&actual, expected.device, expected.inode) {
        unsafe { libc::close(fd) };
        return Err(libc::ENXIO);
    }
    Ok(fd)
}

/// Owns a rendezvous directory from creation: dropping it unlinks
/// the fifo and removes the directory, so setup-failure paths
/// cannot leak filesystem state.
#[cfg(unix)]
struct ContainmentSetup {
    dir: Option<std::path::PathBuf>,
}

#[cfg(unix)]
impl ContainmentSetup {
    fn new(dir: std::path::PathBuf) -> Self {
        Self { dir: Some(dir) }
    }

    fn fifo_path(&self) -> std::path::PathBuf {
        self.dir
            .as_ref()
            .expect("setup outlives handover")
            .join("contain.fifo")
    }

    fn hand_over(
        mut self,
        read: std::fs::File,
        identity: FifoIdentity,
    ) -> (std::path::PathBuf, std::fs::File, FifoIdentity) {
        let dir = self.dir.take().expect("setup outlives handover");
        (dir, read, identity)
    }
}

#[cfg(unix)]
impl Drop for ContainmentSetup {
    fn drop(&mut self) {
        if let Some(dir) = self.dir.take() {
            let _ = std::fs::remove_file(dir.join("contain.fifo"));
            let _ = std::fs::remove_dir(&dir);
        }
    }
}

/// Outcome of attempting to spawn the adapter child: either the
/// supervisor owns a live child, or spawn refused with a typed
/// failure originated locally (no wire exists yet to carry one).
#[derive(Debug)]
pub enum LaunchOutcome {
    /// The child exists; the supervisor owns it now.
    Launched(SupervisedProcess),
    /// Spawn failed with a typed failure. Permanent faults carry a
    /// no-retry code.
    Refused(TransportFailure),
}

impl LaunchOutcome {
    /// Unwraps for tests: panics with the refusal reason.
    #[cfg(test)]
    #[cfg(unix)]
    fn expect_launched(self) -> SupervisedProcess {
        match self {
            Self::Launched(child) => child,
            Self::Refused(failure) => {
                panic!("spawn refused: {}", failure.reason)
            },
        }
    }
}

/// A launched adapter child owned by the supervisor: its process
/// group, its piped stdio, a containment pipe inherited by every
/// descendant, and a termination latch so a second terminate is a
/// no-op rather than a second signal.
pub struct SupervisedProcess {
    child: Child,
    terminating: bool,
    pub target_session: String,
    /// Once set, `terminate`/`kill` never touch the stored numeric
    /// PGID again: the group is certified gone (or the PID is no
    /// longer owned after reap), and a stale privileged signal
    /// must never target a possibly-reused process group. Both
    /// calls short-circuit to `AlreadyGone` without a syscall.
    signaling_revoked: bool,
    /// Set once `wait` reaps the child: the PID is no longer
    /// owned, so signaling it could hit an unrelated reuse.
    reaped: bool,
    /// Set once the reaper reports anything but a clean
    /// running/exited state (ECHILD, persistent EINTR): PID
    /// custody is lost, so no further numeric group signal may
    /// issue — even though the certification flag is clear.
    /// Fail closed as uncertain instead.
    reaper_error_seen: bool,
    /// Whether Positive cessation requires the payload sweep
    /// (copied from the launch config). The sweep exists for
    /// deployments whose payloads may daemonize out of the
    /// group while shedding every inherited fd; cooperative
    /// deployments never pay its cost.
    payload_sweep_required: bool,
    /// Candidate payload identities captured before the first
    /// fence signal. Enumeration after the signal would be
    /// blind: a dying intermediate reparents its daemon to
    /// init, and a ppid walk from the root no longer reaches it.
    captured_payloads: Option<Vec<payload::PayloadId>>,
    /// Set when payload enumeration is unavailable or fails:
    /// certification is withheld for this handle's lifetime
    /// (the downgrade path — FailedStop, never Positive).
    payload_enumeration_failed: bool,
    /// Set once a sweep pass finds zero live candidates and
    /// zero new discoveries. Only ever consulted when the sweep
    /// is required, and re-verified at the certification poll.
    payload_sweep_verified: bool,
    /// The child root's identity as captured pre-signal (pid +
    /// start marker). Rescans root their walks at identities,
    /// never raw pids: after reap, a raw root pid could name a
    /// reused unrelated process.
    root_payload: Option<payload::PayloadId>,
    /// Anchor of the current quiet window: set by the first
    /// conjunct-holding quiet pass, cleared by any live/new
    /// discovery. Verification requires a confirming quiet pass
    /// at least PAYLOAD_QUIET_WINDOW after this anchor.
    payload_quiet_since: Option<std::time::Instant>,
    /// No new sweep proof may complete after this instant
    /// (teardown sets it to start+bound at entry).
    proof_deadline: Option<std::time::Instant>,
    /// Test-only seam mirroring the signal probe's role: forces
    /// enumeration failure so the downgrade path is testable on
    /// platforms where enumeration works.
    #[cfg(test)]
    force_payload_enumeration_failure: bool,
    /// Test-only signal seam: when present, `terminate`/`kill`
    /// record (pgid, signal) here instead of issuing killpg, and
    /// report a canned `Signaled`. Lets ordering tests prove no
    /// numeric signal issues after custody is lost, without
    /// targeting any real unrelated process. Production builds
    /// have no such field and always issue the real signal
    /// (whose delivery is covered by live-group tests).
    #[cfg(test)]
    signal_probe: Option<std::sync::Mutex<Vec<(u32, libc::c_int)>>>,
    /// Read end of the containment pipe. The child (and every
    /// descendant that does not deliberately close unknown fds)
    /// holds the write end at [`CONTAINMENT_FD`] when free at
    /// spawn, else at the descriptor it opened, so EOF here
    /// means no live FD holder anywhere in the effect set.
    /// `None` where the enforcement backend is unavailable: the
    /// supervisor refuses to spawn there instead of observing
    /// without it.
    #[cfg(unix)]
    containment: Option<std::fs::File>,
}

impl std::fmt::Debug for SupervisedProcess {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter
            .debug_struct("SupervisedProcess")
            .field("pid", &self.child.id())
            .field("terminating", &self.terminating)
            .field("target_session", &self.target_session)
            .finish()
    }
}

impl SupervisedProcess {
    /// Launches the configured executable: argv[0] is the binary,
    /// then the supervisor-owned target/profile flags, then caller
    /// args. Stdin/stdout are piped for the JSON-RPC wire; stderr
    /// is inherited for child diagnostics. The child is isolated in
    /// its own process group so termination never touches the relay,
    /// plus the containment pipe whose EOF observes every live
    /// holder of the supervisor-provided write ends.
    ///
    /// # Trust boundary
    ///
    /// Enforced: group signals reach every in-group descendant
    /// process, and pipe EOF observes every holder of the
    /// supervisor-provided pipes; spawn refuses when the pipe
    /// cannot be installed. Every other fd a generation opens is
    /// held by a process that is itself group-contained — provided
    /// adapters do not detach (see the supervisor README author
    /// guide; the frozen contract already prohibits detach
    /// adapter-side). An escaped descendant is not signaled: it
    /// blocks certification via the containment hold instead.
    /// Not covered: effects already delegated outside the OS
    /// process set (files written, external RPCs) are neither
    /// observed nor retracted at retirement — higher layers
    /// account for them (resume import carries forward state,
    /// single-commit authority, unknown-outcome semantics for
    /// unacked attempts). Externally held resources are never
    /// auto-released. Uncertain observations fail closed
    /// (FailedStop), never certify.
    pub fn spawn(config: &AdapterSupervisorConfig) -> LaunchOutcome {
        if let Err(failure) = config.validate() {
            return LaunchOutcome::Refused(failure);
        }
        let mut command = Command::new(&config.executable);
        command
            .arg("--target")
            .arg(&config.target_session)
            .arg("--executable")
            .arg(&config.executable);
        for arg in &config.args {
            command.arg(arg);
        }
        for (key, value) in &config.env {
            command.env(key, value);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        isolate_process_group(&mut command);
        #[cfg(unix)]
        let containment = match ContainmentPipe::install(&mut command) {
            Ok(containment) => containment,
            Err(error) => {
                return LaunchOutcome::Refused(
                    TransportFailure::launch_permanent(
                        format!("containment pipe failed: {error}"),
                        None,
                    ),
                );
            },
        };
        match command.spawn() {
            Ok(child) => {
                #[cfg(unix)]
                let containment = containment.disarm_parent();
                LaunchOutcome::Launched(Self {
                    child,
                    terminating: false,
                    target_session: config.target_session.clone(),
                    signaling_revoked: false,
                    reaped: false,
                    reaper_error_seen: false,
                    payload_sweep_required: config.payload_sweep_required,
                    captured_payloads: None,
                    payload_enumeration_failed: false,
                    payload_sweep_verified: false,
                    root_payload: None,
                    payload_quiet_since: None,
                    proof_deadline: None,
                    #[cfg(test)]
                    force_payload_enumeration_failure: false,
                    #[cfg(test)]
                    signal_probe: None,
                    #[cfg(unix)]
                    containment,
                })
            },
            Err(error) => LaunchOutcome::Refused(classify_spawn_error(&error)),
        }
    }

    /// Takes the child's stdin for the framed writer. `None` once
    /// taken: one writer owns the pipe.
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    /// Takes the child's stdout for the frame reader. `None` once
    /// taken: one reader owns the pipe.
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    /// Takes the containment read end for the cessation
    /// observer. `None` once taken.
    #[cfg(unix)]
    pub fn take_containment(&mut self) -> Option<std::fs::File> {
        self.containment.take()
    }

    /// Takes the containment read end for the cessation
    /// observer. Unavailable without the enforcement backend:
    /// spawn already refuses there, so this is `None`.
    #[cfg(not(unix))]
    pub fn take_containment(&mut self) -> Option<std::fs::File> {
        None
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Out-of-band termination of the whole process group: SIGTERM
    /// first so a live child can die promptly, escalating to
    /// SIGKILL on the next fence step when it does not. Latched:
    /// a second call is a no-op. Returns how the signal landed so
    /// the caller can tell a signalled group from an already-gone
    /// one or an uncertain outcome — never silently discarded.
    /// Revoked or reaped handles never signal: they report
    /// `AlreadyGone` without a syscall, so a stale numeric PGID
    /// can never reach a reused group. A handle whose reaper
    /// errored reports `Uncertain` — custody may already be lost,
    /// so no numeric signal issues at all.
    pub fn terminate(&mut self) -> SignalOutcome {
        if self.signaling_revoked || self.reaped {
            return SignalOutcome::AlreadyGone;
        }
        // Single tri-state custody observation authorizes the
        // syscall: a failed observation refuses outright and is
        // never collapsed into a proceed decision, so no numeric
        // signal issues without PID custody. WNOWAIT keeps the
        // zombie (and PID ownership) through the poll.
        if self.observe_custody().is_none() {
            return SignalOutcome::Uncertain(
                "reaper error: PID custody lost".to_string(),
            );
        }
        // Capture the payload candidate set before any fence
        // signal issues: after the group signal, a dying
        // intermediate reparents its daemon to init and a
        // ppid walk can no longer reach it.
        self.capture_payloads();
        if self.terminating {
            return SignalOutcome::Signaled;
        }
        self.terminating = true;
        self.emit_signal(libc::SIGTERM)
    }

    /// Escalated termination for a child that ignored SIGTERM.
    /// Latched through the same flag: safe to call unconditionally
    /// after [`terminate`](Self::terminate). Returns how the
    /// signal landed, like [`terminate`](Self::terminate).
    /// Revoked, reaped, and custody-lost handles never signal
    /// (see above).
    pub fn kill(&mut self) -> SignalOutcome {
        if self.signaling_revoked || self.reaped {
            return SignalOutcome::AlreadyGone;
        }
        if self.observe_custody().is_none() {
            return SignalOutcome::Uncertain(
                "reaper error: PID custody lost".to_string(),
            );
        }
        self.capture_payloads();
        self.terminating = true;
        self.emit_signal(libc::SIGKILL)
    }

    /// Live PID-custody re-validation: `Some` (running or exited)
    /// when the reaper cleanly reports, `None` once a reaper
    /// error is seen or observed. Between this check and the
    /// group's signal there is no race to close under the
    /// owner module's exclusive-waiter premise — our child stays
    /// unreaped because only the owner reaps it, so an unreaped
    /// child pins its PID and the number cannot be recycled
    /// under us; a foreign waiter that reaps first surfaces as
    /// `None` and refuses instead. The check exists only to
    /// catch the already-reaped case (an external waiter freed
    /// the number), where signaling could hit a recycled group.
    /// This is the sole observation on the signal path: its
    /// result both authorizes the syscall and (via `None`)
    /// refuses it, so a failed observation can never fall
    /// through to a numeric signal.
    fn observe_custody(&mut self) -> Option<bool> {
        if self.reaper_error_seen {
            return None;
        }
        self.has_exited()
    }

    /// Emits one group signal: recorded on the test probe when
    /// installed (canned `Signaled`, no syscall), otherwise the
    /// real `killpg`. Gating above decides whether any signal
    /// may issue; this only decides how it is delivered.
    fn emit_signal(&mut self, signal: libc::c_int) -> SignalOutcome {
        #[cfg(test)]
        if let Some(probe) = self.signal_probe.as_ref() {
            probe
                .lock()
                .expect("signal probe poisoned")
                .push((self.child.id(), signal));
            return SignalOutcome::Signaled;
        }
        signal_group(self.child.id(), signal)
    }

    /// Installs (or removes, with `None`) the test-only signal
    /// probe. Production code never calls this.
    #[cfg(test)]
    pub(crate) fn set_signal_probe(
        &mut self,
        probe: Option<std::sync::Mutex<Vec<(u32, libc::c_int)>>>,
    ) {
        self.signal_probe = probe;
    }

    /// Permanently revokes out-of-band signaling for this handle.
    /// Called once cessation is certified (the group is proven
    /// empty, so no owned signal target remains) — after this,
    /// `terminate`/`kill` are `AlreadyGone` no-ops. There is no
    /// un-revoke: identifier ownership never comes back.
    pub fn revoke_signaling(&mut self) {
        self.signaling_revoked = true;
    }

    /// Non-blocking cessation observation that never reaps:
    /// `Some(true)` once the child has exited, `Some(false)`
    /// while it is still alive, `None` when the reaper itself
    /// errors (uncertain — callers must latch, never treat as
    /// pending). The exit check uses `waitid` with `WNOWAIT`,
    /// which reports the state while leaving an exited child as
    /// an unreaped zombie: the PID stays owned — the ownership
    /// anchor — through every later group signal, until the
    /// final [`wait`](Self::wait) reaps and revokes. (Plain
    /// `waitpid` cannot take `WNOWAIT` — the kernel rejects it
    /// with `EINVAL` — hence `waitid`.) Whether anything changed
    /// is read from `si_code` against a zeroed struct (untouched
    /// when nothing changed, `CLD_EXITED`/`KILLED`/`DUMPED` when
    /// the child terminated): `si_code` sits in the stable
    /// three-integer siginfo header on every target, unlike the
    /// payload fields whose offset varies by architecture. A
    /// retained exited leader still counts as a group member, so it correctly blocks
    /// the empty-group conjunct until reaped. Never blocks,
    /// never joins: the fence polls this on its own clock and
    /// gives up on its own bound.
    pub fn has_exited(&mut self) -> Option<bool> {
        if self.reaped {
            // We reaped it ourselves via wait(): it definitely
            // exited, and we hold the status. (Signaling stays
            // revoked — a reaped PID may be recycled.)
            return Some(true);
        }
        for _ in 0..4 {
            // SAFETY: waitid on our own child pid with WEXITED
            // (only terminations report); WNOWAIT reports without
            // reaping, so ownership — and the zombie that
            // reserves the PID — is preserved. Zeroed info reads
            // back si_pid == 0 when nothing changed.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let reported = unsafe {
                libc::waitid(
                    libc::P_PID,
                    self.child.id() as libc::id_t,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if reported == 0 {
                return Some(info.si_code != 0);
            }
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
            {
                continue;
            }
            // ECHILD (reaped elsewhere — custody lost) or any
            // other reaper failure: fail closed, never signal.
            self.reaper_error_seen = true;
            return None;
        }
        self.reaper_error_seen = true;
        None
    }

    /// Reaps the exit status. Blocks: call only after
    /// [`has_exited`](Self::has_exited) reports `Some(true)` or
    /// when teardown owns the wait. Returns the status for
    /// inscription. A successful reap ends PID ownership: the
    /// handle's signaling is revoked, since the numeric PID may
    /// be reused by an unrelated process afterwards.
    pub fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
        let status = self.child.wait();
        if status.is_ok() {
            self.reaped = true;
            self.signaling_revoked = true;
        }
        status
    }
}

#[cfg(unix)]
fn isolate_process_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

/// One containment pipe per spawned child: the parent keeps the
/// read end, the child inherits the write end at a fixed fd every
/// descendant receives unless it deliberately closes unknown fds.
/// The parent closes its write copy right after spawn, so EOF fires
/// exactly when no live holder remains. Group observation covers
/// the processes themselves; adapter authors must not detach (see
/// the supervisor README author guide) — a fully detached
/// descendant holds nothing observable. FIFO-backed: the path
/// itself carries no fd, so install creates nothing inheritable.
#[cfg(unix)]
struct ContainmentPipe {
    dir: Option<std::path::PathBuf>,
    read: Option<std::fs::File>,
}

#[cfg(unix)]
impl ContainmentPipe {
    /// Creates the FIFO rendezvous, opens the read end
    /// (O_CLOEXEC atomically, O_NONBLOCK so open never blocks),
    /// verifies its identity, and registers the child-side
    /// write-end open. The write end does not exist until the
    /// forked child opens it, so no thread anywhere can inherit a
    /// bare end. The Drop owner exists before the CString and
    /// pre_exec steps, so every later failure cleans up; the read
    /// end needs no extra flag-setting (already nonblocking).
    /// Fails closed: no rendezvous, no spawn.
    fn install(command: &mut Command) -> io::Result<Self> {
        let (dir, read, identity) = containment_pair()?;
        let pipe = Self {
            dir: Some(dir),
            read: Some(read),
        };
        pipe.register_child(command, identity)?;
        Ok(pipe)
    }

    /// Registers the child-side write-end open with an identity
    /// match: the child opens nonblocking (never hangs, even with
    /// no reader), fstats what it got, and refuses the spawn
    /// unless it is the same fifo the supervisor opened. Async-signal-safe:
    /// only syscalls on owned values, no allocation.
    fn register_child(
        &self,
        command: &mut Command,
        identity: FifoIdentity,
    ) -> io::Result<()> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::process::CommandExt;
        let fifo = self
            .dir
            .as_ref()
            .expect("registered before disarm")
            .join("contain.fifo");
        let path_cstr =
            CString::new(fifo.as_os_str().as_bytes()).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "containment path is not NUL-clean",
                )
            })?;
        // SAFETY: pre_exec runs post-fork in the child, which is
        // single-threaded: nothing else can fork there. open,
        // fstat, dup2, fcntl, and close are async-signal-safe; the
        // path is an owned NUL-terminated string; error mapping uses
        // raw OS codes, never allocating constructors.
        //
        // Verification gap, carried explicitly: the refusal paths
        // below are unit-covered through child_open_containment
        // (mismatch, non-fifo, missing path, no-reader open), but
        // no test drives a real forked child through a failing
        // pre_exec: production always holds a reader at spawn time,
        // and a swapped path cannot be arranged deterministically
        // without process-global sabotage. A failing child setup
        // surfaces as an ordinary bounded spawn refusal.
        unsafe {
            command.pre_exec(move || {
                let fd = child_open_containment(&path_cstr, &identity)
                    .map_err(io::Error::from_raw_os_error)?;
                // Target the conventional descriptor only when it
                // is known free. The spawn machinery's
                // error-reporting socket may hold it in the child
                // (lowest-free fd allocation), and overwriting any
                // occupied descriptor would swallow exec-failure
                // reporting, surfacing as a spurious successful
                // spawn of a child that exits at once. On
                // collision the verified writer simply stays where
                // it opened; EOF observation is identical at any
                // inheritable fd number.
                let probe = libc::fcntl(CONTAINMENT_FD, libc::F_GETFD);
                let vacant = probe < 0
                    && io::Error::last_os_error().raw_os_error()
                        == Some(libc::EBADF);
                let placed = if fd == CONTAINMENT_FD {
                    fd
                } else if vacant && libc::dup2(fd, CONTAINMENT_FD) >= 0 {
                    // Best-effort: the dup already holds the write
                    // end, so a failed close changes nothing
                    // observable.
                    let _ = libc::close(fd);
                    CONTAINMENT_FD
                } else {
                    // Occupied, probe ambiguous, or placement
                    // unavailable (e.g. descriptor limit at or
                    // below the target): retain the verified
                    // writer where it opened.
                    fd
                };
                let flags = libc::fcntl(placed, libc::F_GETFD);
                if flags < 0
                    || libc::fcntl(
                        placed,
                        libc::F_SETFD,
                        flags & !libc::FD_CLOEXEC,
                    ) < 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(())
    }

    /// Unlinks the rendezvous path (best-effort; the inode stays
    /// alive through the open ends) and hands over the read end.
    /// On spawn failure the whole setup drops closed and unlinked
    /// here instead.
    fn disarm_parent(mut self) -> Option<std::fs::File> {
        self.unlink();
        self.read.take()
    }

    fn unlink(&mut self) {
        if let Some(dir) = self.dir.take() {
            let _ = std::fs::remove_file(dir.join("contain.fifo"));
            let _ = std::fs::remove_dir(&dir);
        }
    }
}

#[cfg(unix)]
impl Drop for ContainmentPipe {
    fn drop(&mut self) {
        self.unlink();
    }
}

#[cfg(not(unix))]
fn isolate_process_group(_command: &mut Command) {}

/// How an out-of-band signal landed. Only [`Signaled`](Self::Signaled)
/// and [`AlreadyGone`](Self::AlreadyGone) are observations;
/// [`Uncertain`](Self::Uncertain) never counts toward cessation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignalOutcome {
    /// The signal was delivered to a live group.
    Signaled,
    /// No such group: already gone.
    AlreadyGone,
    /// The signal outcome could not be established.
    Uncertain(String),
}

/// Whether a process group has any live members, via a null
/// signal that kills nothing. `Some(true)` means no such group
/// (empty); `Some(false)` means members exist; `None` is
/// uncertain. XNU answers EPERM — not ESRCH — for a group whose
/// members are all unreaped zombies, where Linux reports the
/// group present: EPERM still proves the group exists, so it is
/// not empty, and the retained zombie keeps blocking until
/// reaped, exactly as on Linux. Group escape (a descendant that
/// re-setsids out of the group) is outside this observation:
/// with no pipe FD held it is invisible, and the supervisor
/// treats unprovable cessation as failed/stopped rather than
/// certifying it.
#[cfg(unix)]
pub fn process_group_empty(child_pid: u32) -> Option<bool> {
    let group = child_pid as libc::pid_t;
    let result = unsafe { libc::killpg(group, 0) };
    if result == 0 {
        return Some(false);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        return Some(true);
    }
    if error.raw_os_error() == Some(libc::EPERM) {
        return Some(false);
    }
    None
}

/// Signals the whole process group so every in-group descendant
/// receives it, not just the direct child. Returns how the signal
/// landed; discarding it would turn an unproven kill into
/// certified cessation. A denial stays `Uncertain` even when the
/// leader already exited: XNU reports EPERM for a zombie-only
/// group, but the same errno can refuse a live member through
/// MAC policy, so EPERM establishes no delivery and no
/// zombie-only shape — only the owner's reap-and-recheck
/// completes the proof.
#[cfg(unix)]
fn signal_group(child_pid: u32, signal: libc::c_int) -> SignalOutcome {
    let group = child_pid as libc::pid_t;
    let result = unsafe {
        // Negative pid targets the group the child leads (process_group(0)).
        libc::killpg(group, signal)
    };
    if result == 0 {
        return SignalOutcome::Signaled;
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        SignalOutcome::AlreadyGone
    } else {
        SignalOutcome::Uncertain(error.to_string())
    }
}

#[cfg(not(unix))]
fn signal_group(_child_pid: u32, _signal: i32) -> SignalOutcome {
    SignalOutcome::Uncertain("process groups unsupported".to_string())
}

#[cfg(test)]
mod tests;
