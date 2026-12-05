# Design: managed configuration publication

## Context

Today every configuration consumer reads on its own schedule: file writes,
watcher events, and per-request rereads each act as authority, so routing,
membership, policy, and reconciliation can disagree about which configuration
governs. The operative public-send cutover is held behind this contract
(`embeddable-runtime-api` cutover gate, option (a) of record). The frozen
admission clauses (`relay-routing-layer` narrowing-wins-before-admission,
`relay-identity` admission-wins-a-race-with-scope-update,
`transport-contracts` terminalization bounds) constrain the design: they
stand and are preserved, not amended. Architecture determination:
`agentmux:todos/backend/13`.

## Goals / Non-Goals

Goals: a single effective-at-publication moment; one authority with immutable
snapshots and generation ordering; uniform Pending → Committed → Running →
Terminal admission for all relay-backed operations; pending-only sweep at
publication; explicit failure status for malformed/unreadable authority
configuration with a visible feedback channel; reconciler consumes the
snapshot, never fresh disk bytes; a manual full-reconcile trigger that
also serves restart-only operation.

Non-Goals: retroactive cancellation of committed work (separate D1 decision
with its own wire-contract check); new wire operations or notification
semantics beyond the typed refusals and inscription events already specified;
a second authorization engine in tool operations; ambient credential domains
(credential stores stay a separate mutation domain); frontend UI/MCP
association configuration (consumer's concern); grouped multi-file apply
with capture windows or batching (rejected per operator direction: serialize
one publication per watcher notification, tolerate transient inter-file
inconsistency); watch groups with per-group auto-versus-manual reload
policy (deferred follow-up — per-scope failure status already gives the
granularity v1 needs).

## Decisions

1. **One `ConfigAuthority` per runtime, immutable snapshots, monotonic
   generation.** A candidate is captured (source bytes), validated, and
   compiled off the admission path, then published under one short exclusive
   commit that swaps the snapshot/generation, invalidates affected
   configuration-bound registrations, and records non-admitting transitions.
   The epoch is instance-bound monotonic, not a content hash — restoring old
   bytes must not resurrect an old authority generation.
   Alternative (content-hash epoch): rejected — identical bytes at different
   times are different authorities.

2. **Effective-at-publication (option (a)).** Edits take effect at successful
   serialized publication, not at file write/rename and not at the last
   reread observed. Managed administrative writes must not report
   apply-success until publication commits. Alternative (b)
   weakened-semantics path stays the operator's explicit alternative with
   its own amendment and review; passive watches cannot supply
   instantaneous effectiveness.

3. **Shared admission span, exclusive publication side, no IO under guard;
   the visible insertion under the span is the linearization point.**
   Final admission holds the shared/read span continuously from reading
   the current snapshot through the visible committed insertion
   (mailbox enqueue; the authoritative state record for non-mailbox
   outcomes such as registration/session records; the fixed filtered
   result for read-only discovery, which needs no persistent record);
   that insertion completing under the span is the
   linearization point. Under the span admission revalidates the
   principal's live credential/registration binding and current
   kind-specific authority and resolves and rechecks the entire route.
   There is no directed pause: no reservation
   exists outside the span, nothing becomes Committed before visibility,
   and queued success is emitted only after insertion completes. A pause
   while holding the shared side blocks the exclusive writer until
   release, then the holder inserts or rolls back. Already-inserted
   entries under later shutdown are subject to existing drain and
   terminalization, not guaranteed to execute.
   Capacity is checked and consumed atomically under the span.
   Preparation may use older snapshots for work avoidance, never as a
   grant. No file IO, process teardown/spawn, network calls, or queue
   scanning under the guard (bounded enqueue/registration insertion is
   the commit itself, not scanning); inner store/registry locks are
   never held while waiting on the barrier. Every authority-changing
   write — scope updates, credential mint/rotate/revoke, registration
   changes, configuration publications —
   commits through the exclusive side of the same barrier or an
   equivalent guarded generation-checked commit (check and commit one
   atomic step, no validate-then-unlock gap), so admission and
   authority writes are mutually ordered. Shutdown initiation is
   gate-first and never waits for the exclusive side: the stop gate
   publishes immediately; final admission checks it under the span
   (pre-span fast refusal permitted, in-span check mandatory), so
   entries arriving after the gate cannot win admission. The in-span
   gate observation orders a holder's admission against the stop,
   while visible insertion still orders against snapshot and scope
   publication. Exclusive barrier release and ordinary drain and
   teardown outside the barrier follow; a paused holder that won the
   gate is not cancelled, and completion is not drain. Durable writers hold one owner per conflict domain
   from authoritative read through durable resolution and matching
   memory publication — no old-base successors, no fence replacement
   or clearing by another owner, no out-of-order memory publication;
   the whole-store baseline makes disjoint principals conflicting
   writers absent a proven merge/ordering, the store-domain writer
   serialization (or equivalent across socket/runtime/store writers
   with compensation) stands with a cycle-free barrier ordering, the
   lease is distinct from the guard (only the guard is I/O-forbidden,
   unrelated admissions do not wait), resolution reads the actual
   effective record (fail closed if undeterminable), and every fence
   resolves or explicitly fails. The admin request's own admission
   authorizes the act with no I/O under the barrier; its durable
   effect lands at its publication commit. Live bindings carry their
   last-committed generation and admission detects supersession under
   the span. Commits
   whose durability spans a deferred memory publication — notably scope
   replacement effective on durable rename even when directory sync
   fails — use a separate mutation-in-progress fence (the barrier admits
   no file I/O): install at a short exclusive commit, release, do the
   durable I/O outside, then resolve and clear under short
   serialization, never holding a guard across disk I/O; admissions
   touching fenced authority drop guards before waiting or retrying and
   recheck after resolution. The concrete primitive stays a design
   choice. A
   pre-span disk read (including the existing disk-loading identity
   check) alone never suffices as the admission grant, and nothing about
   this contract moves file IO under the barrier. The frozen clauses
   stand unchanged: `relay-identity` scope-update ordering
   (update-wins-before-admission, admission-wins-a-race) and the
   transport terminalization bounds are preserved, not amended;
   publication sweep effects are distinct from ordinary
   teardown/terminalization (Decision 4).

4. **Pending-only sweep with dequeue ownership; lifecycle states are
   normative.** Pending means prepared but not finally admitted (sweepable);
   Committed means the visible insertion completed under the span at a
   generation (survives later publications); Running means execution
   started;
   Terminal means finished through write-once terminalization. Sweep and
   dequeue share one ownership/CAS discipline: a still-valid pending
   entry commits exactly once at final admission; a lapsed pending entry
   is rejected exactly once through its original typed continuation;
   committed, running, and terminal work is never revoked, purged, or
   re-authorized by a sweep. Nothing is Committed before its visible
   insertion completes under the span. A terminal rejection is fixed
   and its sole ownership claimed under the current span or an
   equivalent atomic generation/live-binding-checked transition, with
   the continuation delivered outside; the sweep does no work on the
   exclusive publication path. Revalidation may repeat; rejection may
   not: repair-before-claim wins, denial-current-at-claim stands
   terminal. Publication marks pending preparations stale by
   generation in O(1) plus a bounded eager sweep; dequeue/final admission
   always revalidates, so safety never depends on finishing the sweep
   first. Generation mismatch alone is not a rejection reason; rerun the
   current validator and reject once through the original typed
   continuation only when validity actually lapsed.

5. **No request-time file IO; watches are hints; one pipeline for every trigger.** All relay operation
   handlers consume compiled snapshots. Change detection keeps directory and
   layer watches (creation/removal, re-arming, debounce) plus background
   content verification; inode/block/metadata-only detection is rejected as
   a correctness foundation (in-place writes, renames, shadow overrides,
   lost events). Debounce coalesces raw filesystem events into one delivered
   notification; it does not batch delivered notifications and does not make
   multi-file edits atomic. Every trigger — watcher notification, periodic
   verification pass, manual SIGHUP — enqueues the same single-flight
   capture→validate→compile→publish pipeline, one run per delivered
   notification, with the same barrier and the same sweep semantics.
   Capture-to-commit is ordered: at most one candidate builds at a time and
   the commit is checked against the base generation, so a slow older build
   is discarded and recaptured rather than committed over a newer
   publication. Duplicate suppression applies only to automatic runs whose
   (content digest + source provenance + failure status) is identical to a
   healthy published candidate: no new generation, and the no-change
   acknowledgement names the existing generation under the same
   serialization; the no-change binds to the intended write's own
   bytes, provenance, and scope, never to a later queued capture
   reflecting another write, whose outcome is superseded-before-capture
   only when the intended input never became a built candidate. A managed replay or forced run identical to a
   published failed scope republishes the failure anew and never
   reports apply-success; an automatic verification pass identical to
   a published failed scope reports the existing failed generation
   with no new publication. Healthy and failed are per-scope, so an
   unrelated failed scope never poisons a healthy no-op. A forced run always commits, even
   over identical bytes, as health attestation and repair proof. A provenance
   change over identical bytes (earlier layer shadowing with the same
   content) is a different candidate and always commits. An inconsistent
   candidate never publishes as valid: the affected scope publishes failed
   status instead (Decision 6), advancing the generation with the failure
   marked — never a silent drop and never an invented atomicity.

6. **Explicit failure status per authority scope, with a visible feedback
   channel.** Malformed/unreadable authority configuration publishes
   failed/unavailable status for the affected scope, denying new dependent
   admissions until repaired — it does not tear down already-admitted
   sessions (their authorization ordering stands) and it does not silently
   hold the relay on stale policy. Normative scope classes: (a) per-bundle
   or provenance faults (one bundle's file malformed → that bundle's new
   admissions denied; other bundles progress; running sessions everywhere
   are preserved); (b) shared coder/policy dependencies (an invalid coder
   or policy source denies new admissions of its dependent bundles only);
   (c) users/operator authority (users source unreadable → new
   session/user admissions denied; admitted sessions stand); (d)
   foundational relay settings (unreadable relay settings deny new
   admissions that depend on them under a conservative enclosing scope —
   never a grant from last-good); (e) presentation-only faults, which
   never enter the authorization path and never become relay-wide
   outages. When a broken source prevents enumeration of its own
   dependents, the publisher fails the smallest enclosing scope whose
   dependency closure provably covers the affected set; when the source
   is foundational or the set is unresolvable, the outcome is explicit
   fail-closed denial, and admissions whose closure provably excludes
   the failed scope still progress. The failed status
   and its denials install atomically at the publication commit. An
   invalid replacement preserves running sessions and is never treated
   as a remove/reload teardown: valid removal follows existing lifecycle
   teardown, valid repair clears the status on the next publication, and
   failure status alone evicts nothing. Last-good data is retained for
   diagnostics/cleanup, never as an invisible fallback grant and never
   consulted for grants: failure status takes precedence. The failure
   is surfaced as a machine-readable inscription event naming the scope,
   cause, and failed generation; the configuration check command reports
   published failure status (runtime truth) the same way `check` reports
   validation errors today, and reports currently-invalid disk bytes that
   differ from the published snapshot as unpublished-invalid, distinct
   from published-failed — so a repaired-but-unpublished disk and a
   failed runtime are distinguishable. When the relay or its published
   status is unreachable the check reports status-unavailable and never
   claims runtime health from disk; a repaired disk under a still-failed
   runtime is reported as published-failed with the disk noted as
   unpublished. `--no-watch`/restart-only mode
   gets explicit publication semantics (startup-time publication plus the
   manual trigger below), not quiet per-request disk reads.

7. **Hosting is an applied view, revised per affected definition and
   dependency.** `BundleCatalog` refers to snapshot revisions and hosting
   eligibility; the reconciler consumes the same published snapshot and
   never rereads newer disk bytes mid-startup. Publishing a changed or
   removed bundle closes admission to the old hosting generation and
   invalidates affected registration bindings atomically at the commit;
   async reconciliation then stops/rebuilds under existing lifecycle
   rules. Reconciliation completions are checked against the revision of
   the affected hosting definition and dependency transition — not the
   bare global generation — so a policy-only or otherwise unrelated
   publication neither strands an in-flight startup nor forces a restart:
   a startup overtaken only by an unrelated publication still completes
   under its own definition revision, while a startup overtaken by a
   newer valid definition for the same bundle does not mark the older
   definition ready. An overtaken startup's side effects are never
   adopted when a newer hosting or dependency revision for the same
   definition supersedes it: stale processes, registrations, or
   handles are fenced, drained, or isolated before any reuse, and only
   the newer definition's own completion marks readiness; a startup
   overtaken only by a policy-only or unrelated publication still
   completes normally. Each snapshot
   field carries an activation classification with three classes: hot
   authority is effective at publication; runtime-reconciled hosting
   (per-bundle builds, target restarts and rebuilds) applies online
   from the published snapshot; restart-only fields (listeners,
   outbound managers, credential enforcement mechanics) are desired at
   publication and applied at restart, with desired-versus-applied
   plus restart-required shown in status. No publication attests
   restart-only effects, starts an alternate authority path, or admits
   against a new desired definition using an old runtime: admission
   reads restart-only fields from the applied values and validates
   cross-references with failure precedence against the
   applied-plus-hot view, never assuming unapplied prerequisites. Policy-only changes need no target restart. Hold
   never becomes Run because a file changed. A newer coder definition
   invalidates dependent bundles even when their own fingerprint is
   unchanged. Failure status alone evicts nothing — distinct from a
   valid hosting transition's ordinary terminalization: running targets
   stand under published failure, while a valid removal or replacement
   still tears down old targets under existing lifecycle rules, with
   no sweep re-authorization, no committed-entry cancellation, and no
   replay into replacements.

8. **Manual full-reconcile trigger (SIGHUP).** A relay-operator SIGHUP
   forces a complete re-reconciliation from current disk bytes: re-capture, re-validate, and republish as one ordinary
   publication (or publish the failure status if the bytes are still bad).
   The trigger joins the ordinary pipeline queue — same capture, same
   ordered commit, same barrier, same sweep — never a side channel, and it
   is honored in no-watch mode where automatic watcher events are
   otherwise ignored (this reconciles with `watch-bundles = false`
   ignoring automatic bundle events until restart: automatic triggers are
   ignored, the manual trigger still runs). This covers the
   repealed-bad-change hole — an invalidated configuration later reverted
   without touching the invalidated sources has no watcher event to key
   off, and content matching alone cannot prove the runtime state is
   healthy — and it is the reload path for `--no-watch` operation short
   of restart. A forced run always commits, even over identical bytes.
   Managed-write acknowledgement reports the write's own publication
   outcome (a generation where its hot bytes, provenance, and scope
   are effective, restart-only fields desired-until-restart,
   runtime-reconciled hosting accepted pending online application),
   distinct from completion (observed applied), not that no later publication has since superseded it; an
   unchanged desired-but-not-applied replay is restated as
   desired-until-restart, never as healthy. Watch groups (`bundles`,
   `policies`, `harnesses`, `relay`, `ui`) with per-group
   auto-versus-explicit policy stay a follow-up: per-scope failure status
   already scopes blast radius for v1, and groups multiply the
   auto/manual matrix without a demonstrated need.

## Risks / Trade-offs

- [Risk] Sweep/dequeue race admits and rejects the same entry → Mitigation:
  single ownership/CAS discipline; dequeue revalidates under the span;
  a still-valid pending entry commits exactly once, a lapsed one is
  rejected exactly once through its original continuation.
- [Risk] Multi-file edit observed mid-save publishes a half-intended
  candidate → Mitigation: one pipeline run per delivered notification;
  debounce coalesces raw events only; each candidate is validated whole
  and an inconsistent combination publishes failed status for the
  affected scope (never a valid publication, never a silent drop);
  transient inter-file inconsistency is tolerable per operator
  direction, and no capture windows or batching are assumed.
- [Risk] Failed scope status over-denies (outage by policy) → Mitigation:
  fail the narrowest enclosing scope (bundle/provenance, shared
  dependency, users authority, relay settings, never presentation
  faults); conservative enclosing scope only when dependents cannot be
  enumerated; independent scopes progress; invalid replacement never
  tears down running sessions.
- [Risk] Stale hosting completion marks a newer definition ready →
  Mitigation: completions checked against the affected definition and
  dependency revision, not the bare global generation.
- [Trade-off] Background verification costs steady-state work; accepted —
  correctness cannot rest on metadata hints.

## Migration Plan

Land the contract and the authority behind the existing paths first
(publication before consumer cutover), then migrate consumers one surface
at a time; socket dispatch keeps working throughout (parity suites in both
build configurations). Rollback is removal of the change: no wire format
changes, so old behavior is restored by not publishing. The
`experimental-public-send` compile gate stays the enforced cutover
boundary until this contract lands reviewed — and contract approval is
not activation: this draft approves the publication contract only. It
establishes no implementation evidence, opens no operative path, keeps
compile-time default-off with no runtime knob, and requires the
separate cutover decision with its own independent ordering/composition
evidence before any public-send activation.

## Open Questions

1. Grouped multi-file apply / immutable manifest generation: RESOLVED per
   operator direction (2026-12-05) — one pipeline run per delivered
   watcher notification, no capture windows or batching; debounce
   coalesces raw events into one notification only; transient
   inter-file inconsistency is tolerable. (Yes — your reading is right:
   agents do batch edits via scripts, and the relay simply publishes each
   arrival in turn.)
2. Exact scoping of failed/unavailable status per authority kind:
   SETTLED per operator confirmation (2026-12-05) and specified in
   Decision 6: fail the narrowest enclosing scope (bundle/provenance,
   shared coder/policy dependency, users authority, relay settings;
   presentation faults never enter the authorization path); deny new
   dependent admissions; keep admitted sessions; install status and
   denials atomically; inscriptions + `check` (published-failed vs
   unpublished-invalid) as the feedback channels. Invalid replacement
   preserves running sessions and is distinct from valid removal and
   valid repair.
3. `--no-watch` startup-time publication mechanics: DISSOLVED — yes, an
   initial full load always happens at startup (that is the startup-time
   publication, and nothing about it changes). The real gap was *later*
   changes with no watcher running, and the manual trigger (Decision 8)
   is that reload path short of restart; automatic triggers are ignored
   in no-watch mode while the manual trigger is honored.
