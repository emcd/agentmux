//! Payload enumeration for the daemonizing-payload sweep.
//!
//! A snapshot reads the process table once (Linux `/proc`, macOS
//! libproc) into parent/start/zombie facts keyed by pid. Descendant
//! walks run over the snapshot, never over live re-reads, so one
//! sweep pass reasons about one consistent table. Enumeration is
//! deliberately unprivileged and best-effort at the edges: a
//! process that exits mid-scan is simply absent, while a platform
//! whose table cannot be read at all reports `None` (the caller
//! downgrades instead of certifying on a blind sweep).

use std::collections::{HashMap, HashSet};

use super::SignalOutcome;

/// One payload process identity: pid plus a platform start marker
/// (Linux `/proc` starttime ticks; macOS start time in
/// microseconds). The marker is what makes a captured pid safe to
/// signal later: a reused pid carries a different marker and is
/// treated as a different (already-gone) process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PayloadId {
    pub(crate) pid: u32,
    pub(crate) started: u64,
}

/// Outcome of one sweep pass over the captured candidate set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PayloadSweepOutcome {
    /// The deployment does not require a sweep.
    NotRequired,
    /// Live candidates remain (or new ones appeared): keep
    /// sweeping on the caller's poll cadence.
    Pending,
    /// A pass found zero live candidates and zero new ones.
    Quiet,
    /// Enumeration is unavailable: certification is withheld
    /// permanently for this handle (downgrade).
    Failed,
}

#[derive(Clone, Copy, Debug)]
struct PayloadInfo {
    ppid: u32,
    started: u64,
    zombie: bool,
}

/// A point-in-time process table.
#[derive(Debug)]
pub(crate) struct ProcessSnapshot {
    by_pid: HashMap<u32, PayloadInfo>,
}

impl ProcessSnapshot {
    /// Descendants of any root pid, post-order (children before
    /// parents), excluding the roots themselves. Post-order is the
    /// sweep's kill order: leaves die before the parents that
    /// would otherwise reparent them out of reach.
    pub(crate) fn descendants_of(&self, roots: &[u32]) -> Vec<PayloadId> {
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for (pid, info) in &self.by_pid {
            children.entry(info.ppid).or_default().push(*pid);
        }
        for siblings in children.values_mut() {
            siblings.sort_unstable();
        }
        let root_set: HashSet<u32> = roots.iter().copied().collect();
        let mut visited: HashSet<u32> = HashSet::new();
        let mut out: Vec<PayloadId> = Vec::new();
        // Iterative post-order DFS over every root's subtree.
        for root in roots {
            let mut stack: Vec<(u32, bool)> = vec![(*root, false)];
            while let Some((pid, expanded)) = stack.pop() {
                if expanded {
                    if !root_set.contains(&pid)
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
/// cannot enumerate (the caller must downgrade, never guess).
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

/// Descendants of the given roots in a fresh snapshot, or `None`
/// where enumeration is unavailable.
pub(crate) fn enumerate_descendants(roots: &[u32]) -> Option<Vec<PayloadId>> {
    process_snapshot().map(|snapshot| snapshot.descendants_of(roots))
}

/// SIGKILLs one captured payload by direct pid — never the group,
/// so no recycled PGID can be hit and no bystander group member
/// is signaled. Identity re-validation is the caller's job (the
/// sweep checks the start marker against a fresh snapshot first).
#[cfg(unix)]
pub(crate) fn kill_payload(id: &PayloadId) -> SignalOutcome {
    // SAFETY: kill on a numeric pid with SIGKILL is async-signal
    // safe; the caller has just matched the start marker.
    let result = unsafe { libc::kill(id.pid as libc::pid_t, libc::SIGKILL) };
    if result == 0 {
        return SignalOutcome::Signaled;
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        SignalOutcome::AlreadyGone
    } else {
        SignalOutcome::Uncertain(error.to_string())
    }
}

#[cfg(not(unix))]
pub(crate) fn kill_payload(_id: &PayloadId) -> SignalOutcome {
    SignalOutcome::Uncertain("process signaling unsupported".to_string())
}

#[cfg(target_os = "linux")]
fn linux_snapshot() -> Option<ProcessSnapshot> {
    let entries = std::fs::read_dir("/proc").ok()?;
    let mut by_pid: HashMap<u32, PayloadInfo> = HashMap::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat"))
        else {
            continue;
        };
        // stat is `pid (comm) state ppid ... starttime ...`; comm may
        // contain spaces and parens, so fields are read after the
        // last ')': token 0 is state (field 3), token 1 ppid
        // (field 4), token 19 starttime (field 22).
        let Some(close) = stat.rfind(')') else {
            continue;
        };
        let fields: Vec<&str> = stat[close + 1..].split_whitespace().collect();
        if fields.len() <= 19 {
            continue;
        }
        let (Ok(ppid), Ok(started)) =
            (fields[1].parse::<u32>(), fields[19].parse::<u64>())
        else {
            continue;
        };
        by_pid.insert(
            pid,
            PayloadInfo {
                ppid,
                started,
                zombie: fields[0] == "Z"
                    || fields[0] == "X"
                    || fields[0] == "x",
            },
        );
    }
    Some(ProcessSnapshot { by_pid })
}

#[cfg(target_os = "macos")]
fn macos_snapshot() -> Option<ProcessSnapshot> {
    // SAFETY: proc_listallpids writes pid_t entries into the
    // supplied buffer and returns the byte count; the buffer only
    // grows on a full result, and a negative return is an error.
    let mut buf: Vec<u8> = vec![0; 8192];
    let written = loop {
        let written = unsafe {
            libc::proc_listallpids(
                buf.as_mut_ptr() as *mut libc::c_void,
                buf.len() as libc::c_int,
            )
        };
        if written < 0 {
            return None;
        }
        if (written as usize) < buf.len() {
            break written as usize;
        }
        if buf.len() >= (1 << 24) {
            return None;
        }
        buf.resize(buf.len() * 2, 0);
    };
    let mut by_pid: HashMap<u32, PayloadInfo> = HashMap::new();
    for chunk in buf[..written].chunks_exact(4) {
        let pid = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        if pid == 0 {
            continue;
        }
        let mut info: libc::proc_bsdinfo =
            // SAFETY: zeroed is the valid empty value; proc_pidinfo
            // overwrites the fields it reports.
            unsafe { std::mem::zeroed() };
        // SAFETY: proc_pidinfo fills the supplied bsdinfo buffer for
        // our own readable pid range; a vanished pid fails and is
        // skipped (absent from the snapshot is the truth).
        let reported = unsafe {
            libc::proc_pidinfo(
                pid as libc::c_int,
                libc::PROC_PIDTBSDINFO,
                0,
                &mut info as *mut libc::proc_bsdinfo as *mut libc::c_void,
                std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int,
            )
        };
        if reported <= 0 {
            continue;
        }
        let started = info
            .pbi_start_tvsec
            .saturating_mul(1_000_000)
            .saturating_add(info.pbi_start_tvusec);
        by_pid.insert(
            pid,
            PayloadInfo {
                ppid: info.pbi_ppid,
                started,
                zombie: info.pbi_status == libc::SZOMB,
            },
        );
    }
    Some(ProcessSnapshot { by_pid })
}

use super::SupervisedProcess;

impl SupervisedProcess {
    /// Whether Positive cessation requires the payload sweep
    /// for this handle (copied from the launch config).
    pub(crate) fn payload_sweep_required(&self) -> bool {
        self.payload_sweep_required
    }

    /// Whether payload enumeration failed (or was forced to in
    /// tests): the downgrade latch — this handle never certifies.
    pub(crate) fn payload_enumeration_failed(&self) -> bool {
        self.payload_enumeration_failed
    }

    /// The captured candidate payload pids, in capture
    /// (post-order) sequence; empty until capture happens.
    #[cfg(test)]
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

    /// Test-only seam: forces enumeration failure so the
    /// downgrade path can be exercised on enumerating platforms.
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

    /// Captures the payload candidate set before any fence
    /// signal: ppid-chain descendants of the child, post-order.
    /// Idempotent — the first capture wins, later rescans only
    /// ever union into it (see `sweep_payloads_once`). A failed
    /// enumeration latches the downgrade for this handle.
    pub(crate) fn capture_payloads(&mut self) {
        if !self.payload_sweep_required
            || self.captured_payloads.is_some()
            || self.payload_enumeration_failed
        {
            return;
        }
        if self.enumeration_blocked() {
            self.payload_enumeration_failed = true;
            return;
        }
        match enumerate_descendants(&[self.child.id()]) {
            Some(candidates) => {
                self.captured_payloads = Some(candidates);
            },
            None => {
                self.payload_enumeration_failed = true;
            },
        }
    }

    /// One sweep pass: rescan the process table, union any newly
    /// discovered descendants into the captured candidate set,
    /// and SIGKILL every live candidate by direct pid in capture
    /// (post-order) sequence — leaves before parents, so a kill
    /// lands before its target's children reparent out of
    /// reach. Never signals by group. Quiet requires a pass
    /// with zero live candidates and zero new discoveries;
    /// anything else stays Pending for the caller's next poll.
    pub(crate) fn sweep_payloads_once(&mut self) -> PayloadSweepOutcome {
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
            self.payload_enumeration_failed = true;
            return PayloadSweepOutcome::Failed;
        };
        let mut roots: Vec<u32> = Vec::with_capacity(previous.len() + 1);
        roots.push(self.child.id());
        roots.extend(previous.iter().map(|candidate| candidate.pid));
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
                let _ = kill_payload(candidate);
            }
        }
        self.captured_payloads = Some(merged);
        if live == 0 && !discovered_new {
            self.payload_sweep_verified = true;
            PayloadSweepOutcome::Quiet
        } else {
            PayloadSweepOutcome::Pending
        }
    }
}
