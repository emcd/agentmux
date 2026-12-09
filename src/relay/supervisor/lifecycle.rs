//! Supervision policy over adapter lifecycle events.
//!
//! The adapter reports neutral lifecycle events (ready, degraded,
//! failed) with typed codes; the supervisor decides — continue,
//! fence, or terminate — without the adapter dictating the outcome.
//! Neither side enforces the other's timers: the relay passes
//! timeout values, the adapter runs its waits, and each expiry is
//! reported as an event, never assumed by the peer. This does not
//! limit independent supervisor watchdog and outer-deadline
//! enforcement, which resolve without awaiting peer expiry events.

/// Neutral lifecycle events the adapter reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LifecycleEvent {
    Ready,
    Degraded { code: String },
    Failed { code: String, permanent: bool },
}

/// What the supervisor does with an event. The policy, not the
/// adapter, owns the outcome: a degraded adapter never talks the
/// supervisor out of fencing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupervisionPolicy {
    /// Keep supervising; record the event.
    Continue,
    /// Fence the generation out-of-band and observe cessation.
    Fence,
    /// Terminate the child out-of-band and relaunch or retire per
    /// the permanent flag: permanent failures are not retried.
    Terminate { relaunch: bool },
}

impl SupervisionPolicy {
    /// Maps an event to policy. Permanent failures never relaunch;
    /// degraded reports continue unless the supervisor's own
    /// watchdog or bound already decided otherwise (that decision
    /// arrives as a separate fence/terminate, never through here).
    pub fn decide(event: &LifecycleEvent) -> Self {
        match event {
            LifecycleEvent::Ready => Self::Continue,
            LifecycleEvent::Degraded { .. } => Self::Continue,
            LifecycleEvent::Failed { permanent, .. } => {
                if *permanent {
                    Self::Terminate { relaunch: false }
                } else {
                    Self::Terminate { relaunch: true }
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ready_continues() {
        assert_eq!(
            SupervisionPolicy::decide(&LifecycleEvent::Ready),
            SupervisionPolicy::Continue
        );
    }

    #[test]
    fn degraded_does_not_dictate_fence() {
        assert_eq!(
            SupervisionPolicy::decide(&LifecycleEvent::Degraded {
                code: "acp.slow".to_string(),
            }),
            SupervisionPolicy::Continue,
        );
    }

    #[test]
    fn permanent_failure_never_relaunches() {
        assert_eq!(
            SupervisionPolicy::decide(&LifecycleEvent::Failed {
                code: "acp.missing_capability".to_string(),
                permanent: true,
            }),
            SupervisionPolicy::Terminate { relaunch: false },
        );
    }

    #[test]
    fn transient_failure_relaunches() {
        assert_eq!(
            SupervisionPolicy::decide(&LifecycleEvent::Failed {
                code: "acp.bootstrap_lost".to_string(),
                permanent: false,
            }),
            SupervisionPolicy::Terminate { relaunch: true },
        );
    }
}
