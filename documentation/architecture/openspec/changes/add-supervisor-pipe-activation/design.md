# Design: supervisor-pipe activation (single payload owner)

## Context

Landed already (activation prerequisites, all on master):

- Fence hardening (`7f7126e7`): may-daemonize fences never certify
  Positive; sweep is cleanup evidence; downgrade is FailedStop +
  unswept record + restart recovery.
- Re-frozen wire v2 (`661a2a5e`): no `adapter_profile` tag, one closed
  look-kind vocabulary with `entry_meta`, generic choice correlation,
  ACP lifecycle adapter-internal. Live `agentmux-adapter-pty` /
  `agentmux-adapter-tmux` binaries merged and matrix-registered.
- Profiles/registry + dispatcher: preflight launch records;
  `build_supervisor_config` composes live builders and sets
  `payload_sweep_required=true` itself for pty/tmux.
- Staged host: `SupervisedHost` + launch/retire/admit exist but are
  `#[cfg(test)]`-only after Tier-1 executed the shadow-spawn shape
  (host launched beside the in-process driver). The worker builds
  in-process transports for every target today.

Missing: any traffic over the supervisor pipe. `BoundAdapter`
exposes lifecycle/fence/ping plus crate-internal frame read/write;
there is no pending-response routing, no submit/look operation, and
no inbound `requestChoice`/`persistState` dispatch on the relay
side. This change builds exactly that and flips generation build
to the exclusive supervised branch.

## Goals / Non-Goals

Goals: (1) supervised targets send/look/choose/persist through
their adapter instance over the pipe; (2) exactly one payload
owner per target, structurally (exclusive match arm, not a runtime
guard); (3) frozen submit-acks trichotomy and bounded-trigger
`SubmissionUnknown` honored supervisor-side; (4) host error paths
corrected where activation makes them production-reachable;
(5) adapter-less targets byte-identical.

Non-goals: building the ACP adapter binary (lane-owned; the seam
serves it when it lands); restart cleanup of prior-lifetime
orphaned adapters; new wire negotiation; changing fence semantics;
changing the in-process transports.

## Decisions

**A1 — Traffic core inside BoundAdapter, split locks, routed
responses.** `AdapterInner`'s single mutex (custody + stdin +
reader) cannot serve concurrent submit (executor thread), look
(look-request thread), and choice replies (dispatch threads).
Split: custody/reader state stays in the inner mutex; the stdin
writer moves behind its own mutex. A shared pending map
(wire id → result frame, condvar) routes responses: whichever op
is reading the pipe next deposits non-matching responses for
their owners. Inbound `requestChoice`/`persistState` requests are
dispatched off the read path (choice → dedicated thread running
the relay `Chooser`; persist → store callback, reply after
commit-or-refusal). Lifecycle events latch into existing
lifecycle state. Ops carry deadlines from the negotiated ack
deadlines; observed disconnect/fence resolves pending submits
`SubmissionUnknown` and pending looks as typed stale failures —
bounded triggers only, never absence-of-ack alone (frozen
submit-acks contract).

Rejected: one dedicated reader thread per bound generation with
channel queues. It is the eventual shape if synchronous op loops
chafe, but op-driven routing reuses the existing bounded pipe
reader discipline (frame budgets, bootstrap bounds) without a
new thread lifecycle to fence. The pending-map seam keeps that
refactor local later.

**A2 — Seam trait in transports; relay implements it.** New
`AdapterChannel` trait in `transports::contract`:
submit/look operations, fence delegation
(`fence_generation`/`terminate_generation`/`generation_ceased`
over the bound handle), health observation, and choice-handler
registration. The relay-side implementation wraps `BoundAdapter`
(+ supervisor store callback for persist). This preserves the
no-back-edge rule (`src/transports` never imports `crate::relay`)
using the same injected-opaque-handle pattern as
`MailboxConsumer` and `Chooser`.

**A3 — Wire transport on the shared executor loop.** New
transport in `transports/` implementing `Transport` +
`DeliveryWriter` + `OutputView` over `Arc<dyn AdapterChannel>`:
`plan` renders each peeked entry as one submit member (content
type from the negotiated declarations — terminal kinds use the
adapter-declared `default` type; absent declaration refuses the
plan typed, never guesses), payload = the entry's rendered
canonical bytes (terminal rendering, terminators, prompt gates,
and ACP prompt construction are adapter-internal per the
re-freeze); `write` maps the adapter outcome to per-member
evidence (`Submitted` → transport_ack-family evidence,
`RefusedBusy` → no-effect single-flight evidence,
`TransportUnavailable` → provable non-submission only,
`SubmissionUnknown` → unknown). Readiness = channel bound and
not fenced; health folds channel reachability through the
shared `UnreachableSince` latch. Look maps wire entries to
`LookSnapshotPayload`: `text` → `Lines`, structured kinds →
`StructuredEntries` with `entry_meta` carried into entry
metadata, freshness/source mapped without inventing freshness
(synthetic stays stale).

**A4 — Choice correlation is relay-local.** Inbound
`requestChoice` carries binding + `correlation_id` only (frozen
re-freeze). The wire transport mints a local u64 request id per
pending choice for `ChoiceToMake::request_id`, calls the startup
`Chooser` on the dispatch thread, and writes the outcome back
under the same correlation. Pre-handler arrivals (choice before
transport startup registers the handler) queue bounded by the
negotiated `max_choices_in_flight`; overflow refuses typed at
the adapter boundary (never unbounded buffering). Fence/shutdown
cancels pending dispatch threads through the existing Chooser
invalidation contract (Cancelled, never a hang).

**A5 — Exclusive activation branch in build_generation.**
A member with a launch record builds: host launch/bind (existing
staged code, `#[cfg(test)]` removed) → wire transport over the
channel → `TransportImpl::Wire`. No in-process transport is
built for that target in that arm (structural single owner; the
pre-activation pin test inverts into an activation pin:
exactly one execution, parented by the adapter, in-process
builder absent). Adapter-less members take the existing arms
untouched. Replacement rides the staged retire/admit flow;
negative verdicts fail-stop with the unswept set inscribed
(held-stack logic, production at last).

**A6 — Host error paths fixed where activation wires them.**
(a) Uncertain-cleanup bind refusals retain the supervisor and
handle in host state for a later recovery retire, instead of
dropping the handle (and its supervisor) inside the refusal
mapping. (b) Transport-build failure after a successful bind
retires the generation under fence proof before the error
returns (never abandon a bound generation). (c) Worker shutdown
honors a negative supervised retirement: fail-stop inscription
with unswept payloads instead of ignoring the verdict. These
are the three source findings Tier-1 recorded against the
staged host; fixing them in the staged code alone would have
been unverifiable dead-code repair.

**A7 — Persist rides the store callback, commit-before-reply.**
Inbound `persistState` is handled by the supervisor-side persist
callback into the existing resume store (bounded write-id
retention, superseded-generation refusal) exactly as the frozen
wire specifies; the reply is written only after commit or
refusal. No new persistence semantics.

## Risks / Trade-offs

- [Risk] Pipemobility: submit/look/choice concurrency bugs
  (response misrouting, writer contention) corrupt delivery.
  → Mitigation: pending map keyed by (binding, wire id) per the
  frozen admission rules; every op bounded by negotiated
  deadlines; round-trip tests drive the real reference adapter
  through concurrent submit+look+choice before the worker flip.
- [Risk] Content-type guesswork for wire members. → Mitigation:
  negotiated declarations only; terminal `default` rule stated
  in A3; refusal (not fallback) when undeclared.
- [Risk] Flip regresses delivery for supervised targets
  (adapter bugs become relay outages). → Mitigation: staged
  rollout is per-profile opt-in (operator names the
  registration); adapter-less behavior byte-identical; e2e pins
  for tmux+pty before merge; ACP activation rides its lane
  binary.
- [Risk] Reader-op routing starves under load (whole-pipe reads
  serialized through whichever op holds the reader). →
  Mitigation: frame-budgeted reads already bound each pass;
  pending-map deposits make every pass useful to all waiters;
  deadlines surface stalls as typed failures, and the A1
  dedicated-reader refactor remains available behind the same
  pending-map seam.

## Migration Plan

No config migration: profiles naming registrations already
resolve launch records; activation changes only what generation
build does with them. Rollback is reverting the flip commit
(targets fall back to staged in-process serving; host returns
to test-only). No persisted-state migration (resume namespaces
already exist per generation in the supervisor store).

## Open Questions

- Q1 (design choice, settled in A1): op-driven routing vs
  dedicated reader thread — op-driven now, seam preserved.
- Q2 (ACP lane): ACP wire-transport content-type declaration
  and envelope rendering details land with the ACP adapter
  slice; the seam and terminal kinds do not depend on them.
- Q3 (carried): registration argument-key typing/defaults —
  lane-owned, post-release acceptable; argument rendering in
  the dispatcher (appended `--key value`) is unchanged here.
