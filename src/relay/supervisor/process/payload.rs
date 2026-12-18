//! Payload enumeration for the daemonizing-payload sweep.
//!
//! A snapshot reads the process table once (Linux `/proc`, macOS
//! libproc) into parent/start/zombie facts keyed by pid. Descendant
//! walks run over the snapshot, never over live re-reads, so one
//! sweep pass reasons about one consistent table. Enumeration is
//! fail-closed at the edges: a process that exits mid-scan is
//! simply absent, but any other unreadable row, parse failure, or
//! failed lookup makes the whole snapshot `None` — incomplete
//! evidence must downgrade, never certify. Process names may
//! contain non-UTF-8 bytes, so Linux rows are parsed as bytes and
//! only the ASCII fields after the comm parent\-hesis are decoded.

use std::collections::{HashMap, HashSet};

use super::SignalOutcome;
use super::SupervisedProcess;

/// One payload process identity: pid plus a platform start marker
/// (Linux `/proc` starttime ticks; macOS start time in
/// microseconds). The marker is what makes a captured pid safe to
/// reason about later: a reused pid carries a different marker
/// and is treated as a different (already-gone) process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PayloadId {
    pub(crate) pid: u32,
    pub(crate) started: u64,
}

/// Elapsed interval a quiet window must span, anchored at the
/// first conjunct-holding quiet pass.
pub(crate) const PAYLOAD_QUIET_WINDOW: std::time::Duration =
    std::time::Duration::from_millis(100);

/// Outcome of one sweep pass over the captured candidate set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PayloadSweepOutcome {
    /// The deployment does not require a sweep.
    NotRequired,
    /// Live candidates remain (or new ones appeared): keep
    /// sweeping on the caller's poll cadence.
    Pending,
    /// Consecutive quiet passes (zero live, zero new) completed
    /// the required quiet window.
    Quiet,
    /// Enumeration is incomplete or unavailable: certification is
    /// withheld permanently for this handle (downgrade).
    Failed,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PayloadInfo {
    pub(crate) ppid: u32,
    pub(crate) started: u64,
    pub(crate) zombie: bool,
}

/// A point-in-time process table.
#[derive(Debug)]
pub(crate) struct ProcessSnapshot {
    by_pid: HashMap<u32, PayloadInfo>,
}

impl ProcessSnapshot {
    /// The identity of a pid as of this snapshot, if present.
    pub(crate) fn identity_of(&self, pid: u32) -> Option<PayloadId> {
        self.by_pid.get(&pid).map(|info| PayloadId {
            pid,
            started: info.started,
        })
    }

    /// Descendants of any root identity, post-order (children
    /// before parents), excluding the roots themselves. Roots are
    /// matched by full identity (pid + start marker): a root whose
    /// marker no longer matches is gone (its pid may since have
    /// been reused) and contributes no walk. Post-order is the
    /// sweep's kill order: leaves die before the parents that
    /// would otherwise reparent them out of reach.
    pub(crate) fn descendants_of(
        &self,
        roots: &[PayloadId],
    ) -> Vec<PayloadId> {
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for (pid, info) in &self.by_pid {
            children.entry(info.ppid).or_default().push(*pid);
        }
        for siblings in children.values_mut() {
            siblings.sort_unstable();
        }
        let mut visited: HashSet<u32> = HashSet::new();
        let mut out: Vec<PayloadId> = Vec::new();
        for root in roots {
            // Identity gate: only walk a root still present with
            // its captured start marker.
            if !matches!(
                self.by_pid.get(&root.pid),
                Some(info) if info.started == root.started
            ) {
                continue;
            }
            let mut stack: Vec<(u32, bool)> = vec![(root.pid, false)];
            while let Some((pid, expanded)) = stack.pop() {
                if expanded {
                    if pid != root.pid
                        && let Some(info) = self.by_pid.get(&pid)
                    {
                        out.push(PayloadId {
                            pid,
                            started: info.started,
                        });
                    }
                    continue;
                }
                if !visited.insert(pid) {
                    continue;
                }
                stack.push((pid, true));
                if let Some(kids) = children.get(&pid) {
                    for kid in kids.iter().rev() {
                        stack.push((*kid, false));
                    }
                }
            }
        }
        out
    }

    /// Whether a captured identity is a live, non-zombie process
    /// with the captured start marker. A zombie is dead for effect
    /// purposes (its fds closed at exit); a marker mismatch means
    /// the captured process is gone and the pid was reused.
    pub(crate) fn payload_alive(&self, id: &PayloadId) -> bool {
        matches!(
            self.by_pid.get(&id.pid),
            Some(info)
                if info.started == id.started && !info.zombie
        )
    }
}

/// Reads one process-table snapshot, or `None` where the platform
/// cannot enumerate completely (the caller must downgrade, never
/// guess from a partial table).
pub(crate) fn process_snapshot() -> Option<ProcessSnapshot> {
    #[cfg(target_os = "linux")]
    {
        linux_snapshot()
    }
    #[cfg(target_os = "macos")]
    {
        macos_snapshot()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// The current identity of a pid (any state, zombie included),
/// or `None` where enumeration is unavailable or the pid absent.
#[cfg(test)]
pub(crate) fn payload_identity(pid: u32) -> Option<PayloadId> {
    process_snapshot()?.identity_of(pid)
}

/// Descendants of the given root identities in a fresh snapshot,
/// or `None` where enumeration is incomplete/unavailable.
#[cfg(test)]
pub(crate) fn enumerate_descendants(
    roots: &[PayloadId],
) -> Option<Vec<PayloadId>> {
    process_snapshot().map(|snapshot| snapshot.descendants_of(roots))
}

/// SIGKILLs one captured payload by direct pid — never the group,
/// so no recycled PGID can be hit and no bystander group member
/// is signaled. Identity is pinned before it is verified: on
/// Linux the pidfd is opened FIRST (it pins the original process
/// for the fd lifetime), the start marker is then re-validated,
/// and only then is the signal sent through the pin — a pid
/// reused in between can never be hit, because the marker check
/// against the pinned process's /proc row mismatches. Where no
/// stable identity carrier exists (non-Linux Unix, other Linux
/// arches, pidfd unavailable), the kill refuses Uncertain:
/// fail closed, never a numeric kill on a check-to-use gap.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub(crate) fn kill_payload_verified(id: &PayloadId) -> SignalOutcome {
    // SAFETY: pidfd_open pins the process identity for the fd
    // lifetime; ESRCH means the captured process already exited.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_pidfd_open,
            id.pid as libc::pid_t,
            0 as libc::c_int,
        )
    };
    if fd < 0 {
        let error = std::io::Error::last_os_error();
        return if error.raw_os_error() == Some(libc::ESRCH) {
            SignalOutcome::AlreadyGone
        } else {
            SignalOutcome::Uncertain(error.to_string())
        };
    }
    let fd = fd as libc::c_int;
    let outcome = match single_payload_info(id.pid) {
        Ok(Some(info)) if info.started == id.started && !info.zombie => {
            // SAFETY: the pinned process still carries the captured
            // start marker, so it is the captured process.
            let result = unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    fd,
                    libc::SIGKILL as libc::c_int,
                    std::ptr::null::<libc::siginfo_t>(),
                    0 as libc::c_int,
                )
            };
            if result == 0 {
                SignalOutcome::Signaled
            } else {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::ESRCH) {
                    SignalOutcome::AlreadyGone
                } else {
                    SignalOutcome::Uncertain(error.to_string())
                }
            }
        },
        Ok(_) => SignalOutcome::AlreadyGone,
        Err(error) => SignalOutcome::Uncertain(error),
    };
    // SAFETY: fd is an owned pidfd from pidfd_open above.
    unsafe {
        libc::close(fd);
    }
    outcome
}

#[cfg(any(
    not(target_os = "linux"),
    not(any(target_arch = "x86_64", target_arch = "aarch64"))
))]
pub(crate) fn kill_payload_verified(_id: &PayloadId) -> SignalOutcome {
    // No stable identity carrier on this platform: a numeric kill
    // after a marker check still races pid reuse. Fail closed.
    SignalOutcome::Uncertain(
        "stable payload identity unavailable on this platform".to_string(),
    )
}

/// Fresh single-process facts: `Ok(None)` = gone, `Err` = the
/// lookup itself failed (incomplete evidence, fail closed).
#[cfg(target_os = "linux")]
fn single_payload_info(pid: u32) -> Result<Option<PayloadInfo>, String> {
    match std::fs::read(format!("/proc/{pid}/stat")) {
        Ok(bytes) => parse_linux_stat(&bytes)
            .map(Some)
            .ok_or_else(|| "unparseable stat row".to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(target_os = "macos")]
fn single_payload_info(pid: u32) -> Result<Option<PayloadInfo>, String> {
    let mut info: libc::proc_bsdinfo =
        // SAFETY: zeroed is the valid empty value.
        unsafe { std::mem::zeroed() };
    // SAFETY: proc_pidinfo fills the supplied bsdinfo buffer.
    let reported = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            &mut info as *mut libc::proc_bsdinfo as *mut libc::c_void,
            std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int,
        )
    };
    if reported > 0 {
        return Ok(Some(PayloadInfo {
            ppid: info.pbi_ppid,
            started: info
                .pbi_start_tvsec
                .saturating_mul(1_000_000)
                .saturating_add(info.pbi_start_tvusec),
            zombie: info.pbi_status == libc::SZOMB,
        }));
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(raw) if raw == libc::ESRCH || raw == libc::ENOENT => Ok(None),
        _ => Err(error.to_string()),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn single_payload_info(_pid: u32) -> Result<Option<PayloadInfo>, String> {
    Err("payload enumeration unsupported".to_string())
}

/// Parses one `/proc/<pid>/stat` row as bytes. The comm field may
/// contain arbitrary non-UTF-8 bytes (and spaces/parens), so
/// fields are read after the last `)`: token 0 is state (field 3),
/// token 1 ppid (field 4), token 19 starttime (field 22). The
/// tokens after comm are ASCII; anything else is malformed.
#[cfg(target_os = "linux")]
pub(crate) fn parse_linux_stat(bytes: &[u8]) -> Option<PayloadInfo> {
    let close = bytes.iter().rposition(|byte| *byte == b')')?;
    let fields: Vec<&[u8]> = bytes[close + 1..]
        .split(|byte| byte.is_ascii_whitespace())
        .filter(|f| !f.is_empty())
        .collect();
    if fields.len() <= 19 {
        return None;
    }
    let parse_u32 = |token: &[u8]| -> Option<u32> {
        std::str::from_utf8(token).ok()?.parse().ok()
    };
    let parse_u64 = |token: &[u8]| -> Option<u64> {
        std::str::from_utf8(token).ok()?.parse().ok()
    };
    Some(PayloadInfo {
        ppid: parse_u32(fields[1])?,
        started: parse_u64(fields[19])?,
        zombie: fields[0] == b"Z" || fields[0] == b"X" || fields[0] == b"x",
    })
}

#[cfg(target_os = "linux")]
fn linux_snapshot() -> Option<ProcessSnapshot> {
    let entries = std::fs::read_dir("/proc").ok()?;
    let mut by_pid: HashMap<u32, PayloadInfo> = HashMap::new();
    for entry in entries {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let bytes = match std::fs::read(entry.path().join("stat")) {
            Ok(bytes) => bytes,
            // Exited between readdir and read: truthfully absent.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                continue;
            },
            // Any other read failure is incomplete evidence.
            Err(_) => return None,
        };
        // A readable but unparseable row is incomplete evidence,
        // never a silently omitted process.
        let info = parse_linux_stat(&bytes)?;
        by_pid.insert(pid, info);
    }
    Some(ProcessSnapshot { by_pid })
}

#[cfg(target_os = "macos")]
fn macos_snapshot() -> Option<ProcessSnapshot> {
    // proc_listallpids returns a PID count (not a byte count):
    // the byte length is count * sizeof(pid_t), and a result that
    // fills the buffer retries at double size.
    // SAFETY: proc_listallpids writes pid_t entries into the
    // supplied buffer; a negative return is an error.
    let mut buf: Vec<u8> = vec![0; 8192];
    let byte_len = loop {
        let count = unsafe {
            libc::proc_listallpids(
                buf.as_mut_ptr() as *mut libc::c_void,
                buf.len() as libc::c_int,
            )
        };
        if count < 0 {
            return None;
        }
        let needed =
            (count as usize).checked_mul(std::mem::size_of::<libc::pid_t>())?;
        if needed < buf.len() {
            break needed;
        }
        if buf.len() >= (1 << 24) {
            return None;
        }
        buf.resize(buf.len() * 2, 0);
    };
    let mut by_pid: HashMap<u32, PayloadInfo> = HashMap::new();
    for chunk in
        buf[..byte_len].chunks_exact(std::mem::size_of::<libc::pid_t>())
    {
        let mut raw = [0u8; 4];
        raw.copy_from_slice(&chunk[..4.min(chunk.len())]);
        let pid = u32::from_ne_bytes(raw);
        if pid == 0 {
            continue;
        }
        // A listed pid whose info cannot be read (and did not
        // simply vanish) makes the table incomplete: fail closed.
        match single_payload_info(pid) {
            Ok(Some(info)) => {
                by_pid.insert(pid, info);
            },
            Ok(None) => {
                continue;
            },
            Err(_) => return None,
        }
    }
    Some(ProcessSnapshot { by_pid })
}

impl SupervisedProcess {
    /// Whether Positive cessation requires the payload sweep
    /// for this handle (copied from the launch config).
    pub(crate) fn payload_sweep_required(&self) -> bool {
        self.payload_sweep_required
    }

    /// Whether the sweep verified its known candidate set quiet
    /// (cleanup evidence; never certification by itself).
    pub(crate) fn payload_sweep_verified(&self) -> bool {
        self.payload_sweep_verified
    }

    /// Whether payload enumeration failed (or was forced to in
    /// tests): the downgrade latch — this handle never certifies.
    pub(crate) fn payload_enumeration_failed(&self) -> bool {
        self.payload_enumeration_failed
    }

    /// The captured candidate payload pids, in capture
    /// (post-order) sequence; empty until capture happens.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn captured_payload_pids(&self) -> Vec<u32> {
        self.captured_payloads
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|payload| payload.pid)
            .collect()
    }

    /// Captured payloads still live right now: the unswept set a
    /// downgrade names. Empty when the sweep is not required,
    /// when it verified quiet, or when nothing live is captured.
    pub(crate) fn live_payload_pids(&self) -> Vec<u32> {
        if !self.payload_sweep_required || self.payload_sweep_verified {
            return Vec::new();
        }
        let Some(captured) = self.captured_payloads.as_deref() else {
            return Vec::new();
        };
        match process_snapshot() {
            Some(snapshot) => captured
                .iter()
                .filter(|candidate| snapshot.payload_alive(candidate))
                .map(|candidate| candidate.pid)
                .collect(),
            None => captured.iter().map(|c| c.pid).collect(),
        }
    }

    /// Test-only seam mirroring the signal probe's role: forces
    /// enumeration failure so the downgrade path is testable on
    /// enumerating platforms.
    #[cfg(test)]
    pub(crate) fn set_force_payload_enumeration_failure(
        &mut self,
        force: bool,
    ) {
        self.force_payload_enumeration_failure = force;
    }

    fn enumeration_blocked(&self) -> bool {
        #[cfg(test)]
        return self.force_payload_enumeration_failure;
        #[allow(unreachable_code)]
        false
    }

    /// Captures (and on later calls, unions into) the payload
    /// candidate set: ppid-chain descendants of the child,
    /// post-order, rooted at the child's full identity (pid +
    /// start marker) as of the first snapshot. First capture
    /// establishes the root identity and requires it alive — a
    /// zombie/gone root means the chain may already have been
    /// lost to reparenting before capture, which fails closed
    /// (an empty walk proves nothing). Later captures union new
    /// discoveries into the retained set via the stored root
    /// identity plus every already-captured candidate as a walk
    /// root, so a chain broken between captures still retains
    /// every candidate seen while it was intact.
    pub(crate) fn capture_payloads(&mut self) {
        if !self.payload_sweep_required || self.payload_enumeration_failed {
            return;
        }
        if self.enumeration_blocked() {
            self.payload_enumeration_failed = true;
            return;
        }
        // An incomplete snapshot at capture latches the
        // downgrade: a later complete scan cannot restore
        // ownership of descendants lost to reparenting during
        // the gap, so no retry ever certifies over it.
        let Some(snapshot) = process_snapshot() else {
            self.payload_enumeration_failed = true;
            return;
        };
        if self.root_payload.is_none() {
            let Some(root) = snapshot.identity_of(self.child.id()) else {
                self.payload_enumeration_failed = true;
                return;
            };
            if !snapshot.payload_alive(&root) {
                self.payload_enumeration_failed = true;
                return;
            }
            self.root_payload = Some(root);
            self.captured_payloads = Some(snapshot.descendants_of(&[root]));
            return;
        }
        // Union pass: walk from the stored root identity plus
        // every captured candidate; merge discoveries in,
        // retaining candidates no longer reachable (dead or
        // reparented — liveness is re-checked at sweep time).
        let previous = self.captured_payloads.clone().unwrap_or_default();
        let mut roots: Vec<PayloadId> = Vec::with_capacity(previous.len() + 1);
        if let Some(root) = self.root_payload {
            roots.push(root);
        }
        roots.extend(previous.iter().copied());
        let mut merged = snapshot.descendants_of(&roots);
        for candidate in &previous {
            if !merged.contains(candidate) {
                merged.push(*candidate);
            }
        }
        self.captured_payloads = Some(merged);
    }

    /// Sets the proof deadline for sweep verification: no new
    /// quiet-window proof may complete after it (teardown sets
    /// it at entry to start+bound). A verification already
    /// completed inside the deadline still certifies.
    pub(crate) fn set_proof_deadline(&mut self, deadline: std::time::Instant) {
        self.proof_deadline = Some(deadline);
    }

    /// One sweep pass: rescan the process table, union any newly
    /// discovered descendants into the captured candidate set,
    /// and SIGKILL every live candidate by direct pid in capture
    /// (post-order) sequence — leaves before parents, so a kill
    /// lands before its target's children reparent out of
    /// reach. Each kill re-validates identity immediately before
    /// signaling; an Uncertain kill outcome latches the
    /// downgrade instead of being discarded.
    ///
    /// Quiet verification is anchored to the four-conjunct
    /// observation: only passes the caller credits (`credit` =
    /// conjuncts observed holding at this poll) count toward
    /// the quiet window, an elapsed interval
    /// (`PAYLOAD_QUIET_WINDOW`) must pass between the first and
    /// the confirming quiet pass, and no new proof may complete
    /// after the proof deadline. Kill-only passes (teardown
    /// loop, before conjuncts hold) never count.
    pub(crate) fn sweep_payloads_once(
        &mut self,
        credit: bool,
    ) -> PayloadSweepOutcome {
        if !self.payload_sweep_required {
            return PayloadSweepOutcome::NotRequired;
        }
        if self.payload_enumeration_failed {
            return PayloadSweepOutcome::Failed;
        }
        self.capture_payloads();
        if self.payload_enumeration_failed {
            return PayloadSweepOutcome::Failed;
        }
        let Some(previous) = self.captured_payloads.clone() else {
            self.payload_enumeration_failed = true;
            return PayloadSweepOutcome::Failed;
        };
        if self.enumeration_blocked() {
            self.payload_enumeration_failed = true;
            return PayloadSweepOutcome::Failed;
        }
        let Some(snapshot) = process_snapshot() else {
            // Incomplete evidence fails closed: a descendant
            // spawned and reparented during the scan gap would
            // escape every later walk, so no retry certifies.
            self.payload_enumeration_failed = true;
            self.payload_quiet_since = None;
            self.payload_sweep_verified = false;
            return PayloadSweepOutcome::Failed;
        };
        let mut roots: Vec<PayloadId> = Vec::with_capacity(previous.len() + 1);
        if let Some(root) = self.root_payload {
            roots.push(root);
        }
        roots.extend(previous.iter().copied());
        let mut merged = snapshot.descendants_of(&roots);
        for candidate in &previous {
            if !merged.contains(candidate) {
                merged.push(*candidate);
            }
        }
        let discovered_new = merged.iter().any(|c| !previous.contains(c));
        let mut live = 0usize;
        for candidate in &merged {
            if snapshot.payload_alive(candidate) {
                live += 1;
                if let SignalOutcome::Uncertain(_) =
                    kill_payload_verified(candidate)
                {
                    self.payload_enumeration_failed = true;
                    self.payload_sweep_verified = false;
                    self.payload_quiet_since = None;
                    self.captured_payloads = Some(merged);
                    return PayloadSweepOutcome::Failed;
                }
            }
        }
        self.captured_payloads = Some(merged);
        if live > 0 || discovered_new {
            self.payload_quiet_since = None;
            self.payload_sweep_verified = false;
            return PayloadSweepOutcome::Pending;
        }
        // Quiet this pass. Verification credit only from a
        // conjunct-holding poll, anchored in elapsed time.
        if self.payload_sweep_verified {
            return PayloadSweepOutcome::Quiet;
        }
        if !credit {
            return PayloadSweepOutcome::Pending;
        }
        let now = std::time::Instant::now();
        if let Some(deadline) = self.proof_deadline
            && now > deadline
        {
            // No new proof completes after expiry.
            return PayloadSweepOutcome::Pending;
        }
        match self.payload_quiet_since {
            None => {
                self.payload_quiet_since = Some(now);
                PayloadSweepOutcome::Pending
            },
            Some(started) if now >= started + PAYLOAD_QUIET_WINDOW => {
                self.payload_sweep_verified = true;
                PayloadSweepOutcome::Quiet
            },
            Some(_) => PayloadSweepOutcome::Pending,
        }
    }
}
