## Why

External configuration edits (bundle files, policies, users, coders, relay settings) have no defined moment of becoming effective: file writes, watcher events, and per-request rereads each act as ad-hoc authority, so routing, membership, policy, and reconciliation can disagree about which configuration governs. The operative public-send cutover is held until this contract lands reviewed (embeddable-runtime-api cutover gate, option (a) of record) — and contract review is not activation: approving this draft establishes the publication contract only, with no implementation evidence, no operative path, and no runtime knob.

## What Changes

- External edits take effect at successful serialized runtime publication — hot authority at publication, runtime-reconciled hosting applied online from the snapshot, restart-only fields desired at publication and applied at restart (desired bytes are never effective at runtime) — not at file write/rename, and not at the last reread a test happened to observe (option (a); option (b) weakened-semantics path remains the operator's explicit alternative with its own amendment and review).
- One per-runtime configuration authority publishes immutable effective snapshots under an instance-bound monotonic generation epoch (not a content hash: restoring old bytes must not resurrect an old authority generation); every field carries a hot / runtime-reconciled / restart-only activation classification with desired-versus-applied plus restart-required status.
- Final operation admission validates the publication generation under shared serialization against the current snapshot; preparation may use older snapshots for work avoidance, never as a grant.
- Publication sweeps pending (not finally admitted) operations; committed work is never retroactively cancelled by a sweep (separate D1 decision if the operator wants accepted-work cancellation).
- Layered capture/validation preserves current semantics: first-layer-wins whole-file replacement, union-by-bundle-id, optional-file absence, no fallback through malformed/unreadable earlier layers.
- Malformed/unreadable authority configuration yields explicit failed/unavailable publication status for the affected scope, denying new dependent admissions; last-good data is retained for diagnostics, never as an invisible fallback grant.
- No request-time configuration file IO on any relay operation path; watches are hints, content verification is evidence (background re-verification retained).

## Capabilities

### New Capabilities

- `managed-configuration-publication`: publication/source/failure/reconciliation semantics — effective-at-publication contract, ConfigAuthority with immutable snapshots and generation epochs, capture/validate/compile pipeline, explicit failure status, reconciler-consumes-snapshot rule — plus the uniform pending-operation protocol (Pending → Committed → Running → Terminal, pending-only sweep with dequeue ownership discipline).

### Modified Capabilities

Provisional for pre-review; frozen admission clauses are preserved, not amended:

- `bundle-lifecycle`: reconciler consumes the published snapshot instead of rereading disk during startup/reload (Dynamic Bundle File Watching; revision-checked completions).
- `delivery-quiescence`: final admission against the published generation under shared serialization (Policy Admission Snapshot); pending-sweep interaction with in-flight submission bookkeeping.
- `relay-identity`: evaluated at design time — uniform admission protocol must preserve "Update wins a race with delivery preparation" and "Admission wins a race with scope update" as stated (no amendment proposed).
- `relay-routing-layer`: evaluated at design time — uniform admission protocol must preserve "Narrowing wins before admission" as stated (no amendment proposed).

## Impact

- `src/configuration/` (capture/layer resolution reused, not forked), `src/relay/catalog.rs`, `src/relay/watcher.rs`, delivery admission spans, BundleCatalog consumers.
- Operator signal handling for the manual full-reconcile trigger (SIGHUP); no new wire surface.
- Watch groups deferred to a follow-up proposal; per-scope failure status covers v1 granularity.
- Consumer cutover gate: `embeddable-runtime-api` opens the operative public-send path only through its own separate cutover decision with independent ordering/composition evidence — this contract's approval keeps compile-time default-off with no runtime knob, establishes no implementation evidence, and activates nothing; `add-mcp-tools-public-api` tool contracts unchanged (thin consumers, no second authorization engine).
- Operator direction settled at pre-review (2026-12-05): (1) effective-at-publication semantics, option (a); (2) sweep pending/unadmitted only, no retroactive cancellation of committed work (accepted-work cancellation needs a separate D1 decision with its own wire-contract check).
