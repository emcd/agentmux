//! Tmux effect boundary: one privately-owned tmux server per
//! adapter instance, one session for the bound target.
//!
//! Spawn owns the effect set: `tmux -S <private socket> new-session`
//! runs the initial command as a child of the tmux server, which is
//! a foreground child of the adapter inside its process group, so
//! the supervisor's group fence reaches the server and the pane
//! payloads that remain in that group. A payload that sheds the
//! group itself (setsid/daemonizing pane command) escapes that
//! proof — see the cessation-evidence scope in `supervise.rs`.
//! Clean shutdown kills the private server outright; no session is
//! shared, adopted, or resumed.
//!
//! Submit writes the unit's bytes through the paste path the
//! in-process tmux transport uses (bracketed body, unbracketed CR
//! submit only when the unit ends in a line terminator), and honors
//! the same evidence rule: a unit the pane accepts without a
//! terminator reports `SubmissionUnknown`, never `Submitted`.

use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use crate::adapter::backend::{
    EffectBoundary, LiveEntry, SnapshotPoll, SubmitMember, SubmitTurn,
    terminal_write_evidence,
};
use crate::adapter::submit::{OutcomeLiteral, outcome_for_attempt};
use crate::tmux::pane::{
    TmuxInvocationOwner, TmuxInvocationSlot, capture_pane_tail_lines,
    inject_literal_bytes, publish_tmux_invocations,
    resolve_active_pane_target, run_tmux_command,
    terminate_published_invocation,
};

/// Creates a private directory for one tmux server with atomically
/// enforced `0700` ownership: exclusive creation at mode `0700`
/// (no window where the directory exists at a looser mode), then
/// mode verification — anything else is refused and removed.
/// Falls back to `/tmp` when `TMPDIR` is empty or relative. No
/// other owner can plant or replace the socket inside.
fn private_socket_dir(prefix: &str, id: u64) -> Result<PathBuf, String> {
    let mut base = std::env::temp_dir();
    if base.as_os_str().is_empty() || base.is_relative() {
        base = PathBuf::from("/tmp");
    }
    let mut attempt = 0u32;
    loop {
        let dir = base
            .join(format!("{prefix}-{}-{id}-{attempt}", std::process::id()));
        let created = {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                std::fs::DirBuilder::new().mode(0o700).create(&dir)
            }
            #[cfg(not(unix))]
            {
                std::fs::create_dir(&dir)
            }
        };
        match created {
            Ok(()) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let locked_down = matches!(
                        std::fs::metadata(&dir).map(|metadata| {
                            metadata.permissions().mode() & 0o777
                        }),
                        Ok(0o700)
                    );
                    if !locked_down {
                        let _ = std::fs::remove_dir(&dir);
                        return Err("tmux private dir not exclusively owned"
                            .to_string());
                    }
                }
                return Ok(dir);
            },
            Err(error)
                if error.kind() == std::io::ErrorKind::AlreadyExists
                    && attempt < 100 =>
            {
                attempt += 1;
            },
            Err(cause) => {
                return Err(format!("tmux private dir unavailable: {cause}"));
            },
        }
    }
}

/// Removes an owned private directory, ignoring the result —
/// teardown is best-effort by contract.
fn cleanup_dir(own_dir: &Option<PathBuf>) {
    if let Some(dir) = own_dir {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Reaps a directly-owned server child that has not been observed
/// reaped: SIGKILL by std handle, then a bounded wait. Refusal
/// teardown only — never addressed to any socket path.
fn reap_server(server: &mut Child) {
    let _ = server.kill();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match server.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => {
                if Instant::now() >= deadline {
                    return;
                }
            },
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A privately-owned tmux server hosting one bound target session.
/// The server runs in the foreground as a child of the adapter so it
/// stays inside the supervisor's process group: out-of-band fence
/// signals reach it and everything under it, which a daemonized
/// server would escape.
pub struct TmuxBackend {
    server: Mutex<Option<Child>>,
    socket: PathBuf,
    own_dir: Option<PathBuf>,
    /// Live per-call invocation owners: every submit/look effect
    /// registers its own owner for its duration (see
    /// `with_invocation_custody`), so concurrent calls never share
    /// the single-child slot and overwrite each other's custody.
    /// Teardown latches every registered owner; the sweep excludes
    /// every published pid.
    invocations: Mutex<Vec<TmuxInvocationSlot>>,
    /// Set once the server child was observed exited, never
    /// cleared: cleanup completion, distinct from lost custody.
    server_exited: AtomicBool,
    /// Set once numeric signaling is revoked (observed exit or
    /// wait error), never cleared.
    server_revoked: AtomicBool,
    session: String,
    target: String,
    live: AtomicBool,
}

impl TmuxBackend {
    /// Spawns a private tmux server and one detached session running
    /// `command` in `directory`. Fails closed when the pane cannot be
    /// resolved afterwards — including when tmux resolves the name to
    /// a stranger's pane.
    ///
    /// `directory` is canonicalized: tmux resolves a relative start
    /// command against the session directory, not the caller, so the
    /// directory must exist and be unambiguous. `command` passes
    /// through verbatim (a shell snippet or an absolute path both
    /// run; a relative script path resolves against `directory`).
    ///
    /// Ownership proof, in order: the socket lives in a fresh
    /// exclusively-created 0700 directory (no other owner can plant
    /// or replace the path); our forked server child is still alive
    /// when the socket appears (a failed bind is refused, never
    /// inherited); the session resolve confirms it serves our
    /// target. Any step failing tears everything down, including
    /// the private directory.
    ///
    /// # Errors
    ///
    /// Returns a reason when the server, session, or pane cannot be
    /// established.
    pub fn spawn(
        session: &str,
        directory: &str,
        command: &str,
    ) -> Result<Self, String> {
        // Canonicalize before allocating anything: a bad directory
        // must fail without leaking the private dir behind it.
        let directory = std::fs::canonicalize(directory)
            .map_err(|cause| format!("tmux directory invalid: {cause}"))?;
        if directory.to_str().is_none() {
            return Err("tmux directory is not valid unicode".to_string());
        }
        // Exclusive ownership by construction: a fresh private
        // directory (atomically 0700, exclusive create) holds the
        // socket, so no other owner can plant or replace the path.
        // The server that binds it is ours: it is our direct child,
        // verified still-live before any client operation, and the
        // session resolve confirms it serves our target.
        static SOCKET_COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = SOCKET_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = private_socket_dir("adapter-tmux", id)?;
        let socket = dir.join("tmux.sock");
        Self::spawn_inner(Some(dir), &socket, session, &directory, command)
    }

    /// The `new-session` client argv. Payload environment is NOT
    /// carried here: entries ride the dedicated server's own
    /// environment (see `spawn_inner`), so no payload value ever
    /// appears in any client's argv.
    fn new_session_args(
        session: &str,
        directory: &str,
        command: &str,
    ) -> Vec<String> {
        vec![
            "new-session".to_string(),
            "-d".to_string(),
            "-s".to_string(),
            session.to_string(),
            "-c".to_string(),
            directory.to_string(),
            command.to_string(),
        ]
    }

    fn spawn_inner(
        own_dir: Option<PathBuf>,
        socket: &Path,
        session: &str,
        directory: &Path,
        command: &str,
    ) -> Result<Self, String> {
        let directory = directory
            .to_str()
            .expect("canonical directory validated by caller");
        // Foreground server, owned by this process: `new-session`
        // daemonizes out of the supervisor's process group, which
        // would defeat out-of-band cessation proof. A foreground
        // server (`-D`, no session command) stays in the group, so
        // fence SIGTERM/SIGKILL reaches the server and everything
        // under it; the session is created with a second client.
        let mut server = match std::process::Command::new("tmux")
            .arg("-D")
            .arg("-S")
            .arg(socket)
            .env_remove(crate::protocol::PAYLOAD_ENVIRONMENT_VARIABLE)
            .envs(
                super::payload_environment()
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str())),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(server) => server,
            Err(cause) => {
                cleanup_dir(&own_dir);
                return Err(format!("tmux server spawn failed: {cause}"));
            },
        };
        // Ownership is proven before any client operation: the
        // socket appears in our exclusive directory AND our server
        // child is still alive in the same observation. Anything
        // else — exit, error, timeout — tears down by direct-child
        // reap only, never by addressing the socket path.
        let started = Instant::now();
        loop {
            match server.try_wait() {
                Ok(Some(status)) => {
                    cleanup_dir(&own_dir);
                    return Err(format!(
                        "tmux server exited during startup: {status}"
                    ));
                },
                Ok(None) => {
                    if socket.exists() {
                        break;
                    }
                },
                Err(cause) => {
                    reap_server(&mut server);
                    cleanup_dir(&own_dir);
                    return Err(format!(
                        "cannot verify tmux server startup: {cause}"
                    ));
                },
            }
            if started.elapsed() > Duration::from_secs(10) {
                reap_server(&mut server);
                cleanup_dir(&own_dir);
                return Err(
                    "tmux server did not publish its socket".to_string()
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let new_session_args =
            Self::new_session_args(session, directory, command);
        let spawned = run_tmux_command(socket, &new_session_args)
            .map_err(|cause| format!("tmux new-session failed: {cause}"));
        if let Err(cause) = spawned {
            reap_server(&mut server);
            cleanup_dir(&own_dir);
            return Err(cause);
        }
        // Ownership re-verified after the session call: our child
        // must still be the live server answering this socket. If it
        // died in the window, whoever responds now is not ours —
        // refuse without touching anything (no kill-server, no
        // unlink: both could name a stranger).
        match server.try_wait() {
            Ok(None) => {},
            Ok(Some(status)) => {
                cleanup_dir(&own_dir);
                return Err(format!(
                    "tmux server died during bind, refusing unowned socket: {status}"
                ));
            },
            Err(_) => {
                reap_server(&mut server);
                cleanup_dir(&own_dir);
                return Err("cannot verify tmux server ownership, refusing"
                    .to_string());
            },
        }
        // Fail closed on cross-session misdelivery: a name that
        // matches no session may resolve into a same-named window
        // elsewhere, and writing there would attribute a stranger's
        // pane to this target.
        if let Err(cause) = resolve_active_pane_target(socket, session) {
            reap_server(&mut server);
            cleanup_dir(&own_dir);
            return Err(format!("tmux session failed to resolve: {cause}"));
        }
        Ok(Self {
            server: Mutex::new(Some(server)),
            socket: socket.to_path_buf(),
            own_dir,
            invocations: Mutex::new(Vec::new()),
            server_exited: AtomicBool::new(false),
            server_revoked: AtomicBool::new(false),
            session: session.to_string(),
            target: session.to_string(),
            live: AtomicBool::new(true),
        })
    }

    /// Tears down the private server: `kill-server` through the
    /// socket first so sessions end orderly, then the server child
    /// itself, then our private directory. Ownership was proven at
    /// spawn (exclusive dir, live verified child), so addressing
    /// the socket here names our server. Best effort throughout:
    /// the supervisor's out-of-band group enforcement is the
    /// backstop, and the server may already be gone.
    pub fn shutdown(&self) {
        let _ = self.teardown();
    }

    /// Stops the effect set without unlinking anything: orderly
    /// session end, then the server child itself — but never a
    /// kill syscall after an exit has been observed: an observed
    /// reap retires the numeric identity first, and a child that
    /// survives the bounded wait goes back into its slot (never
    /// dropped untracked), still counted as incomplete cleanup.
    pub fn kill_tree(&self) {
        let _guard = crate::adapter_backends::supervise::teardown_guard();
        self.kill_tree_locked();
    }

    /// Instance-confined teardown under the supervision write
    /// guard: admission closes first, in-flight invocations latch
    /// to terminate, the direct server is reaped (before
    /// quiescence, since parked clients drain on server-held
    /// pipes), then the orderly kill path runs under the guard.
    /// Returns true only when the direct child was observed
    /// exited. This never sweeps the process: routine library
    /// shutdown/drop touches only this instance's handles. The
    /// process-wide stray sweep belongs to the dedicated adapter
    /// executable, which owns the whole process by construction.
    pub fn teardown(&self) -> bool {
        // Admission closes and in-flight invocations are latched
        // to terminate BEFORE quiescence: a parked client reap
        // loop kills its own client on the latch and releases the
        // invocation guard, so the write guard below is reached in
        // bounded time without anyone being artificially released.
        self.live.store(false, Ordering::SeqCst);
        self.terminate_all_invocations();
        // Direct reap BEFORE quiescence: a parked invocation may
        // be blocked on pipes the server holds (tmux passes client
        // fds to the server), so killing the client alone never
        // EOFs its drain. Killing the server releases every such
        // pipe, the invocation returns and releases the read
        // guard, and only then is the write guard reachable.
        self.reap_direct();
        let _guard = crate::adapter_backends::supervise::teardown_guard();
        self.kill_tree_locked();
        if let Some(dir) = self.own_dir.as_ref() {
            let _ = std::fs::remove_file(&self.socket);
            let _ = std::fs::remove_dir_all(dir);
        }
        self.cleanup_complete()
    }

    /// Reaps the direct server child without any client operation:
    /// observed-exit first (no kill syscall after), then SIGKILL
    /// and a bounded completion wait. Runs before the teardown
    /// write guard so parked invocations unblock by server death.
    fn reap_direct(&self) {
        let mut guard = match self.server.lock() {
            Ok(guard) => guard,
            Err(_) => return,
        };
        let Some(server) = guard.as_mut() else {
            return;
        };
        match server.try_wait() {
            Ok(Some(_)) => {
                self.server_exited.store(true, Ordering::Release);
                self.server_revoked.store(true, Ordering::Release);
                return;
            },
            Err(_) => {
                self.server_revoked.store(true, Ordering::Release);
                return;
            },
            Ok(None) => {},
        }
        let _ = server.kill();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match server.try_wait() {
                Ok(Some(_)) => {
                    self.server_exited.store(true, Ordering::Release);
                    self.server_revoked.store(true, Ordering::Release);
                    return;
                },
                Err(_) => {
                    self.server_revoked.store(true, Ordering::Release);
                    return;
                },
                Ok(None) => {
                    if Instant::now() >= deadline {
                        return;
                    }
                },
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn kill_tree_locked(&self) {
        let already_reaped = {
            let mut guard = match self.server.lock() {
                Ok(guard) => guard,
                Err(_) => return,
            };
            match guard.as_mut() {
                Some(server) => match server.try_wait() {
                    Ok(Some(_)) => {
                        self.server_exited.store(true, Ordering::Release);
                        self.server_revoked.store(true, Ordering::Release);
                        true
                    },
                    Err(_) => {
                        self.server_revoked.store(true, Ordering::Release);
                        true
                    },
                    Ok(None) => false,
                },
                None => true,
            }
        };
        if already_reaped {
            return;
        }
        let _ = self.with_invocation_custody(|| {
            run_tmux_command(&self.socket, &["kill-server"])
        });
        if let Ok(mut guard) = self.server.lock()
            && let Some(mut server) = guard.take()
        {
            match server.try_wait() {
                Ok(Some(_)) => {
                    // Observed reaped under the lock above or in
                    // the window since: no kill syscall follows.
                    self.server_exited.store(true, Ordering::Release);
                    self.server_revoked.store(true, Ordering::Release);
                },
                Err(_) => {
                    self.server_revoked.store(true, Ordering::Release);
                },
                Ok(None) => {
                    let _ = server.kill();
                    let deadline = Instant::now() + Duration::from_secs(2);
                    let mut exited = false;
                    loop {
                        match server.try_wait() {
                            Ok(Some(_)) => {
                                exited = true;
                                break;
                            },
                            Err(_) => {
                                self.server_revoked
                                    .store(true, Ordering::Release);
                                break;
                            },
                            Ok(None) => {
                                if Instant::now() >= deadline {
                                    break;
                                }
                            },
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    if exited {
                        self.server_exited.store(true, Ordering::Release);
                        self.server_revoked.store(true, Ordering::Release);
                    } else if self.server_revoked.load(Ordering::Acquire) {
                        // Lost custody: handle is retained below so
                        // the pid stays positively owned for sweep
                        // exclusion, but completion stays false.
                        *guard = Some(server);
                    } else {
                        // Survived the bound: retain the handle so
                        // the child stays tracked and cleanup stays
                        // visibly incomplete instead of leaking a
                        // live, unowned server.
                        *guard = Some(server);
                    }
                },
            }
        }
    }

    /// True only when the server child was observed exited.
    /// A sent kill is not completion, and lost custody (wait
    /// error) is not completion either.
    pub fn cleanup_complete(&self) -> bool {
        if self.server_exited.load(Ordering::Acquire) {
            return true;
        }
        let Ok(mut guard) = self.server.lock() else {
            return false;
        };
        let Some(server) = guard.as_mut() else {
            return self.server_exited.load(Ordering::Acquire);
        };
        match server.try_wait() {
            Ok(Some(_)) => {
                self.server_exited.store(true, Ordering::Release);
                self.server_revoked.store(true, Ordering::Release);
                true
            },
            Err(_) => {
                self.server_revoked.store(true, Ordering::Release);
                false
            },
            Ok(None) => false,
        }
    }

    /// Pids the supervision sweep must leave alone: the server
    /// child plus any published tmux client invocation.
    /// `None` when either cannot be positively established
    /// (poisoned lock): the sweep must wait, never guess.
    pub fn sweep_exclusions(&self) -> Option<Vec<u32>> {
        // Direct child, read under its own lock: poison is Unknown
        // (outer None), never collapsed to absent. A wait error
        // still positively identifies the owned pid (the handle
        // knows it), so exclusion stands while completion does not.
        let direct = {
            let mut guard = self.server.lock().ok()?;
            match guard.as_mut() {
                Some(child) => match child.try_wait() {
                    Ok(None) => Some(child.id()),
                    Ok(Some(_)) => {
                        self.server_exited.store(true, Ordering::Release);
                        self.server_revoked.store(true, Ordering::Release);
                        None
                    },
                    Err(_) => {
                        self.server_revoked.store(true, Ordering::Release);
                        Some(child.id())
                    },
                },
                None => None,
            }
        };
        let mut excluded = Vec::new();
        if let Some(pid) = direct {
            excluded.push(pid);
        }
        // Every registered per-call owner: any owner whose pid
        // cannot be positively read (poisoned) makes the whole
        // set unknown — never guess past a live invocation.
        let owners = {
            let held = self.invocations.lock().ok()?;
            held.clone()
        };
        for owner in &owners {
            if let Some(pid) = owner.invocation_pid()? {
                excluded.push(pid);
            }
        }
        Some(excluded)
    }

    /// Reports whether the backend still owns a live session.
    #[must_use]
    pub fn is_live(&self) -> bool {
        self.live.load(Ordering::SeqCst)
    }

    /// The direct server child's pid for sweep exclusion, if it is
    /// still unreaped. The sweep never signals excluded pids (the
    /// backend owns them); a reaped child drops out of the set, so
    /// a recycled pid is never shielded by a stale entry.
    pub fn direct_pid(&self) -> Option<u32> {
        let mut guard = self.server.lock().ok()?;
        let child = guard.as_mut()?;
        match child.try_wait() {
            Ok(None) => Some(child.id()),
            Ok(Some(_)) => {
                self.server_exited.store(true, Ordering::Release);
                self.server_revoked.store(true, Ordering::Release);
                None
            },
            Err(_) => {
                self.server_revoked.store(true, Ordering::Release);
                Some(child.id())
            },
        }
    }

    /// Runs one effect call under fresh per-call invocation
    /// custody: registers a new owner, publishes it on this
    /// thread (tmux clients spawned here then have a named wait
    /// owner teardown can latch-terminate), runs the effect, and
    /// unregisters. Per-call owners keep concurrent effects —
    /// a submit on its worker thread, a look on the dispatch
    /// thread — from overwriting each other's single-child slot;
    /// sequential invocations within one call reuse its owner
    /// safely because each reap clears the slot before the next
    /// record.
    fn with_invocation_custody<R>(&self, effect: impl FnOnce() -> R) -> R {
        let owner: TmuxInvocationSlot =
            std::sync::Arc::new(TmuxInvocationOwner::default());
        {
            let mut held = self
                .invocations
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            held.push(std::sync::Arc::clone(&owner));
        }
        publish_tmux_invocations(std::sync::Arc::clone(&owner));
        let result = effect();
        {
            let mut held = self
                .invocations
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            held.retain(|slot| !std::sync::Arc::ptr_eq(slot, &owner));
        }
        result
    }

    /// Latches termination on every currently-registered
    /// invocation owner: parked clients on any effect thread are
    /// killed by their own reap loops, releasing the invocation
    /// guard teardown waits on.
    fn terminate_all_invocations(&self) {
        let owners = {
            let held = self
                .invocations
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            held.clone()
        };
        for owner in &owners {
            terminate_published_invocation(owner);
        }
    }

    /// The private socket path (for diagnostics and tests).
    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    fn resolve_pane(&self) -> Result<String, String> {
        if !self.is_live() {
            return Err("tmux backend is shut down".to_string());
        }
        resolve_active_pane_target(&self.socket, &self.session)
    }
}

impl Drop for TmuxBackend {
    fn drop(&mut self) {
        let _ = self.teardown();
    }
}

impl EffectBoundary for TmuxBackend {
    fn submit(
        &self,
        _correlation: &str,
        members: &[SubmitMember],
    ) -> SubmitTurn {
        // Per-call invocation custody is established HERE, on the
        // calling thread — which on the live path is the submit
        // worker, never the constructing thread. Without it the
        // paste clients publish to nobody and teardown cannot
        // latch a parked one.
        self.with_invocation_custody(|| self.submit_inner(members))
    }

    fn poll_snapshot(
        &self,
        target: &str,
        anchor_ms: u64,
        now_ms: u64,
    ) -> SnapshotPoll {
        self.with_invocation_custody(|| {
            self.poll_snapshot_inner(target, anchor_ms, now_ms)
        })
    }
}

impl TmuxBackend {
    fn submit_inner(&self, members: &[SubmitMember]) -> SubmitTurn {
        if !self.is_live() {
            return SubmitTurn {
                ack: OutcomeLiteral::TransportUnavailable,
                choice: None,
            };
        }
        // Invocation guard: teardown (write) waits for this whole
        // spawn-to-reap span; the live recheck in resolve_pane
        // closes any submit that arrived while teardown ran.
        let _invocation =
            crate::adapter_backends::supervise::invocation_guard();
        let unit: Vec<u8> = members
            .iter()
            .flat_map(|member| member.payload.iter().copied())
            .collect();
        let pane = match self.resolve_pane() {
            Ok(pane) => pane,
            Err(_) => {
                // No pane exists to accept the write: provably
                // nothing was delivered.
                return SubmitTurn {
                    ack: OutcomeLiteral::TransportUnavailable,
                    choice: None,
                };
            },
        };
        // Mirror the in-process paste path: the body goes bracketed
        // so multi-line content cannot submit early, and a trailing
        // newline submits as one unbracketed CR. A unit without a
        // terminator pastes its body with no submit. Bytes travel
        // verbatim — never lossy-decoded — so the evidence category
        // always describes the bytes the pane actually received.
        let (body, append_enter) = match unit.last() {
            Some(b'\n') => (&unit[..unit.len() - 1], true),
            _ => (&unit[..], false),
        };
        let write_ok = inject_literal_bytes(
            &self.socket,
            pane.as_str(),
            body,
            append_enter,
        )
        .is_ok();
        let (outcome, _) =
            outcome_for_attempt(terminal_write_evidence(write_ok, &unit));
        SubmitTurn {
            ack: outcome,
            choice: None,
        }
    }

    fn poll_snapshot_inner(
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
        if !self.is_live() {
            return SnapshotPoll::Unavailable {
                reason: "tmux_adapter_shutting_down",
            };
        }
        let _invocation =
            crate::adapter_backends::supervise::invocation_guard();
        let pane = match self.resolve_pane() {
            Ok(pane) => pane,
            Err(_) => {
                return SnapshotPoll::Unavailable {
                    reason: "tmux_pane_unavailable",
                };
            },
        };
        match capture_pane_tail_lines(&self.socket, pane.as_str(), 200) {
            Ok(lines) => SnapshotPoll::Available(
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
            Err(_) => SnapshotPoll::Unavailable {
                reason: "tmux_pane_unavailable",
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::TmuxBackend;

    /// Payload entries never ride the client argv: the dedicated
    /// server's own environment carries them to the pane, so no
    /// `-e KEY=value` (and no payload value at all) appears here.
    #[test]
    fn new_session_args_carry_no_payload_environment() {
        let args =
            TmuxBackend::new_session_args("sess", "/work dir", "sleep 30");
        assert_eq!(
            args,
            [
                "new-session",
                "-d",
                "-s",
                "sess",
                "-c",
                "/work dir",
                "sleep 30",
            ]
        );
        assert!(
            !args.iter().any(|arg| arg == "-e"),
            "no environment flags in client argv: {args:?}"
        );
    }
}
