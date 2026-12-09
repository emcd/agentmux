//! Supervisor-owned adapter generations: one owner per target.
//!
//! The supervisor issues generation ids monotonically per
//! (runtime instance, target): never reused, never reset, never
//! restarted at 1. Authorization, correlation, and stale-reply
//! invalidation bind to the (instance, target, generation) triple —
//! uniqueness is never inferred from generation alone, and late
//! traffic from a superseded generation is stale by inequality.
//!
//! This ledger is the supervision model's share of the absorbed
//! per-target generation work: construction and replacement advance
//! the counter, and outcomes name the generation that produced them
//! so a superseded generation's late write is attributable to it.
//! (The in-process ACP driver keeps its narrower exclusion remedy;
//! adapter generations route through this lifecycle.)

use std::collections::HashMap;
use std::sync::Mutex;

/// Supervisor runtime instance id, issued once per supervisor start.
/// A new instance never matches old tags, so restart starts with
/// empty currency and no durable store is mandated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceId(String);

impl InstanceId {
    /// Issues a fresh instance id. Random per start: uniqueness
    /// across restarts is probabilistic, which is all the tag check
    /// needs — the check rejects foreign tags, it never accepts on
    /// instance alone.
    pub fn fresh() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::{SystemTime, UNIX_EPOCH};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let pid = std::process::id();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        Self(format!("rt-{pid}-{nanos:x}-{seq}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Per-target adapter generation ledger, owned relay-side and
/// bound to one supervisor instance at construction. Generations
/// are meaningless without the instance: a tag from a previous
/// instance never matches, so currency starts empty on restart.
#[derive(Debug)]
pub(crate) struct AdapterGenerationLedger {
    instance: InstanceId,
    state: Mutex<HashMap<String, u64>>,
}

impl AdapterGenerationLedger {
    pub(crate) fn new(instance: InstanceId) -> Self {
        Self {
            instance,
            state: Mutex::new(HashMap::new()),
        }
    }

    /// Issues the next generation for a target: first construction
    /// yields 1, every attempt advances by exactly one. Only the
    /// owning supervisor issues, and every attempt spends a number
    /// — the ledger is the spent counter, never reused — while the
    /// slot (not the ledger) carries admission authority, so a
    /// retry after clean teardown issues fresh without reuse.
    pub(crate) fn issue(&self, target: &str) -> u64 {
        let mut state = self.state.lock().expect("ledger poisoned");
        let next = state.get(target).copied().unwrap_or(0) + 1;
        state.insert(target.to_string(), next);
        next
    }

    /// Current generation for a target, if any was ever issued.
    pub(crate) fn current(&self, target: &str) -> Option<u64> {
        self.state
            .lock()
            .expect("ledger poisoned")
            .get(target)
            .copied()
    }

    /// Whether `generation` still owns the target under this
    /// instance. A cross-instance numeric match is stale: the
    /// instance is part of the binding, never inferred.
    pub(crate) fn is_current(
        &self,
        target: &str,
        generation: u64,
        instance: &InstanceId,
    ) -> bool {
        *instance == self.instance && self.current(target) == Some(generation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger() -> (InstanceId, AdapterGenerationLedger) {
        let instance = InstanceId::fresh();
        let ledger = AdapterGenerationLedger::new(instance.clone());
        (instance, ledger)
    }

    #[test]
    fn first_issue_starts_at_one() {
        let (_, ledger) = ledger();
        assert_eq!(ledger.issue("alpha"), 1);
    }

    #[test]
    fn replacement_advances_by_one() {
        let (_, ledger) = ledger();
        assert_eq!(ledger.issue("alpha"), 1);
        assert_eq!(ledger.issue("alpha"), 2);
    }

    #[test]
    fn targets_have_independent_sequences() {
        let (_, ledger) = ledger();
        assert_eq!(ledger.issue("alpha"), 1);
        assert_eq!(ledger.issue("beta"), 1);
        assert_eq!(ledger.issue("alpha"), 2);
    }

    #[test]
    fn superseded_generation_is_stale() {
        let (instance, ledger) = ledger();
        let first = ledger.issue("alpha");
        ledger.issue("alpha");
        assert!(!ledger.is_current("alpha", first, &instance));
        assert!(ledger.is_current("alpha", 2, &instance));
    }

    #[test]
    fn cross_instance_numeric_match_is_stale() {
        let (_, first_ledger) = ledger();
        let (second_instance, second_ledger) = ledger();
        first_ledger.issue("alpha");
        second_ledger.issue("alpha");
        assert!(
            !first_ledger.is_current("alpha", 1, &second_instance),
            "same number, foreign instance: stale",
        );
        assert!(
            !second_ledger.is_current("alpha", 1, &first_ledger.instance),
            "symmetric: stale both ways",
        );
    }

    #[test]
    fn unknown_target_has_no_current() {
        let (_, ledger) = ledger();
        assert_eq!(ledger.current("ghost"), None);
    }

    #[test]
    fn fresh_instances_differ() {
        assert_ne!(InstanceId::fresh().as_str(), InstanceId::fresh().as_str());
    }
}
