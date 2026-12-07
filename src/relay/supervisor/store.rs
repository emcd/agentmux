//! Supervisor-owned resume store with immutable per-generation namespaces.
//!
//! The relay holds canonical identity, current generation currency,
//! and the resume bytes (never parsing blobs). Each generation writes
//! into its own immutable namespace and never mutates another's:
//! a superseded generation's late write is fenced by tag, and a
//! duplicate write-id is rejected without touching state. Admission
//! (tag equals current, under supervisor serialization) and commit
//! (apply write / advance pointer) execute as one serialized step —
//! from any adapter's perspective there is no check-then-act gap,
//! because the adapter performs no check. Hydration is served BY the
//! supervisor TO the new generation at bind. Import is an explicit
//! supervisor-driven step within the instance; cross-restart import
//! does not exist (a fresh instance id starts with empty currency).

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use super::failures::TransportFailure;

/// Opaque blob namespace per generation: write-ids applied under it.
#[derive(Debug, Default)]
struct Namespace {
    blobs: HashMap<String, Vec<u8>>,
    applied_ids: HashSet<String>,
}

/// The resume store. All interior mutation happens under one mutex:
/// the mutex IS the supervisor serialization for admit-then-commit.
#[derive(Debug, Default)]
pub(crate) struct ResumeStore {
    state: Mutex<StoreState>,
}

#[derive(Debug, Default)]
// Fields serve the traffic-owned persist path (retention budget
// and id set) alongside the owner-driven publish path; pinned here
// so the bound cannot drift before the traffic slice lands.
#[allow(dead_code)]
struct StoreState {
    instance: Option<String>,
    current_generation: Option<u64>,
    namespaces: HashMap<u64, Namespace>,
    max_retained_write_ids: usize,
}

impl ResumeStore {
    pub(crate) fn new(max_retained_write_ids: usize) -> Self {
        Self {
            state: Mutex::new(StoreState {
                max_retained_write_ids,
                ..StoreState::default()
            }),
        }
    }

    /// Opens currency for a fresh supervisor instance. Prior
    /// namespaces are dropped: no stale generation's state is
    /// readable, and a load before any publish reports
    /// no-current-generation distinctly from a fence rejection.
    pub(crate) fn open_instance(&self, instance: &str) {
        let mut state = self.state.lock().expect("store poisoned");
        state.instance = Some(instance.to_string());
        state.current_generation = None;
        state.namespaces.clear();
    }

    /// Publishes a generation with an explicit audited import of
    /// the previous namespace, in one serialized step. Returns the
    /// imported entry count for audit (the owner inscribes it;
    /// import is never silent). Import copies content only —
    /// currency still advances to the new generation, and the old
    /// namespace stays immutable history. A `None` previous starts
    /// the namespace empty.
    pub(crate) fn publish_with_import(
        &self,
        generation: u64,
        previous: Option<u64>,
    ) -> usize {
        let mut state = self.state.lock().expect("store poisoned");
        let imported: Vec<(String, Vec<u8>)> = previous
            .and_then(|prev| state.namespaces.get(&prev))
            .map(|namespace| {
                namespace
                    .blobs
                    .iter()
                    .map(|(id, blob)| (id.clone(), blob.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let count = imported.len();
        let namespace = state.namespaces.entry(generation).or_default();
        for (id, blob) in imported {
            namespace.blobs.insert(id.clone(), blob);
            namespace.applied_ids.insert(id);
        }
        state.current_generation = Some(generation);
        count
    }

    /// Owner-side currency read: the last published namespace,
    /// staging the resume source for the next bind.
    pub(crate) fn current_generation(&self) -> Option<u64> {
        self.state
            .lock()
            .expect("store poisoned")
            .current_generation
    }

    /// Admits and commits a persist write as one serialized step.
    /// Rejects: foreign instance, no current generation (distinct
    /// no-current code), wrong tag (superseded generation),
    /// duplicate write-id, and retention exhaustion. The reply
    /// contract is post-commit: the caller sends the wire reply
    /// only after this returns. Traffic-slice entry point (persist
    /// RPC): pinned and unit-covered here so the contract cannot
    /// drift before the traffic slice lands.
    #[allow(dead_code)]
    pub(crate) fn persist(
        &self,
        instance: &str,
        tag_generation: u64,
        write_id: &str,
        blob: Vec<u8>,
    ) -> Result<(), TransportFailure> {
        let mut state = self.state.lock().expect("store poisoned");
        if state.instance.as_deref() != Some(instance) {
            return Err(TransportFailure::binding(
                "persist from a foreign supervisor instance",
                None,
            ));
        }
        let Some(current) = state.current_generation else {
            return Err(TransportFailure::binding(
                "no current generation: persist before first publish",
                None,
            ));
        };
        if tag_generation != current {
            return Err(TransportFailure::superseded_generation(
                format!(
                    "write tagged {tag_generation} is superseded by {current}"
                ),
                None,
            ));
        }
        let max_retained = state.max_retained_write_ids;
        let namespace = state.namespaces.entry(current).or_default();
        if !namespace.applied_ids.insert(write_id.to_string()) {
            return Err(TransportFailure::membership(
                format!("duplicate persist write_id {write_id}"),
                None,
            ));
        }
        if namespace.applied_ids.len() > max_retained {
            namespace.applied_ids.remove(write_id);
            return Err(TransportFailure::persistence_retention_full(
                "retained write-id budget exhausted for this namespace",
                None,
            ));
        }
        namespace.blobs.insert(write_id.to_string(), blob);
        Ok(())
    }

    /// Hydrates a generation at bind: the snapshot bytes for the
    /// current namespace. Empty when nothing was ever persisted.
    /// Never serves a superseded namespace as current.
    pub(crate) fn hydrate(&self) -> Vec<(String, Vec<u8>)> {
        let state = self.state.lock().expect("store poisoned");
        let Some(current) = state.current_generation else {
            return Vec::new();
        };
        state
            .namespaces
            .get(&current)
            .map(|namespace| {
                namespace
                    .blobs
                    .iter()
                    .map(|(id, blob)| (id.clone(), blob.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> ResumeStore {
        let store = ResumeStore::new(1024);
        store.open_instance("rt-1");
        store
    }

    #[test]
    fn persist_before_publish_reports_no_current() {
        let store = store();
        let Err(failure) = store.persist("rt-1", 7, "w1", b"blob".to_vec())
        else {
            panic!("persist before publish must refuse")
        };
        assert_eq!(failure.code, "relay.binding");
    }

    #[test]
    fn superseded_tag_rejected_before_id_lookup() {
        let store = store();
        store.publish_with_import(7, None);
        store.publish_with_import(8, None);
        let Err(failure) = store.persist("rt-1", 7, "w1", b"blob".to_vec())
        else {
            panic!("superseded tag must refuse")
        };
        assert_eq!(failure.code, "relay.superseded_generation");
        assert!(store.hydrate().is_empty(), "refused write leaves no state",);
    }

    #[test]
    fn duplicate_write_id_rejected_without_mutation() {
        let store = store();
        store.publish_with_import(7, None);
        store
            .persist("rt-1", 7, "w1", b"one".to_vec())
            .expect("first applies");
        let Err(failure) = store.persist("rt-1", 7, "w1", b"two".to_vec())
        else {
            panic!("duplicate must refuse")
        };
        assert_eq!(failure.code, "relay.membership");
        let hydrated = store.hydrate();
        assert_eq!(hydrated.len(), 1);
        assert_eq!(hydrated[0].1, b"one".to_vec());
    }

    #[test]
    fn retention_exhaustion_refuses() {
        let store = ResumeStore::new(1);
        store.open_instance("rt-1");
        store.publish_with_import(7, None);
        store
            .persist("rt-1", 7, "w1", b"one".to_vec())
            .expect("first applies");
        let Err(failure) = store.persist("rt-1", 7, "w2", b"two".to_vec())
        else {
            panic!("exhaustion must refuse")
        };
        assert_eq!(failure.code, "relay.persistence_retention_full");
    }

    #[test]
    fn new_generation_starts_empty_namespace() {
        let store = store();
        store.publish_with_import(7, None);
        store
            .persist("rt-1", 7, "w1", b"one".to_vec())
            .expect("applies");
        store.publish_with_import(8, None);
        assert!(store.hydrate().is_empty(), "fresh namespace starts empty",);
    }

    #[test]
    fn restart_empties_currency() {
        let store = store();
        store.publish_with_import(7, None);
        store
            .persist("rt-1", 7, "w1", b"one".to_vec())
            .expect("applies");
        store.open_instance("rt-2");
        assert_eq!(store.current_generation(), None);
        assert!(store.hydrate().is_empty());
    }

    #[test]
    fn foreign_instance_persist_refuses() {
        let store = store();
        store.publish_with_import(7, None);
        let Err(failure) = store.persist("rt-9", 7, "w1", b"one".to_vec())
        else {
            panic!("foreign instance must refuse")
        };
        assert_eq!(failure.code, "relay.binding");
        assert!(store.hydrate().is_empty());
    }

    #[test]
    fn publish_with_import_carries_history_explicitly() {
        let store = store();
        store.publish_with_import(7, None);
        store
            .persist("rt-1", 7, "w1", b"one".to_vec())
            .expect("applies");
        let imported = store.publish_with_import(8, Some(7));
        assert_eq!(imported, 1);
        let hydrated = store.hydrate();
        assert_eq!(hydrated.len(), 1);
        assert_eq!(hydrated[0].1, b"one".to_vec());
        // The old namespace stays immutable history: no aliasing.
        store.publish_with_import(9, Some(8));
        assert_eq!(store.hydrate().len(), 1);
    }

    #[test]
    fn publish_without_import_starts_empty() {
        let store = store();
        store.publish_with_import(7, None);
        store
            .persist("rt-1", 7, "w1", b"one".to_vec())
            .expect("applies");
        let imported = store.publish_with_import(8, None);
        assert_eq!(imported, 0);
        assert!(store.hydrate().is_empty());
    }
}
