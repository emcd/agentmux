//! A bound adapter generation: the child, its open pipes, and its
//! fence, owned together. Nothing else in the relay mints authority
//! for this generation.
//!
//! `BoundAdapter` is the only handle that can observe, terminate,
//! or reap its child. The supervisor owns admission and
//! replacement; this module owns the bound child itself.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::bind::HandshakeSelection;
use super::fence::AdapterFence;
use super::generation::InstanceId;
use super::pipe::{PipeReader, ReadError, write_frame_bounded};
use super::process::SupervisedProcess;
use super::process::payload::PayloadSweepOutcome;
use crate::transports::GenerationFence as _;

pub(crate) mod channel;
pub(crate) mod traffic;

/// A bound adapter generation: the child, its open pipes, and its
/// fence, owned together. Nothing else in the relay mints
/// authority for this generation.
pub struct BoundAdapter {
    generation: u64,
    target: String,
    inner: Arc<Mutex<AdapterInner>>,
    /// Split writer: ops, replies, and teardown take stdin here,
    /// never under the custody/reader lock.
    writer: traffic::FrameWriter,
    /// Pipe-traffic state (pending responses, reader lifecycle,
    /// negotiated caps). Minting exists from assemble; the reader
    /// thread starts only at `start_traffic`.
    traffic: Arc<traffic::PendingTraffic>,
    reader_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    fence: AdapterFence,
    owner: InstanceId,
    imported_resume_entries: usize,
}
impl std::fmt::Debug for BoundAdapter {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter
            .debug_struct("BoundAdapter")
            .field("generation", &self.generation)
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct AdapterInner {
    process: SupervisedProcess,
    reader: Option<PipeReader>,
    /// Set when the traffic reader thread owns the pipe; the
    /// cessation predicate then reads EOF from the traffic
    /// disconnect latch instead of the taken reader.
    traffic: Option<Arc<traffic::PendingTraffic>>,
    eof_seen: bool,
    /// Read end of the containment pipe: EOF here means no live
    /// holder of the supervisor-provided pipe write ends. Every
    /// other fd a generation opens is held by a process that is
    /// itself group-contained, so the group check observes it.
    /// `None` only where the platform cannot pass the fd.
    containment: Option<PipeReader>,
    containment_eof_seen: bool,
    /// Latched on the first uncertain observation (a read error,
    /// an unmappable group state, or a reaper error): this handle
    /// never certifies cessation afterwards. Fail-closed per
    /// handle — a later clean poll cannot talk a poisoned
    /// observation into proof.
    uncertain_seen: bool,
    /// Latched once `observe_cessation` certifies: the group is
    /// proven empty, so no owned signal target remains. Both
    /// `terminate` and `kill` short-circuit from here without a
    /// syscall, and the process handle's own revocation is set —
    /// a stale numeric PGID can never reach a reused group.
    cessation_certified: bool,
}

impl BoundAdapter {
    pub(crate) fn assemble(
        generation: u64,
        target: String,
        mut process: SupervisedProcess,
        owner: &InstanceId,
    ) -> Self {
        let pid = process.id();
        let stdin = process.take_stdin();
        let stdout = process
            .take_stdout()
            .expect("stdout taken once at assemble");
        let reader =
            PipeReader::from_child_stdout(stdout).expect("stdout nonblocking");
        let containment = process.take_containment().map(|file| {
            PipeReader::new(file).expect("containment nonblocking")
        });
        // Earliest capture: pin whatever payload tree exists at
        // bind time so a chain broken later (leader/intermediate
        // exits before any fence) still retains its candidates.
        // No-op unless the deployment requires the sweep.
        process.capture_payloads();
        let inner = Arc::new(Mutex::new(AdapterInner {
            process,
            traffic: None,
            reader: Some(reader),
            eof_seen: false,
            containment,
            containment_eof_seen: false,
            uncertain_seen: false,
            cessation_certified: false,
        }));
        let terminate_inner = Arc::clone(&inner);
        let observe_inner = Arc::clone(&inner);
        let fence = AdapterFence::over(
            pid,
            move || {
                terminate_inner.lock().map_or(
                    super::process::SignalOutcome::Uncertain(
                        "fence state lock poisoned".to_string(),
                    ),
                    |mut guard| guard.process.terminate(),
                )
            },
            move || {
                let mut guard =
                    observe_inner.lock().expect("adapter poisoned");
                observe_cessation(&mut guard)
            },
        );
        Self {
            generation,
            target,
            inner,
            writer: Arc::new(Mutex::new(stdin)),
            traffic: Arc::new(traffic::PendingTraffic::new()),
            reader_thread: Mutex::new(None),
            fence,
            owner: owner.clone(),
            imported_resume_entries: 0,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn target(&self) -> &str {
        &self.target
    }

    /// The supervisor instance that owns this handle. The owner
    /// verifies it before operating: a foreign handle for the same
    /// target and number is rejected without signaling its child
    /// and without touching the local slot.
    pub fn owner(&self) -> &InstanceId {
        &self.owner
    }

    /// Imported resume entries carried into this generation at
    /// publication (0 on first launch): the auditable import
    /// record, for the caller's inscription.
    pub fn imported_resume_entries(&self) -> usize {
        self.imported_resume_entries
    }

    pub(crate) fn set_imported_resume_entries(&mut self, count: usize) {
        self.imported_resume_entries = count;
    }

    /// The transport fence for the traffic follow-on's future
    /// `acknowledge_fence` integration — not the replacement
    /// path for this slice (see the `AdapterFence` docs: mark +
    /// single TERM + observe only, no escalation, no reap).
    /// Owner retire/teardown is the sole supported replacement
    /// path; drive replacements through
    /// [`Supervisor::retire`](super::owner::Supervisor::retire).
    pub fn fence_handle(&self) -> &AdapterFence {
        &self.fence
    }

    /// Cooperative stop request for this generation.
    pub fn fence_generation(&self) {
        // Capture precedes any signal on every fence path: the
        // trait route marks here before its TERM, so the payload
        // candidate set is pinned while the chain is intact.
        if let Ok(mut guard) = self.inner.lock() {
            guard.process.capture_payloads();
        }
        self.fence.mark_fenced();
    }

    /// Out-of-band termination of the whole effect-capable set.
    /// Certified handles never signal: once cessation is proven
    /// the group is gone, so the call short-circuits to
    /// `AlreadyGone` without a syscall. Every attempt is recorded
    /// on the fence for owner accounting (never as evidence).
    pub fn terminate(&self) -> super::process::SignalOutcome {
        let outcome = self.terminate_inner();
        self.fence.record_signal(outcome.clone());
        outcome
    }

    fn terminate_inner(&self) -> super::process::SignalOutcome {
        match self.inner.lock() {
            Ok(mut guard) => {
                if guard.cessation_certified {
                    return super::process::SignalOutcome::AlreadyGone;
                }
                guard.process.capture_payloads();
                guard.process.terminate()
            },
            Err(_) => super::process::SignalOutcome::Uncertain(
                "adapter state lock poisoned".to_string(),
            ),
        }
    }

    /// Escalated termination for a child that ignored SIGTERM.
    /// Same certification short-circuit and recording as
    /// [`terminate`](Self::terminate).
    pub fn kill(&self) -> super::process::SignalOutcome {
        let outcome = match self.inner.lock() {
            Ok(mut guard) => {
                if guard.cessation_certified {
                    super::process::SignalOutcome::AlreadyGone
                } else {
                    guard.process.capture_payloads();
                    guard.process.kill()
                }
            },
            Err(_) => super::process::SignalOutcome::Uncertain(
                "adapter state lock poisoned".to_string(),
            ),
        };
        self.fence.record_signal(outcome.clone());
        outcome
    }

    /// Non-blocking cessation observation: child exit AND FD
    /// closure. A direct-child exit alone never certifies.
    pub fn generation_ceased(&self) -> bool {
        self.fence.generation_ceased()
    }

    /// One payload-sweep pass (see
    /// [`SupervisedProcess::sweep_payloads_once`]): rescans,
    /// unions new discoveries, and SIGKILLs live candidates by
    /// direct pid. Teardown drives this on its poll cadence;
    /// the observe path re-verifies at the certification poll.
    pub(crate) fn sweep_payloads_once(&self) -> PayloadSweepOutcome {
        match self.inner.lock() {
            Ok(mut guard) => guard.process.sweep_payloads_once(false),
            Err(_) => PayloadSweepOutcome::Failed,
        }
    }

    /// Whether the sweep has verified its known candidate set
    /// quiet (cleanup evidence only — never certification for
    /// sweep-required deployments, whose verdict is always the
    /// downgrade). Teardown uses it to stop early once cleanup
    /// is proven and further polling cannot change the verdict.
    pub(crate) fn sweep_known_clean(&self) -> bool {
        match self.inner.lock() {
            Ok(guard) => {
                guard.process.payload_sweep_required()
                    && guard.process.payload_sweep_verified()
            },
            Err(_) => false,
        }
    }

    /// Captured payloads still live (the unswept set a downgrade
    /// names): empty when no sweep is required, when the sweep
    /// verified quiet, or when nothing live is captured.
    pub fn unswept_payload_pids(&self) -> Vec<u32> {
        match self.inner.lock() {
            Ok(guard) => guard.process.live_payload_pids(),
            Err(_) => Vec::new(),
        }
    }

    pub fn has_exited(&self) -> Option<bool> {
        self.inner
            .lock()
            .map(|mut guard| guard.process.has_exited())
            .unwrap_or(None)
    }

    pub(crate) fn read_frame(
        &self,
        deadline: Instant,
        cap: u64,
    ) -> Result<String, ReadError> {
        let mut guard = self.inner.lock().expect("adapter poisoned");
        let reader = guard.reader.as_mut().expect("reader owned");
        let capped = cap.min(usize::MAX as u64) as usize;
        reader.read_line_before(deadline, capped)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn write_result(
        &self,
        id: &serde_json::Value,
        instance: &InstanceId,
        generation: u64,
        selection: &HandshakeSelection,
        snapshot_b64: &str,
        deadline: Instant,
    ) -> Result<(), String> {
        if snapshot_b64.len()
            > selection.negotiated_limits.max_frame_bytes as usize
        {
            return Err("resume snapshot exceeds the negotiated frame bound; trim resume state before bind"
                .to_string());
        }
        let frame = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "runtime_instance": instance.as_str(),
                "adapter_generation": generation,
                "selected_major": selection.selected_major,
                "selected_minor": selection.selected_minor,
                "snapshot_b64": snapshot_b64,
                "negotiated_limits": selection.negotiated_limits,
            },
        })
        .to_string();
        if frame.len() > selection.negotiated_limits.max_frame_bytes as usize {
            return Err(
                "hello result exceeds the negotiated frame bound".to_string()
            );
        }
        let mut guard = self.writer.lock().expect("writer poisoned");
        let stdin = guard
            .as_mut()
            .ok_or_else(|| "stdin already taken".to_string())?;
        write_frame_bounded(
            stdin,
            &frame,
            deadline,
            selection.negotiated_limits.max_frame_bytes,
        )
        .map_err(|error| error.to_string())
    }

    pub(crate) fn ping(
        &self,
        instance: &InstanceId,
        target: &str,
        generation: u64,
        selection: &HandshakeSelection,
        deadline: Instant,
    ) -> Result<(), String> {
        // Wire ids are originator-monotonic decimal strings per
        // direction; the ping is the supervisor's first inbound
        // call, so it mints id "1" from the shared counter the
        // traffic ops continue from.
        let wire_id = self.traffic.mint_wire_id();
        let frame = serde_json::json!({
            "jsonrpc": "2.0",
            "id": wire_id,
            "method": "relay.ping",
            "params": {
                "protocol_major": selection.selected_major,
                "protocol_minor": selection.selected_minor,
                "runtime_instance": instance.as_str(),
                "target_session": target,
                "adapter_generation": generation,
            },
        })
        .to_string();
        let negotiated = selection.negotiated_limits.max_frame_bytes;
        if frame.len() as u64 > negotiated {
            return Err("ping exceeds the negotiated frame bound".to_string());
        }
        {
            let mut guard = self.writer.lock().expect("writer poisoned");
            let stdin = guard
                .as_mut()
                .ok_or_else(|| "stdin already taken".to_string())?;
            write_frame_bounded(stdin, &frame, deadline, negotiated)
                .map_err(|error| error.to_string())?;
        }
        let reply = self.read_frame(deadline, negotiated).map_err(
            |error| match error {
                ReadError::Timeout => "ping reply timed out".to_string(),
                ReadError::Eof => {
                    "child closed stdout during ping".to_string()
                },
                ReadError::OverCap(bytes) => {
                    format!("ping reply exceeds cap at {bytes} bytes")
                },
                ReadError::Io(detail) => detail,
            },
        )?;
        let reply: serde_json::Value = serde_json::from_str(&reply)
            .map_err(|_| "ping reply is not JSON".to_string())?;
        if reply.get("jsonrpc").and_then(|version| version.as_str())
            != Some("2.0")
            || reply.get("id").and_then(|id| id.as_str())
                != Some(wire_id.as_str())
        {
            return Err("ping reply id mismatch".to_string());
        }
        if reply.get("result")
            != Some(&serde_json::Value::Object(Default::default()))
        {
            return Err("ping reply is not the empty-object pong".to_string());
        }
        Ok(())
    }

    /// Bounded out-of-band teardown: drop stdin (EOF helps a
    /// reading child exit), terminate, bounded wait for observed
    /// cessation, escalate to kill, bounded wait, reap when the
    /// child exited. Returns whether full cessation (exit AND FD
    /// closure) was observed — never claims more. Never blocks
    /// past `bound` plus one reap of an already-exited child.
    /// Every signal attempt is recorded on the fence (never
    /// discarded); a certified handle's signals short-circuit
    /// without syscalls, and a reaped PID's signaling is revoked.
    ///
    /// Once the leader is dead and both pipes drained, only the
    /// unreaped zombie — plus possibly lingering descendants —
    /// can still be holding the group. The fast path then
    /// escalates once while the zombie still reserves the numeric
    /// PGID (safe by construction; `kill` re-validates custody
    /// anyway), reaps it, and keeps polling to the bound: a
    /// single post-escalation probe would abandon descendants
    /// that need a moment to die from the just-delivered signal.
    /// Certification still requires the full predicate on every
    /// poll; the bound expiry alone returns false.
    pub fn teardown(&self, bound: Duration) -> bool {
        let start = Instant::now();
        {
            let mut guard = self.inner.lock().expect("adapter poisoned");
            // No new sweep proof may complete after start+bound.
            guard.process.set_proof_deadline(start + bound);
            // Capture the payload candidate set before any fence
            // signal: afterwards a dying intermediate reparents
            // its daemon to init and the ppid walk goes blind.
            guard.process.capture_payloads();
        }
        if let Ok(mut writer) = self.writer.lock() {
            writer.take();
        }
        self.terminate();
        let half = bound / 2;
        let mut escalated = false;
        while start.elapsed() < bound {
            if self.generation_ceased() {
                // Exit proven: reap for status hygiene
                // (non-blocking), then certify.
                if let Ok(mut guard) = self.inner.lock() {
                    let _ = guard.process.wait();
                }
                return true;
            }
            // Fast path: leader dead and pipes drained. Escalate
            // once if not yet done (pre-reap, so the PGID is still
            // owned), reap the zombie, and keep polling — never
            // return a verdict off a single post-escalation probe.
            let reap_ready = self
                .inner
                .lock()
                .map(|mut guard| {
                    guard.process.has_exited() == Some(true)
                        && guard.eof_seen
                        && guard.containment_eof_seen
                })
                .unwrap_or(false);
            if reap_ready {
                if !escalated {
                    escalated = true;
                    self.kill();
                }
                if let Ok(mut guard) = self.inner.lock() {
                    // Non-blocking: exit is proven above, so the
                    // child is a zombie (or already reaped by us).
                    let _ = guard.process.wait();
                }
            } else if !escalated && start.elapsed() >= half {
                // Grace escalation for a leader that will not die
                // (or pipes that will not drain). kill() fails
                // closed internally if custody was lost.
                escalated = true;
                if !self.generation_ceased() {
                    self.kill();
                }
            }
            // Payload sweep pass: kills escaped candidates the
            // group signal cannot reach, on this same poll
            // cadence, so a daemon holding no conjunct hostage
            // still dies inside the bound. NotRequired and
            // Failed are both no-ops here (the gate below and
            // bound expiry carry the verdict).
            let _ = self.sweep_payloads_once();
            // Sweep-required verdicts are always the downgrade:
            // once known candidates are proven cleaned up,
            // further polling cannot change the verdict, so stop
            // instead of burning the whole bound.
            if self.sweep_known_clean() {
                let _ =
                    self.inner.lock().map(|mut guard| guard.process.wait());
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut guard = self.inner.lock().expect("adapter poisoned");
        match guard.process.has_exited() {
            Some(true) => {
                let _ = guard.process.wait();
                // Re-check closure now that the child is reaped: a
                // lingering holder still fails the verdict below.
                // `wait` already revoked PID signaling; a certified
                // verdict additionally latches the handle.
                drop(guard);
                self.generation_ceased()
            },
            // Still alive: escalation failed to prove anything.
            Some(false) => false,
            // Reaper error: latch uncertain, never certify.
            None => {
                guard.uncertain_seen = true;
                false
            },
        }
    }
}

impl Drop for BoundAdapter {
    /// Best-effort termination so a dropped handle never orphans a
    /// child, plus a reap when the child already exited (a
    /// non-blocking check-then-reap: never waits). Deliberately no
    /// slot change and no cessation proof: a dropped Live handle
    /// wedges ordinary launch by design (fail-closed — callers must
    /// retire or tear down through the owner), replacement still
    /// requires the observed verdict from
    /// [`retire`](Supervisor::retire), and a lock poisoned
    /// mid-teardown already owns termination.
    fn drop(&mut self) {
        self.traffic.stop();
        if let Ok(mut slot) = self.reader_thread.lock()
            && let Some(handle) = slot.take()
        {
            let _ = handle.join();
        }
        if let Ok(mut guard) = self.inner.lock() {
            // Best-effort only: a certified or reaped handle's
            // terminate is a no-syscall AlreadyGone, so drop can
            // never signal a reused group. Reap only on proven
            // exit — never on pending or uncertain.
            guard.process.terminate();
            if guard.process.has_exited() == Some(true) {
                let _ = guard.process.wait();
            }
        }
    }
}

/// Cessation is child exit AND stdout FD closure AND containment
/// EOF AND an empty process group: a direct-child exit alone never
/// certifies it while descendants or pipe holders keep a write end
/// open, a live descendant that closed protocol stdout is still
/// caught by the group check, and an in-group descendant that
/// closed every known fd is still caught by the group check. The
/// liveness closure this relies on: every generation-owned ongoing
/// effect path is a live process, every descendant process is
/// expected to stay in the group, and files or sockets with no
/// live holder are history, not ongoing paths — group emptiness
/// plus both pipe EOFs therefore establishes the live set, with
/// detach prohibited adapter-side (see the supervisor README
/// author guide). Containment is mandatory for positive: a missing
/// read end (failed install — spawn already refuses it) latches
/// uncertain and the slot stays failed/stopped. For
/// may-daemonize deployments the four conjuncts can all hold
/// while an escaped payload lives (it shed every fd and left
/// the group), and a ppid sweep can never prove the full
/// effect set — a helper may have launched a payload and
/// exited between scans, reparenting it beyond any later
/// walk. Those deployments therefore never certify Positive
/// on sweep evidence: the sweep (pre-signal capture,
/// direct-pid kills) runs as cleanup evidence and the verdict
/// is the downgrade. Uncertain observations
/// latch: once `uncertain_seen`, this handle never certifies — a
/// later clean poll cannot talk a poisoned observation into proof,
/// and the slot stays failed/stopped for owner recovery instead.
fn observe_cessation(inner: &mut AdapterInner) -> bool {
    if inner.uncertain_seen {
        return false;
    }
    // Payload enumeration failure is uncertainty, not pending:
    // a sweep that cannot enumerate cannot prove its candidate
    // set empty, so this handle downgrades permanently (the
    // slot fails stopped; recovery is operator cleanup plus
    // supervisor restart).
    if inner.process.payload_enumeration_failed() {
        inner.uncertain_seen = true;
        return false;
    }
    // A reaper error is uncertainty, not pending: latch it. Only
    // a proven exit counts toward cessation; a live child or an
    // unmappable state never does. The exit poll never reaps
    // (WNOWAIT): an exited leader stays a zombie, so the PID —
    // and the numeric PGID derived from it — remains owned
    // through every later escalation signal in this teardown.
    let exited = match inner.process.has_exited() {
        Some(exited) => exited,
        None => {
            inner.uncertain_seen = true;
            return false;
        },
    };
    if !inner.eof_seen {
        match inner.reader.as_mut().map(PipeReader::is_eof) {
            Some(Some(true)) => inner.eof_seen = true,
            Some(Some(false)) => {},
            Some(None) => {
                inner.uncertain_seen = true;
                return false;
            },
            None => {
                // The traffic reader thread owns the pipe: its
                // disconnect latch is the EOF observation. Open
                // traffic is pending, never uncertainty.
                match inner.traffic.as_ref() {
                    Some(pending) if pending.disconnected() => {
                        inner.eof_seen = true;
                    },
                    Some(_) => {},
                    None => {
                        inner.uncertain_seen = true;
                        return false;
                    },
                }
            },
        }
    }
    if !inner.containment_eof_seen {
        // Outer None is no containment at all; inner None is a
        // read error. Both latch uncertain — absence is not
        // evidence, and unsupported scope/platform remains
        // stopped. A live holder blocks without latching.
        match inner.containment.as_mut().map(PipeReader::is_eof) {
            Some(Some(true)) => inner.containment_eof_seen = true,
            Some(Some(false)) => {},
            _ => {
                inner.uncertain_seen = true;
                return false;
            },
        }
    }
    let group_empty = crate::relay::supervisor::process::process_group_empty(
        inner.process.id(),
    );
    if group_empty.is_none() {
        inner.uncertain_seen = true;
        return false;
    }
    let certified = exited
        && inner.eof_seen
        && inner.containment_eof_seen
        && group_empty == Some(true);
    if certified && inner.process.payload_sweep_required() {
        // The four conjuncts are necessary, not sufficient, for
        // a may-daemonize deployment: an escaped payload that
        // shed every fd satisfies all four while alive. The
        // sweep runs here as cleanup evidence (known candidates
        // killed, quiet window measured), but ppid custody can
        // never prove the full effect set — a helper may have
        // launched and exited between scans, reparenting its
        // payload beyond any later walk. Sweep-required fences
        // therefore never certify Positive: enumeration failure
        // latches uncertain (downgrade); every other outcome
        // also withholds proof. Certification for these
        // deployments waits on owner-held containment through
        // reparenting (activation gate), not on sweep quiet.
        if let PayloadSweepOutcome::Failed =
            inner.process.sweep_payloads_once(true)
        {
            inner.uncertain_seen = true;
        }
        return false;
    }
    if certified {
        // The group is proven empty: no owned signal target
        // remains. Latch the handle and revoke PID signaling so a
        // later terminate/kill can never reach a reused group —
        // including across reap (wait revokes on its own).
        inner.cessation_certified = true;
        inner.process.revoke_signaling();
    }
    certified
}

#[cfg(test)]
mod tests;
