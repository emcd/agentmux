## 1. Authority and Snapshot Model

- [ ] 1.1 Define `ConfigAuthority` ownership (per `RelayRuntime`), immutable effective snapshot shape, and instance-bound monotonic generation epoch.
- [ ] 1.2 Build the off-admission-path capture/validate/compile pipeline reusing the existing parser/layer resolver (no third loader), preserving first-layer-wins, union-by-bundle-id, absence, and no-fallback semantics.
- [ ] 1.3 Add content-digest duplicate suppression for automatic runs (content digest + provenance + failure status identical to published means no new generation, healthy or failed, reporting the existing generation); managed replays and forced runs publish failed-identical scopes anew; per-scope healthy/failed units so unrelated failures never force phantom publications.

## 2. Publication Barrier and Final Admission

- [ ] 2.1 Implement the per-runtime admission/publication barrier (exclusive publish side, shared admission span) with no file IO, teardown/spawn, network, or queue scanning under the guard.
- [ ] 2.2 Rework final operation admission to hold the shared span continuously from snapshot read through visible committed insertion (mailbox enqueue, authoritative state record, or fixed filtered result for discovery), revalidate credential/registration/authority from memory-resident state (no file IO under the barrier; pre-span disk reads never suffice as the grant), resolve and recheck the entire route, and emit success only after insertion completes (the insertion is the linearization point); implement the separate mutation-in-progress fence for durable-spanning commits with install-before-attempt, no-hold-across-I/O, drop-guards-then-recheck, and resolve-and-clear semantics; implement one-owner-per-conflict-domain durable writer ordering (no old-base successors, no cross-owner fence replacement, memory in durable order, resolve-or-explicitly-fail, fail-closed on indeterminacy) cycle-free against the barrier; publish the shutdown stop gate immediately with in-span gate checks ahead of exclusive completion/drain.
- [ ] 2.3 Convert `BundleCatalog`, the watcher, and dispatch paths off per-request disk reads onto snapshot reads.

## 3. Pending Sweep and Dequeue Ownership

- [ ] 3.1 Implement generation-marked pending entries with O(1) stale marking plus a bounded eager sweep.
- [ ] 3.2 Implement the single sweep/dequeue ownership discipline (reject or commit, never both) with original-continuation typed refusal; fix and claim terminal rejections under the current span (or equivalent atomic transition) with delivery outside, never on the exclusive publication path.
- [ ] 3.3 Verify committed/running/terminal work is unaffected by sweep or policy reauthorization (admission-before-narrowing clauses unchanged), while valid hosting transitions still tear down old targets without replay into replacements.

## 4. Failure Status and Watch Semantics

- [ ] 4.1 Implement explicit failed/unavailable per-scope publication status that denies new dependent admissions; retain last-good for diagnostics only.
- [ ] 4.2 Keep directory/layer watches with debounce plus background content verification; remove metadata-only change detection as a correctness basis.
- [ ] 4.3 Define startup-time publication semantics for restart-only (no-watch) operation.

## 5. Reconciliation on the Snapshot

- [ ] 5.1 Make the reconciler consume the published snapshot (no mid-operation disk rereads) with revision-checked completions.
- [ ] 5.2 Implement close-admission-first ordering for changed/removed bundles with existing lifecycle teardown/rebuild.
- [ ] 5.3 Cover policy-only changes (no restart), Hold preservation, and coder-definition invalidation of dependents.
- [ ] 5.4 Implement the manual full-reconcile trigger (SIGHUP): same pipeline/barrier/sweep as a watcher publication; also the restart-only reload path. Reserve SIGUSR1/2 for future needs (log rotation, diagnostics).
- [ ] 5.5 Produce the activation-classification inventory: hot versus runtime-reconciled versus restart-only for every snapshot field (listeners, outbound managers, credential enforcement mechanics, per-bundle hosting rebuilds), with desired-versus-applied plus restart-required status; forbid stale side-effect adoption on superseded hosting/dependency revisions (fence/drain/isolate before reuse).

## 6. Consumer Cutover and Evidence

- [ ] 6.1 Land publication before consumer cutover; keep `experimental-public-send` as the enforced boundary until the contract is reviewed — and contract approval alone activates nothing (compile-time default-off, no runtime knob) pending the separate cutover decision with its own ordering/composition evidence.
- [ ] 6.2 Produce implementation evidence: before/after publication order, pending sweep vs dequeue ownership, old generation never authorizing new admission, accepted-before-publication survival, layered/dependency invalidation, failed candidates/watch recovery, stale hosting completion, identity/shutdown composition.
- [ ] 6.3 Coordinate required deltas in `bundle-lifecycle`, `delivery-quiescence`, and the `embeddable-runtime-api` cutover gate; keep `add-mcp-tools-public-api` tool contracts unchanged.
