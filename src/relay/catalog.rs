//! The relay's live map of loaded bundles and the hosting intent it tracks for
//! each.
//!
//! Relay-wide rather than connection-scoped: the file watcher writes it as
//! bundles load, unload, and reload; the handlers and the host read it. A
//! connection never owns a catalog, it is handed one through
//! [`ConnectionServeContext`](super::ConnectionServeContext).

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard},
};

use crate::runtime::paths::BundleRuntimePaths;

/// Whether the relay should keep a bundle's sessions running. Seeded from the
/// bundle's effective autostart when the bundle enters the catalog — `Run` when
/// it autostarts, `Hold` otherwise (a per-bundle `autostart = false` or a
/// relay-wide `--no-autostart` both yield `Hold`) — and then toggled by the
/// operator at runtime via `up` (`Run`) and `down` (`Hold`).
///
/// It expresses *intent*, not live status: a `Run` bundle may still have zero
/// ready sessions, and a `Hold` bundle is simply one the relay must not bring up
/// on its own. The watcher only (re)starts a bundle whose intent is `Run`; a
/// `Hold` bundle absorbs configuration edits without being started. The intent
/// is per-process: it lives only as long as the catalog entry and is not
/// persisted across a relay restart (out of scope for the file watcher).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostingIntent {
    Run,
    Hold,
}

/// A loaded bundle's runtime paths together with the host-level state the relay
/// tracks for it across reconciliation. Folding the state into the catalog entry
/// binds it structurally to the bundle's lifetime: removing the entry (an
/// unload) drops the state with it, so there is no parallel collection to keep
/// consistent by hand.
struct CatalogEntry {
    paths: BundleRuntimePaths,
    hosting_intent: HostingIntent,
}

/// Map state guarded by one lock so a bundle lookup and its lifecycle epoch
/// read as one atomic snapshot: a watcher transition (epoch bump plus entry
/// replacement or removal) under the write guard can neither slip between a
/// Hello's lookup and its epoch capture nor the reverse.
#[derive(Default)]
struct CatalogState {
    bundles: HashMap<String, CatalogEntry>,
    /// Lifecycle generation per bundle name, bumped on every watcher unload
    /// and reload that tears sessions down. Removal keeps the counter as a
    /// tombstone so an unload-then-reload cycle cannot reuse an epoch a live
    /// binding captured.
    lifecycle_epochs: HashMap<String, u64>,
    /// Reloads with a published transition whose teardown/startup has not
    /// committed yet. A fresh Hello resolving after the sweep but before the
    /// commit observes the new epoch, so the epoch alone cannot refuse it;
    /// first-request admission also refuses while the flag is set.
    reload_in_flight: HashSet<String>,
}

/// Shared, mutable map from configured bundle name to its [`CatalogEntry`]
/// (resolved runtime paths plus host-level state). Cloned by reference (`Arc`)
/// across all connection workers so each accepted connection can look up its
/// bundle from the Hello frame.
///
/// The map is wrapped in an `RwLock` so the bundle file watcher can load,
/// unload, and reload bundles at runtime (the write side) while connection
/// handlers take short-lived read guards (the read side). No accessor holds a
/// guard across an `.await`: each one copies out what it needs and drops the
/// guard before returning, so the `await_holding_lock` lint is never tripped.
#[derive(Clone, Default)]
pub struct BundleCatalog {
    state: Arc<RwLock<CatalogState>>,
}

impl std::fmt::Debug for BundleCatalog {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        // RwLock contents are never observable without acquiring the lock, and
        // Debug-formatting while the lock is held could deadlock any thread
        // already partway through an inspect/print. Surface the structural
        // placeholder only.
        formatter
            .debug_struct("BundleCatalog")
            .finish_non_exhaustive()
    }
}

impl BundleCatalog {
    /// Builds a catalog from hosted bundle paths, defaulting every entry to
    /// `HostingIntent::Run`. Used where the entries are known to be running (the
    /// per-request ephemeral catalog) or where the intent is irrelevant (tests).
    pub fn from_paths(
        paths: impl IntoIterator<Item = BundleRuntimePaths>,
    ) -> Self {
        Self::from_entries(
            paths.into_iter().map(|paths| (paths, HostingIntent::Run)),
        )
    }

    /// Builds a catalog from hosted bundle paths each paired with its initial
    /// hosting intent. Used by the relay host at startup to seed `Hold` for the
    /// bundles that do not autostart.
    pub fn from_entries(
        entries: impl IntoIterator<Item = (BundleRuntimePaths, HostingIntent)>,
    ) -> Self {
        let bundles = entries
            .into_iter()
            .map(|(paths, hosting_intent)| {
                (
                    paths.bundle_name.clone(),
                    CatalogEntry {
                        paths,
                        hosting_intent,
                    },
                )
            })
            .collect();
        Self {
            state: Arc::new(RwLock::new(CatalogState {
                bundles,
                lifecycle_epochs: HashMap::new(),
                reload_in_flight: HashSet::new(),
            })),
        }
    }

    /// Returns the runtime paths for `bundle_name`, or `None` when no such
    /// bundle is currently loaded.
    pub(super) fn lookup(
        &self,
        bundle_name: &str,
    ) -> Option<BundleRuntimePaths> {
        self.lookup_with_epoch(bundle_name).0
    }

    /// Returns the runtime paths with the bundle's lifecycle epoch and
    /// reload-in-flight flag as one atomic snapshot: the epoch the watcher's
    /// unload/reload transitions bump, and whether a reload transition is
    /// published but uncommitted. A missing bundle yields its tombstone epoch
    /// (or zero when the name was never loaded) so an unload-then-reload
    /// cycle cannot replay an epoch a live binding captured.
    pub(super) fn lookup_with_epoch(
        &self,
        bundle_name: &str,
    ) -> (Option<BundleRuntimePaths>, u64, bool) {
        let state = self.read();
        (
            state
                .bundles
                .get(bundle_name)
                .map(|entry| entry.paths.clone()),
            state
                .lifecycle_epochs
                .get(bundle_name)
                .copied()
                .unwrap_or(0),
            state.reload_in_flight.contains(bundle_name),
        )
    }

    /// Returns a snapshot of every currently loaded bundle's paths. Used by the
    /// relay host to derive its shutdown cleanup list from the live catalog (so
    /// bundles loaded or unloaded at runtime are reflected) and internally to
    /// replay relay-wide UI snapshots across every loaded bundle.
    pub fn snapshot(&self) -> Vec<BundleRuntimePaths> {
        self.read()
            .bundles
            .values()
            .map(|entry| entry.paths.clone())
            .collect()
    }

    /// Whether `other` is the same shared registry object: two clones made
    /// from one construction share one inner map, while two independent
    /// constructions never do. Used by the domain-pair registry to tell a
    /// harmless re-registration of the identical pair from a conflicting
    /// replacement, without comparing bundle contents. Experimental-gated
    /// with the wiring surface that is its only reader.
    #[cfg(feature = "experimental-public-send")]
    pub(in crate::relay) fn same_identity_as(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.state, &other.state)
    }

    /// Removes a bundle from the registry in place. Bundles that fail
    /// startup are removed from the installed catalog the same way rather
    /// than served from a stale snapshot: all holders of the shared map
    /// observe the removal, so a failed bundle stops resolving everywhere
    /// at once. Experimental-gated with the wiring surface that relies on
    /// the shared identity.
    #[cfg(feature = "experimental-public-send")]
    pub(crate) fn remove_bundle(&self, bundle_name: &str) {
        self.write().bundles.remove(bundle_name);
    }

    /// Returns the set of currently loaded bundle names. Used by the watcher to
    /// diff the loaded set against the on-disk set during reconciliation.
    pub(super) fn loaded_bundle_names(&self) -> HashSet<String> {
        self.read().bundles.keys().cloned().collect()
    }

    /// Inserts or replaces a loaded bundle with an explicit hosting intent. Held
    /// by the watcher's write side when a new bundle file is detected (intent
    /// derived from the bundle's effective autostart) or a modified bundle is
    /// reloaded (always `Run` — a held bundle's reload is suppressed before it
    /// reaches here).
    pub(super) fn insert(
        &self,
        paths: BundleRuntimePaths,
        hosting_intent: HostingIntent,
    ) {
        let bundle_name = paths.bundle_name.clone();
        self.write().bundles.insert(
            bundle_name,
            CatalogEntry {
                paths,
                hosting_intent,
            },
        );
    }

    /// Begins a watcher reload: bumps the lifecycle epoch, replaces the
    /// entry (preserving intent), and marks the reload in flight, all under
    /// one write guard. Held before the sweep so every waiter published
    /// after this point carries the new epoch, and first-request admission
    /// refuses while the flag is set — including fresh Hellos that resolve
    /// after the sweep but before the commit.
    pub(super) fn begin_reload_transition(&self, paths: BundleRuntimePaths) {
        let mut state = self.write();
        let bundle_name = paths.bundle_name.clone();
        let hosting_intent = state
            .bundles
            .get(&bundle_name)
            .map(|entry| entry.hosting_intent)
            .unwrap_or(HostingIntent::Run);
        state.bundles.insert(
            bundle_name.clone(),
            CatalogEntry {
                paths,
                hosting_intent,
            },
        );
        bump_epoch(&mut state, &bundle_name);
        state.reload_in_flight.insert(bundle_name);
    }

    /// Commits a begun reload: clears the in-flight flag. The entry was
    /// replaced at begin; a fresh Hello after this point binds the committed
    /// generation and dispatches.
    pub(super) fn end_reload_transition(&self, bundle_name: &str) {
        self.write().reload_in_flight.remove(bundle_name);
    }

    /// Aborts a begun reload: removes the entry while bumping its epoch and
    /// clearing the in-flight flag, all under one write guard. A Hello that
    /// resolved before the abort fails admission on the removal; one that
    /// arrives after fails fast at lookup.
    pub(super) fn abort_reload_transition(
        &self,
        bundle_name: &str,
    ) -> Option<BundleRuntimePaths> {
        let mut state = self.write();
        bump_epoch(&mut state, bundle_name);
        state.reload_in_flight.remove(bundle_name);
        state.bundles.remove(bundle_name).map(|entry| entry.paths)
    }

    /// Removes a loaded bundle while bumping its lifecycle epoch under the
    /// same write guard, keeping the counter as a tombstone. Held by the
    /// watcher's unload path: a Hello that resolved the entry before the
    /// transition captures the old epoch and its first request observes the
    /// removal.
    pub(super) fn remove_with_epoch_bump(
        &self,
        bundle_name: &str,
    ) -> Option<BundleRuntimePaths> {
        let mut state = self.write();
        bump_epoch(&mut state, bundle_name);
        state.bundles.remove(bundle_name).map(|entry| entry.paths)
    }

    /// Records the operator's hosting intent on the bundle's catalog entry. Set
    /// to `Hold` by the `down` handler and `Run` by the `up` handler. A no-op
    /// when the bundle is not loaded — intent is meaningful only for a bundle
    /// that exists, and a missing entry carries no state to leak.
    pub(super) fn set_intent(
        &self,
        bundle_name: &str,
        hosting_intent: HostingIntent,
    ) {
        if let Some(entry) = self.write().bundles.get_mut(bundle_name) {
            entry.hosting_intent = hosting_intent;
        }
    }

    /// Returns whether `bundle_name` is currently held — i.e. the relay must not
    /// start it on its own. `false` when the bundle is not loaded. The host
    /// prepare path's paused-window test reads this to prove tentative
    /// entries are `Hold` before promotion.
    pub(crate) fn is_held(&self, bundle_name: &str) -> bool {
        self.read()
            .bundles
            .get(bundle_name)
            .is_some_and(|entry| entry.hosting_intent == HostingIntent::Hold)
    }

    /// Acquires the read guard, recovering from poisoning.
    ///
    /// A poisoned lock means a writer panicked mid-update; the map itself stays
    /// internally consistent, so recovering the guard is preferable to
    /// propagating the panic to every connection handler that looks up a bundle.
    fn read(&self) -> RwLockReadGuard<'_, CatalogState> {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, CatalogState> {
        self.state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Bumps a bundle's lifecycle epoch, saturating rather than wrapping so an
/// epoch a live binding captured never compares equal again after overflow.
fn bump_epoch(state: &mut CatalogState, bundle_name: &str) {
    let epoch = state
        .lifecycle_epochs
        .entry(bundle_name.to_string())
        .or_insert(0);
    *epoch = epoch.saturating_add(1);
}

#[cfg(test)]
mod tests {
    /// A cloned catalog shares the underlying map: inserts through one
    /// handle are visible through the other. This shared identity is what
    /// lets watcher-driven bundle load/unload flow to every dispatch
    /// wiring cloned from the same installed pair — and what makes two
    /// independent constructions detectably different objects.
    /// Experimental-gated with the wiring surface that relies on it.
    #[cfg(feature = "experimental-public-send")]
    #[test]
    fn cloned_catalog_shares_live_map() {
        use tempfile::TempDir;

        use super::super::HostingIntent;
        use super::BundleCatalog;
        use crate::runtime::paths::BundleRuntimePaths;

        fn test_paths(
            state_root: &std::path::Path,
            name: &str,
        ) -> BundleRuntimePaths {
            BundleRuntimePaths::resolve(state_root, name)
                .expect("test bundle paths resolve")
        }

        let root = TempDir::new().expect("temporary state root");
        let state_root = root.path().join("state");
        let installed = BundleCatalog::from_entries([(
            test_paths(&state_root, "party"),
            HostingIntent::Run,
        )]);
        let alias = installed.clone();
        assert!(
            installed.same_identity_as(&alias),
            "a clone shares the installed identity"
        );
        alias.insert(test_paths(&state_root, "other"), HostingIntent::Run);
        assert!(
            installed.loaded_bundle_names().contains("other"),
            "in-place inserts are visible through every shared handle"
        );
        alias.remove_bundle("other");
        assert!(
            !installed.loaded_bundle_names().contains("other"),
            "in-place removals are visible through every shared handle"
        );
        let independent = BundleCatalog::from_entries([(
            test_paths(&state_root, "party"),
            HostingIntent::Run,
        )]);
        assert!(
            !installed.same_identity_as(&independent),
            "an independent construction is detectably distinct"
        );
    }
}
