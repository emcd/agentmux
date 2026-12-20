## Context

The frozen wire (`add-agent-adapter-contract`) has one executor: the scripted reference adapter (`src/adapter/`, `agentmux-adapter` binary). The in-process ACP machinery (`src/acp/`: `client/` speaking ACP JSON-RPC to an agent child, `transport/` planning turns, `replay.rs` snapshots, `permission.rs` resolver threads, `persistent_runtime.rs` bootstrap) currently closes over relay types — `client/reader.rs` imports `crate::transports::{Chooser, ...}` — so it cannot move out-of-process as-is. The supervisor already spawns wire adapters (reference, generic profile); the v0.11.0 theme holds the release until a real ACP transport proves the wire with zero Backend involvement.

Stakeholders: ACP lane (this change), QA Partner (conformance-suite adaptation, joint slice 8), Backend (none — decoupling test; supervisor/hosting untouched), Coordinator (sequencing, merge).

## Goals / Non-Goals

Goals: a shippable `agentmux-adapter-acp` binary speaking the ACP profile of the frozen wire against a live ACP agent child; adapter-owned types replacing every relay close-over with boundary-lint enforcement; conformance green against the new binary; falsification-grade refusal proof.

Non-goals: supervisor or hosting changes of any kind; retirement of the in-process machinery (follows integration, separate slice); non-ACP transport executables; resume-state follow-on; any wire-contract revision.

## Decisions

### D1: New top-level module `src/adapter_acp/`, not under `src/adapter/`

The boundary lint forbids `src/adapter/` from importing relay, MCP, transport, acp, tmux, or pty code. The ACP adapter genuinely needs ACP-protocol client behavior (framing an agent child, parsing `session/update`, building permission handlers), which lives in `src/acp/client/` today. Housing the new adapter under `src/adapter/` would force a lint exception that defeats the rule; a sibling `src/adapter_acp/` module imports `src/adapter/` wire machinery (frame, binding, pending tables, handshake shapes) as a library consumer plus ported ACP-client behavior, and the lint covers the new tree with the same forbidden list. Alternative (port ACP client pieces into `src/adapter/` with per-file exceptions): rejected — exceptions accrete, and the reference adapter's audit ("no relay imports, period") is worth preserving verbatim.

### D7: Choice outcome reaches the live backend via engine callback (added at implementation)

The wire engine raises `requestChoice` from a backend's `SubmitTurn` and holds the submit ack until the relay answers, but the recorded outcome was engine-private — a live backend whose choice came from a parked agent permission could never answer the agent. The engine gains a default no-op `EffectBoundary::choice_resolved` callback, invoked after recording and before the submit ack completes (record-before-respond across the seam). Scripted/tmux/pty backends are unaffected. Backend submit classification waits for the turn's first signal (permission pre-empts completion, since the agent blocks its turn on the answer) bounded by the declared latency; a permission arriving after classification is dropped. Async choice registration (permission raised without holding the submit) is a named follow-on. Late behavior as implemented: permissions are keyed to the waiting turn; a second permission in one turn is answered Cancelled at once (busy_already_pending diagnostic); a permission arriving with no turn waiting, or losing the race to completion, is answered Cancelled with a diagnostic and never adopted by a later submit; agent disconnect settles the wait immediately via the watcher-published closed outcome (write evidence retained, no persist marker).

### D8: Hydration deferred; configured-id resume only (added at implementation)

The engine's hello snapshot is empty for live backends and persist blobs are engine-formed turn markers, so supervisor-store hydration cannot reach backend construction (which precedes the wire handshake). v1 resumes via the configured session id (`--agent-session-id` → session/load) or starts fresh; store hydration is the recorded resume-state follow-on. Per-turn persist markers flow through the engine unchanged.

### D2: Adapter-owned resolver types; relay `Chooser` stays in-process

`src/acp/client/reader.rs` resolves agent permission requests through the relay-provided `Chooser` (a blocking `Arc<dyn Fn>`). The wire replacement is the `adapter.requestChoice` originated call with a locally-parked resolver: same short-lived-thread shape as `src/acp/permission.rs`, but the outcome feeds the wire reply's `outcome` object instead of a `ChoiceMade` return. New adapter-owned types (`PendingResolution`, resolver handle) mirror the `ChoiceMade` taxonomy field-for-field (Chosen/Cancelled + the five reason codes incl. `busy_already_pending`) without importing it — taxonomy equivalence is asserted by a mapping test, not by shared types. The in-process `Chooser` path is untouched and retires with the in-process machinery later.

### D3: Reuse `src/adapter/` as a library, fork nothing

Framing, binding validation, pending-call tables, handshake negotiation math, prime-wait sweeping, and terminalization discipline already exist, reviewed, and mutation-tested in `src/adapter/`. The ACP adapter reuses them by composition (its run loop owns an `Adapter`-shaped core or its extracted pieces) and adds only the live-child behaviors: ACP bootstrap order, real framed writes with write-evidence capture, replay-buffer snapshots, per-turn persist markers. What cannot be reused without dragging relay types comes over as a port with the import direction reversed (adapter-owned). No forked copies of `src/adapter/` files: divergence between two framers would be a conformance hazard.

### D4: Re-frozen v2 handshake — no profile tag (amended at implementation)

The re-frozen v2 wire retired the adapter profile tag: the hello carries no `adapter_profile` (a tag-carrying hello refuses typed), and kinds are one closed per-entry vocabulary {text, user, agent, cognition, invocation, update} for every sender. This binary declares `latency_declarations` {default: 120000} — the prompt bound covering the turn-signal wait below — and emits only the kinds it genuinely holds (user/agent/cognition/invocation/update from the replay buffer). Choice correlation is generic on binding+correlation_id: the agent's native permission id never appears on the wire; the backend maps it locally.

### D5: Agent-child launch mirrors the reference `--executable` pattern

`agentmux-adapter-acp --target <session> --agent-command <template> --agent-cwd <path> [--agent-session-id <id>] [--agent-env K=V]... [--executable <path>] [--latency ...] [--max-frame-bytes ...]` (Backend's dispatcher already maps exactly these caller args; `--target/--executable` are supervisor-prepended). The generation fencing surface is published before the first ACP request (initialize is the step most likely to never return). Permanent vs retryable bootstrap failures map to the frozen taxonomy (`validation_missing_acp_capability`, `runtime_acp_spawn_permanent`, `runtime_acp_initialize_failed`, ...), reported with frozen taxonomy codes on stderr at startup refusal (pre-bind typed carriage to the supervisor is the named Backend follow-on; see D8/O1).

### D6: QA ruling — scripted ACP-agent stub (recorded 2026-12-12)

QA Partner rules the stub satisfies receipts discipline on four conditions, all accepted: (a) stub lives in the conformance tree (QA lane holds the files, bilateral review on changes), deterministic — scripted chunks/permissions/completions, no wall-time dependence in wire-decision paths; (b) agent-boundary only — every adapter-side path stays real (genuine requestChoice frames, real snapshots over stub chunks, real acks over stub completions), masking no adapter obligation; (c) every stub script cites requirement + capability with narrow Limit wording, same fixture discipline as reference scripts; (d) real-agent path runs as non-gating smoke outside the gate with a documented scope limit. Test-hook consequence: the adapter accepts a stub agent command via the same `--executable`-style flag (D5), so stub and real children are indistinguishable to the adapter. Harness becomes a binary × transcript matrix (CARGO_BIN_EXE per binary, transcript format unchanged); QA owns the parameterization and lands it compatibly ahead of the adapter.

## Risks / Trade-offs

- [Risk] Live-child timing flakiness in the gate → Mitigation: gate runs stub only (D6); real-agent smoke is non-gating with a scope limit.
- [Risk] Port drift between `src/acp` client behavior and the adapter-owned port → Mitigation: port is mechanical and minimal; behavioral deltas (resolver return → wire reply) are the only intended changes, each covered by a conformance case plus a mutant.
- [Risk] Supervisor spawn plumbing for ACP → Resolved by Backend's dispatcher (provisional mapping landed ahead of this binary); acceptance runs through the harness supervisor double and the registration chain alike.
- [Risk] Single-flight + prime-wait + choice multiplexing deadlocks under a live child → Mitigation: the reference adapter's lane-priority + sweep discipline is reused verbatim (D3); fence-preempts-choice/look scenarios are conformance cases, not just unit tests.

## Migration Plan

None required: purely additive (new module, new bin, new fixtures, lint extension). No existing binary, behavior, or wire changes. Rollback is branch deletion. In-process retirement is a later slice with its own plan.

## Open Questions

- O1 (resolved): Backend's dispatcher landed the provisional ACP mapping (`transports/supervisor_config.rs`) against exactly the argv contract above; no supervisor change was needed from this lane. The profile-plumbing concern dissolved with the v2 tag retirement.
- O2 (QA joint): exact stub script schema (chunks/permissions/completions vocabulary) — settled in slice 8 against the adapter's test hooks.
