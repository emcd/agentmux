//! Out-of-band fencing of the supervised adapter.
//!
//! The fence answers one question — has execution ceased? — through
//! observed cessation of the whole effect-capable set, never through
//! adapter-declared cooperation. Unreachable is not ceased; a
//! negative verdict fail-stops the target (no replacement admitted)
//! rather than risking a generation that can still write alongside
//! the new one.
//!
//! Implements the transport [`GenerationFence`](crate::transports::GenerationFence)
//! as the traffic follow-on's integration point — not this
//! slice's replacement path. The trait route performs the
//! cooperative mark, one out-of-band SIGTERM, and observation
//! only: no SIGKILL escalation and no reaping. Under the WNOWAIT
//! ownership model the retained zombie keeps the group
//! non-empty, so this route alone parks at non-cessation even
//! on a normally exited child: fail-closed, never a false
//! positive. Owner retire/teardown
//! ([`Supervisor::retire`](super::owner::Supervisor::retire))
//! is the sole supported replacement path for this slice — it
//! escalates, reaps, and re-checks under one custody — and
//! wiring the trait into `acknowledge_fence` with the same
//! escalation and reap discipline is an explicit follow-on.
//! Single-flight slot release follows the contract: a slot stays
//! held until cessation is observed or the attempt terminally
//! resolves.

use std::sync::{Arc, Mutex};

use crate::transports::GenerationFence;

/// Fence state for one supervised generation.
pub struct AdapterFence {
    shared: Arc<Mutex<FenceState>>,
}

struct FenceState {
    child_id: u32,
    fenced: bool,
    ceased: bool,
    last_signal: Option<super::process::SignalOutcome>,
    terminate: Box<dyn FnMut() -> super::process::SignalOutcome + Send>,
    observe: Box<dyn FnMut() -> bool + Send>,
}

impl AdapterFence {
    /// Wraps a live child by pid: cooperative flag clear,
    /// process-group termination, exit observation. The closures
    /// keep the child owned by the caller — the fence borrows
    /// control, not the process handle. The termination result is
    /// recorded, never discarded: an uncertain signal cannot
    /// support a positive verdict.
    pub fn over(
        child_id: u32,
        terminate: impl FnMut() -> super::process::SignalOutcome + Send + 'static,
        observe: impl FnMut() -> bool + Send + 'static,
    ) -> Self {
        Self {
            shared: Arc::new(Mutex::new(FenceState {
                child_id,
                fenced: false,
                ceased: false,
                last_signal: None,
                terminate: Box::new(terminate),
                observe: Box::new(observe),
            })),
        }
    }

    pub fn is_fenced(&self) -> bool {
        self.shared.lock().expect("fence poisoned").fenced
    }

    /// How the last out-of-band termination landed, if any was
    /// attempted through this fence.
    pub fn last_signal(&self) -> Option<super::process::SignalOutcome> {
        self.shared
            .lock()
            .expect("fence poisoned")
            .last_signal
            .clone()
    }

    /// Records a signal outcome obtained outside the fence's own
    /// `terminate_generation` path (e.g., escalation or teardown):
    /// every privileged-signal attempt lands here, so no outcome
    /// is silently discarded. Recording is accounting only —
    /// [`poll_ceased`](Self::poll_ceased) never consults it (see
    /// below): an uncertain signal neither certifies cessation
    /// nor vetoes independently observed cessation.
    pub fn record_signal(&self, outcome: super::process::SignalOutcome) {
        self.shared.lock().expect("fence poisoned").last_signal =
            Some(outcome);
    }

    /// Records observed cessation without waiting: polls the
    /// observer once and latches a positive result. Signal
    /// history is deliberately not consulted here: cessation is
    /// proven only by the four-condition observation (exit, both
    /// EOFs, empty group). An uncertain signal recorded earlier
    /// therefore neither certifies (errors never become positive
    /// evidence) nor vetoes (independently observed cessation
    /// still certifies) — it stays visible in `last_signal` for
    /// owner accounting.
    pub fn poll_ceased(&self) -> bool {
        let mut state = self.shared.lock().expect("fence poisoned");
        if !state.ceased && (state.observe)() {
            state.ceased = true;
        }
        state.ceased
    }

    /// Cooperative fence mark through shared state (the trait
    /// route's step 1 without requiring `&mut` reachability).
    pub fn mark_fenced(&self) {
        self.shared.lock().expect("fence poisoned").fenced = true;
    }

    pub fn child_id(&self) -> u32 {
        self.shared.lock().expect("fence poisoned").child_id
    }
}

impl GenerationFence for AdapterFence {
    /// Step 1 — cooperative stop request. Marks the generation
    /// fenced; a signal, not a wait.
    fn fence_generation(&mut self) {
        self.mark_fenced();
    }

    /// Step 3 — one forced termination of every effect path the
    /// generation owns, via out-of-band process-group signal.
    /// This is a single SIGTERM: no SIGKILL escalation and no
    /// reap happen on this route (those belong to the owner's
    /// bounded teardown). Returns without blocking; observation
    /// Returns without blocking; observation stays with
    /// [`generation_ceased`](Self::generation_ceased). The
    /// signal result is recorded on the fence for the owner's
    /// verdict accounting. Recording is not evidence: a later
    /// [`poll_ceased`](Self::poll_ceased) consults only the
    /// four-condition observation, so an uncertain signal is
    /// never converted into proof (the old comment claiming the
    /// fence "latches" uncertain signals was wrong — the fence
    /// records them and proves nothing from them).
    fn terminate_generation(&mut self) {
        let mut state = self.shared.lock().expect("fence poisoned");
        let outcome = (state.terminate)();
        state.last_signal = Some(outcome);
    }

    /// Steps 2 and 4 — cessation observation only: polls the
    /// observer once without reaping and without escalating.
    /// Non-blocking and deliberately not a join: the supervisor
    /// polls this on its own clock and gives up on its own bound,
    /// at which point the verdict is negative and no replacement
    /// is admitted. A real adapter's retained zombie keeps the
    /// group conjunct false here until the owner reaps — use
    /// owner retire/teardown for replacement, not this route
    /// alone.
    fn generation_ceased(&self) -> bool {
        self.poll_ceased()
    }
}

#[cfg(test)]
mod tests {
    use super::super::config::AdapterSupervisorConfig;
    use super::super::process::SignalOutcome;
    use super::super::process::{LaunchOutcome, SupervisedProcess};
    use super::*;

    fn spawn_true() -> SupervisedProcess {
        let config = AdapterSupervisorConfig::minimal("true", "alpha");
        match SupervisedProcess::spawn(&config) {
            LaunchOutcome::Launched(child) => child,
            LaunchOutcome::Refused(failure) => {
                panic!("true spawns: {}", failure.reason)
            },
        }
    }

    #[test]
    fn exited_child_fence_is_positive() {
        let _serial = super::super::GROUP_TEST_SERIALIZER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let child = spawn_true();
        let shared = Arc::new(Mutex::new(child));
        let probe = Arc::clone(&shared);
        let pid = shared.lock().expect("child poisoned").id();
        let mut fence = AdapterFence::over(
            pid,
            || SignalOutcome::Signaled,
            move || {
                probe.lock().expect("child poisoned").has_exited()
                    == Some(true)
            },
        );
        fence.fence_generation();
        assert!(fence.is_fenced());
        let mut settled = false;
        for _ in 0..100 {
            if fence.generation_ceased() {
                settled = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(settled, "exited child observes ceased");
    }

    #[test]
    fn fence_flag_starts_clear() {
        let fence =
            AdapterFence::over(1234, || SignalOutcome::Signaled, || true);
        assert!(!fence.is_fenced());
    }

    #[test]
    fn latched_cessation_stays_positive() {
        let fence =
            AdapterFence::over(1234, || SignalOutcome::Signaled, || true);
        assert!(fence.generation_ceased());
        assert!(fence.generation_ceased());
    }

    #[test]
    fn terminate_runs_the_out_of_band_action() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let hit = Arc::new(AtomicBool::new(false));
        let hit_clone = Arc::clone(&hit);
        let fence = AdapterFence::over(
            1234,
            move || {
                hit_clone.store(true, Ordering::SeqCst);
                SignalOutcome::Signaled
            },
            || false,
        );
        let mut fence = fence;
        assert!(fence.last_signal().is_none());
        fence.terminate_generation();
        assert!(hit.load(Ordering::SeqCst));
        assert_eq!(fence.last_signal(), Some(SignalOutcome::Signaled));
    }
}
