//! Watchdog deadlines, in-flight bounds, and packing membership.
//!
//! The supervisor owns every deadline it enforces: per-attempt ack
//! watchdogs sourced from negotiated latency declarations plus the
//! deployment margin, outer bounds on concurrent submits, choices,
//! and looks, and structural validation of packing membership before
//! anything is forwarded. Human-paced choice waits are explicitly
//! out of this bounded set — they follow the operator ceiling, not
//! a protocol deadline.

use std::time::{Duration, Instant};

use super::failures::TransportFailure;

/// Per-attempt ack watchdog: the deadline is declared latency plus
/// margin from the framed-write dispatch timestamp on the
/// supervisor clock. Missing, invalid, unbounded, or
/// above-maximum declarations refuse the binding before any
/// operation traffic — never silent defaults.
#[derive(Clone, Debug)]
pub struct Watchdog {
    deadline: Instant,
}

impl Watchdog {
    /// Starts the watchdog at dispatch. `declared_ms` is the
    /// handshake latency declaration for the content type;
    /// `margin_ms` is the deployment margin (required > 0).
    /// Returns the deadline, or a typed refusal for an invalid
    /// declaration or overflowing arithmetic.
    pub fn start(
        declared_ms: u64,
        margin_ms: u64,
        max_acceptable_ms: u64,
        now: Instant,
    ) -> Result<(Self, Duration), TransportFailure> {
        if declared_ms == 0 {
            return Err(TransportFailure::latency_declaration(
                "declared ack latency of 0 is invalid",
                None,
            ));
        }
        if margin_ms == 0 {
            return Err(TransportFailure::latency_declaration(
                "watchdog margin of 0 is invalid",
                None,
            ));
        }
        if declared_ms > max_acceptable_ms {
            return Err(TransportFailure::latency_declaration(
                format!(
                    "declared latency {declared_ms}ms exceeds maximum {max_acceptable_ms}ms"
                ),
                None,
            ));
        }
        let total = declared_ms.checked_add(margin_ms).ok_or_else(|| {
            TransportFailure::latency_declaration(
                "watchdog deadline arithmetic overflows",
                None,
            )
        })?;
        let timeout = Duration::from_millis(total);
        Ok((
            Self {
                deadline: now + timeout,
            },
            timeout,
        ))
    }

    /// Whether the watchdog has fired as of `now`. Firing resolves
    /// `SubmissionUnknown` on the trigger — never on absence-of-ack
    /// alone while the attempt is young — with no blind replay.
    pub fn is_due(&self, now: Instant) -> bool {
        now >= self.deadline
    }
}

/// In-flight bounds per supervised binding, resolved down at
/// handshake. An operation arriving beyond its bound is refused
/// immediately with a typed backpressure failure naming the
/// exhausted bound — never queued unboundedly, never silently
/// dropped. Hitting a bound is abnormal and inscribed by the
/// caller.
#[derive(Clone, Debug)]
pub struct InflightBounds {
    submits: BoundedSlot,
    choices: BoundedSlot,
    looks: BoundedSlot,
}

#[derive(Clone, Debug)]
struct BoundedSlot {
    cap: u32,
    held: u32,
    name: &'static str,
}

impl InflightBounds {
    pub fn new(submits: u32, choices: u32, looks: u32) -> Self {
        Self {
            submits: BoundedSlot {
                cap: submits,
                held: 0,
                name: "submits",
            },
            choices: BoundedSlot {
                cap: choices,
                held: 0,
                name: "choices",
            },
            looks: BoundedSlot {
                cap: looks,
                held: 0,
                name: "looks",
            },
        }
    }

    pub fn acquire_submit(&mut self) -> Result<(), TransportFailure> {
        self.submits.acquire()
    }

    pub fn acquire_choice(&mut self) -> Result<(), TransportFailure> {
        self.choices.acquire()
    }

    pub fn acquire_look(&mut self) -> Result<(), TransportFailure> {
        self.looks.acquire()
    }

    pub fn release_submit(&mut self) {
        self.submits.release();
    }

    pub fn release_choice(&mut self) {
        self.choices.release();
    }

    pub fn release_look(&mut self) {
        self.looks.release();
    }
}

impl BoundedSlot {
    fn acquire(&mut self) -> Result<(), TransportFailure> {
        if self.held >= self.cap {
            return Err(TransportFailure::backpressure(
                self.name,
                format!("{} in-flight bound exhausted", self.name),
            ));
        }
        self.held += 1;
        Ok(())
    }

    fn release(&mut self) {
        self.held = self.held.saturating_sub(1);
    }
}

/// A submit's declared packing membership: the exact member list,
/// the adapter generation binding, and one correlation shared by
/// all members. Packing is per-target under the single-target
/// scope. This is the validation core the traffic slice calls
/// before forwarding: one ack answers for exactly the declared
/// members, no subset and no superset. Open-correlation tracking
/// (whether the correlation is currently open) stays with the
/// traffic slice, which owns the pending-call table.
#[derive(Clone, Debug)]
pub struct PackingDeclaration {
    pub target_session: String,
    pub adapter_generation: u64,
    pub correlation_id: String,
    pub members: Vec<String>,
}

impl PackingDeclaration {
    /// Validates the declaration against the bound target, the
    /// current generation, and the framed members — before
    /// forwarding. One ack answers for exactly the declared
    /// members: undeclared framed members, missing declared
    /// members (partial forwarding), generation mismatch, wrong
    /// target, duplicate framed members, and empty declarations
    /// all reject the whole submit; partial forwarding SHALL NOT
    /// occur. Whether the correlation is currently open is checked
    /// by the traffic slice against its pending-call table, not
    /// here.
    pub fn validate_for_forward(
        &self,
        bound_target: &str,
        current_generation: u64,
        framed_members: &[String],
    ) -> Result<(), TransportFailure> {
        if self.target_session != bound_target {
            return Err(TransportFailure::scope(
                format!(
                    "packing target {:?} through instance bound to {:?}",
                    self.target_session, bound_target
                ),
                None,
            ));
        }
        if self.adapter_generation != current_generation {
            return Err(TransportFailure::superseded_generation(
                format!(
                    "packing generation {} is superseded by {current_generation}",
                    self.adapter_generation
                ),
                None,
            ));
        }
        if self.members.is_empty() {
            return Err(TransportFailure::membership(
                "submit declares no members",
                None,
            ));
        }
        let mut seen = std::collections::HashSet::new();
        for member in framed_members {
            if !seen.insert(member) {
                return Err(TransportFailure::membership(
                    format!("duplicate framed member {member:?}"),
                    None,
                ));
            }
            if !self.members.contains(member) {
                return Err(TransportFailure::membership(
                    format!("undeclared member {member:?}"),
                    None,
                ));
            }
        }
        for member in &self.members {
            if !framed_members.contains(member) {
                return Err(TransportFailure::membership(
                    format!("declared member {member:?} missing from frame"),
                    None,
                ));
            }
        }
        Ok(())
    }
}

/// Resolves the effective event rate from the negotiated caps for
/// the flood rule. Pure helper so the traffic slice shares one
/// definition of the bound. Not yet called: the flood enforcement
/// lands with the traffic slice; the definition is pinned here so
/// the bound cannot drift between slices.
#[allow(dead_code)]
pub fn event_budget_per_window(
    max_events_per_second: u32,
    window_seconds: u32,
) -> u64 {
    u64::from(max_events_per_second) * u64::from(window_seconds.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watchdog_fires_on_declared_plus_margin() {
        let now = Instant::now();
        let (watchdog, timeout) = Watchdog::start(5_000, 1_000, 300_000, now)
            .expect("valid declaration starts");
        assert_eq!(timeout, Duration::from_millis(6_000));
        assert!(!watchdog.is_due(now));
        assert!(watchdog.is_due(now + timeout));
    }

    #[test]
    fn zero_declared_latency_refuses() {
        let now = Instant::now();
        let Err(failure) = Watchdog::start(0, 1_000, 300_000, now) else {
            panic!("zero declaration must refuse")
        };
        assert_eq!(failure.code, "relay.validation_latency_declaration");
    }

    #[test]
    fn zero_margin_refuses() {
        let now = Instant::now();
        assert!(Watchdog::start(5_000, 0, 300_000, now).is_err());
    }

    #[test]
    fn above_maximum_refuses() {
        let now = Instant::now();
        assert!(Watchdog::start(600_000, 1_000, 300_000, now).is_err());
    }

    #[test]
    fn overflow_refuses() {
        let now = Instant::now();
        assert!(Watchdog::start(u64::MAX, 1, u64::MAX, now).is_err());
    }

    #[test]
    fn bounds_refuse_with_named_bound() {
        let mut bounds = InflightBounds::new(1, 1, 1);
        bounds.acquire_submit().expect("first acquires");
        let Err(failure) = bounds.acquire_submit() else {
            panic!("second submit must refuse")
        };
        assert_eq!(failure.code, "relay.backpressure");
        bounds.release_submit();
        bounds.acquire_submit().expect("release frees the slot");
    }

    #[test]
    fn choice_and_look_bounds_are_independent() {
        let mut bounds = InflightBounds::new(1, 1, 1);
        bounds.acquire_submit().expect("submit acquires");
        bounds.acquire_choice().expect("choice independent");
        bounds.acquire_look().expect("look independent");
    }

    #[test]
    fn undeclared_member_rejects_before_forward() {
        let declaration = PackingDeclaration {
            target_session: "alpha".to_string(),
            adapter_generation: 3,
            correlation_id: "c1".to_string(),
            members: vec!["a".to_string(), "b".to_string()],
        };
        let Err(failure) = declaration.validate_for_forward(
            "alpha",
            3,
            &["a".to_string(), "c".to_string()],
        ) else {
            panic!("undeclared member must reject")
        };
        assert_eq!(failure.code, "relay.membership");
    }

    #[test]
    fn generation_mismatched_packing_rejects_whole_submit() {
        let declaration = PackingDeclaration {
            target_session: "alpha".to_string(),
            adapter_generation: 2,
            correlation_id: "c1".to_string(),
            members: vec!["a".to_string()],
        };
        let Err(failure) =
            declaration.validate_for_forward("alpha", 3, &["a".to_string()])
        else {
            panic!("stale generation must reject")
        };
        assert_eq!(failure.code, "relay.superseded_generation");
    }

    #[test]
    fn cross_target_packing_rejected() {
        let declaration = PackingDeclaration {
            target_session: "beta".to_string(),
            adapter_generation: 3,
            correlation_id: "c1".to_string(),
            members: vec!["a".to_string()],
        };
        let Err(failure) =
            declaration.validate_for_forward("alpha", 3, &["a".to_string()])
        else {
            panic!("cross-target must reject")
        };
        assert_eq!(failure.code, "relay.scope");
    }

    #[test]
    fn matching_packing_validates() {
        let declaration = PackingDeclaration {
            target_session: "alpha".to_string(),
            adapter_generation: 3,
            correlation_id: "c1".to_string(),
            members: vec!["a".to_string(), "b".to_string()],
        };
        declaration
            .validate_for_forward(
                "alpha",
                3,
                &["a".to_string(), "b".to_string()],
            )
            .expect("matching packing forwards");
    }

    #[test]
    fn subset_frame_rejects_partial_forwarding() {
        let declaration = PackingDeclaration {
            target_session: "alpha".to_string(),
            adapter_generation: 3,
            correlation_id: "c1".to_string(),
            members: vec!["a".to_string(), "b".to_string()],
        };
        let Err(failure) =
            declaration.validate_for_forward("alpha", 3, &["a".to_string()])
        else {
            panic!("declared-but-missing member must reject")
        };
        assert_eq!(failure.code, "relay.membership");
    }

    #[test]
    fn duplicate_framed_member_rejects() {
        let declaration = PackingDeclaration {
            target_session: "alpha".to_string(),
            adapter_generation: 3,
            correlation_id: "c1".to_string(),
            members: vec!["a".to_string()],
        };
        let Err(failure) = declaration.validate_for_forward(
            "alpha",
            3,
            &["a".to_string(), "a".to_string()],
        ) else {
            panic!("duplicate framed member must reject")
        };
        assert_eq!(failure.code, "relay.membership");
    }

    #[test]
    fn event_budget_is_rate_times_window() {
        assert_eq!(event_budget_per_window(100, 1), 100);
        assert_eq!(event_budget_per_window(100, 3), 300);
    }
}
