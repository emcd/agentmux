## Why

v0.11.0 is held until real adapters land (operator decision 2026-12-12). The frozen agent-adapter wire has only ever been executed by the deterministic reference adapter — scripted turns, no agent child — so no real transport has yet proven the contract executable. The theme's decoupling test demands exactly that: a genuine ACP transport behind the frozen wire, built with zero Backend involvement.

## What Changes

- Add an `agentmux-adapter-acp` binary plus its library module implementing the ADAPTER SIDE of the frozen wire for the ACP profile, against a live ACP agent child: `adapter.submit` drives the framed `session/prompt` write with the submission-evidence trichotomy drawn from write evidence; agent permission requests raise `adapter.requestChoice` over the blocking reverse-RPC; `relay.look` answers from the replay buffer with adapter-side prime-wait; per-completed-turn persist markers (completion-driven; supervisor-store hydration is the named follow-on); neutral ready/failure lifecycle signals; the ordered ACP bootstrap (launch, generation surface first, initialize, capabilities negotiation, session select (configured id, else fresh), prompt gate) running inside the adapter.
- Decouple the ACP client from relay types: the client closes over `crate::transports::{Chooser, ...}` today, which a standalone adapter must never import. Introduce adapter-owned resolver/choice types and port the wire-facing client behavior onto them; extend the delivery-protocol boundary lint to cover the new tree.
- The re-frozen v2 hello is tag-free: it declares `latency_declarations` covering the prompt turn-signal bound, and the adapter raises choices (the capability the wire exists for). Capabilities declare only what the transport can do.
- Conformance-suite adaptation, joint with QA Partner: the harness runs the suite against the new binary (same transcript format, new ACP-profile fixtures); agent-child determinism via a scripted ACP-agent stub, settled bilaterally.
- Falsification-grade refusal proof: version-skew refusal, wrong-target terminate, busy/unknown evidence paths proven by mutants that must fail.
- Explicitly out of scope: any supervisor/hosting change (decoupling test — the frozen wire is the whole interface); retirement of the in-process transport machinery (follows integration, separate slice); non-ACP transport executables; the resume-state follow-on.

## Capabilities

### New Capabilities

- `acp-wire-adapter`: ACP-profile wire implementation — binary, handshake, submit trichotomy off a live framed write, choice reverse-RPC with dual-cancel and record-before-respond, look prime-wait, completion-driven persist markers, lifecycle and fence-hint terminalization, capability declaration.
- `acp-adapter-decoupling`: adapter-owned resolver/choice types replacing the `crate::transports` close-over, with boundary-lint enforcement of the no-back-edge rule for the new tree.

### Modified Capabilities

- None. The frozen wire contract is untouched; no `src/relay`, supervisor, hosting, CLI, MCP, or TUI changes.

## Impact

- New library module (e.g. `src/adapter_acp/`) + `agentmux-adapter-acp` bin; boundary-lint extension; conformance fixtures for the ACP profile (joint with QA).
- Reviews: Reviewer General (tier-1) per implementation rules; no tier-2 (no contract change) unless review surfaces one.
- The reference adapter stays on as a non-shipped test oracle; per-transport executables beyond ACP remain follow-on work.
