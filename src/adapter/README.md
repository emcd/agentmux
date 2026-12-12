# src/adapter/

Deterministic reference adapter for the frozen agent-adapter wire
(contract: `openspec/changes/add-agent-adapter-contract/`). It implements
the ADAPTER SIDE of the contract only: newline-delimited JSON-RPC 2.0 over
stdio, with handshake, submit, choice, look, persist, and lifecycle
traffic.

Two things in one crate:

- **A deterministic wire implementation** (`run_stdio` in `mod.rs`): the
  contract's observable behavior, driven by an injected clock
  (`lifecycle::Clock`, with a manual test clock) and never by wall time
  or randomness in wire-decision paths. `run_replay_stdio` is the
  lockstep entry point: every admitted enqueue completes before the next
  begins, so a replayed trace is a pure function of its explicit input
  and replays byte-identically (the determinism gate, task 3.3).
- **A fixture-script interpreter** (`script.rs`): TOML scripts under
  `tests/fixtures/adapter/` drive scripted turns (submit acks, choice
  resolutions, look snapshots with availability latches, lifecycle
  events, persist markers). Every fixture cites its contract requirement
  by name.

## Module layout

Per-method modules own their wire behavior; shared machinery owns the
pipe:

- `frame` — NDJSON framing, the inbound accumulated-frame-bytes bound,
  negotiated `max_frame_bytes` enforcement, `-32000` error construction
  with correlation echo.
- `binding` — connection binding triple, originated-call pending table.
- `handshake` — major-equality plus minor-window version negotiation,
  matched-pairs limit resolution, mandatory `latency_declarations`.
- `submit` — single-flight gate, scripted turn execution, the outcome
  literals `Submitted` / `RefusedBusy` / `TransportUnavailable` /
  `SubmissionUnknown` with `evidence_basis` (the submission-evidence
  trichotomy: submission / provable non-submission / unknown).
- `choice` — originated-call in-flight caps, pending-call table,
  resolver blocking limited to its own turn, disconnect dual-cancel,
  record-before-respond.
- `look` — freshness metadata, adapter-side prime-wait from the
  relay-supplied timeout with stale-tagged priming, superseded-generation
  handling.
- `persist` — tagged writes (no currency checks), completion markers.
- `lifecycle` — ping/pong liveness, event coalescing classes with
  last-authoritative retention, the local diagnostic/inscription sink,
  the injected clock.
- `outbound` — lane-checked enqueue with the drain-wait bound.
- `writer` — threaded transport sink with cross-lane priority
  scheduling.
- `teardown` — drain watchdog, bounded shutdown drain, local
  terminalization; per-type cancel/cleanup terminalization.
- `reply` — originated-reply shape validation and admission.

No-back-edge: only std plus serde/serde_json cross into this tree
(fixture parsing may use `toml`); relay, MCP, transport, acp, tmux, and
pty imports never do. `scripts/lint-delivery-protocol-boundary.py` covers
`src/adapter/` and fails the gate on a crossing.

## How to run it

The `agentmux-adapter` binary (`src/bin/agentmux_adapter.rs`) is thin:
argv parsing, the stdio loop, and exit codes. All logic lives in the
library.

```bash
cargo run --bin agentmux-adapter -- --target <session> --script <path> \
  [--profile generic|acp] [--executable <path>] \
  [--latency <type>=<ms>]... [--max-frame-bytes <n>] \
  [--handshake-timeout-ms <n>] [--liveness-timeout-ms <n>]
```

Frames go on stdout, diagnostics on stderr; stdout carries frames only.
Exit `0` is clean shutdown (EOF, processed terminate, handled liveness
loss); exit `2` is binding, framing, or protocol refusal — never a
supervision decision, which terminalizes locally instead.

Example scripts live in `tests/fixtures/adapter/` (`example.toml` is
annotated; `no-op.toml` and `quick-ack.toml` are minimal starts).
Conformance replays supervisor-side transcripts from
`tests/fixtures/adapter/transcripts/` through the harness double in
`tests/integration/adapter_conformance/` and asserts the adapter's
frames.

## Executable boundary (read before adding a binary)

The reference `agentmux-adapter` is the ONLY wire-adapter binary that
ships. The other two binaries are not wire adapters:

- `agentmux-poc-acp` is a standalone ACP TUI driver: it spawns an ACP agent
  subprocess for interactive use. It speaks the ACP protocol to an
  agent, not the agent-adapter wire to a supervisor.
- `agentmux-poc-pty` is a libghostty-vt smoke POC behind the default-off
  `pty` Cargo feature. The relay never uses it; it constructs its own
  `PtyTransport` per target.

There is no tmux adapter binary: tmux is hosting, served in-process by
the tmux transport. Per-transport adapter executables (an ACP-profile
adapter binary, a tmux-profile one, and beyond) are follow-on work, not
v0.11.0 — this reference adapter is the conformance counterpart and the
release rail's real-adapter substitution until they land.
