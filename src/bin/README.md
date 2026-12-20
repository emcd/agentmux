# Binary Entrypoints

This directory contains executable entrypoints.

## Files

- `agentmux.rs`
  - unified CLI executable for relay host, MCP host, lifecycle commands,
    operator commands, and TUI launch.
  - delegates argument handling to `agentmux::commands::run_agentmux`.
  - `agentmux` is the canonical executable for host and operator
    workflows.
- `agentmux_adapter.rs` (`agentmux-adapter`)
  - deterministic reference oracle for the frozen agent-adapter wire:
    fixture scripts drive byte-identical conformance replays.
  - reads newline-delimited JSON-RPC 2.0 frames on stdin, executes
    scripted turns from a TOML fixture, writes response frames on
    stdout; diagnostics go to stderr, stdout carries frames only.
  - the contract counterpart, not a deployment target; the live
    transport adapters below are the shipping surface.
- `agentmux_adapter_tmux.rs` (`agentmux-adapter-tmux`)
  - live tmux wire adapter: one privately-owned tmux server hosting
    the bound target's session; paste submit, capture-pane look, no
    choice raising (generic profile only).
  - `--initial-command` seeds the pane; `--script` is intentionally
    absent (live, not scripted). See `src/adapter_backends/tmux.rs`.
- `agentmux_adapter_acp.rs` (`agentmux-adapter-acp`)
  - live ACP wire adapter: ordered ACP bootstrap inside the adapter,
    framed-write submit with trichotomy acks, agent permissions
    raised as wire choices, replay-buffer look.
  - `--agent-command` names the agent child (stub-swappable in
    tests); `--script` is intentionally absent (live, not scripted).
    See `src/adapter_acp/`.
- `agentmux_adapter_pty.rs` (`agentmux-adapter-pty`, requires the
  `pty` feature)
  - live pty wire adapter: one privately-owned portable-pty child,
    master-write submit with the terminator evidence rule,
    terminal-snapshot look, no choice raising (generic profile
    only).
  - `--initial-command` spawns the child; `--script` is intentionally
    absent (live, not scripted). See `src/adapter_backends/pty.rs`.
- `agentmux_acp.rs` (`agentmux-poc-acp`)
  - standalone ACP TUI driver: launches an ACP server (for example
    `opencode acp`) as a subprocess and drives a prompt/response
    session through it.
  - not a wire adapter: it speaks ACP to its child, not the
    agent-adapter wire to the relay.
- `agentmux_pty.rs` (`agentmux-poc-pty`, requires the `pty` feature)
  - libghostty-vt smoke POC: operator smoke-test entry point for the
    terminal binding (spawn a child under a portable-pty PTY, pump
    output through a libghostty-vt terminal, render via ratatui,
    round-trip keystrokes).
  - not a wire adapter, and not used by the relay: the relay
    constructs its own `PtyTransport` per target.

## Notes

- Runtime behavior and argument parsing are implemented in `src/commands/`
  (operator CLI), `src/adapter/` (reference adapter wire engine),
  `src/adapter_backends/` (live tmux/pty effect boundaries), and
  `src/acp/` (ACP client used by the TUI driver).
- Per-transport adapter executables are the reference oracle plus
  the live tmux/pty/ACP adapters; no other binary in this directory
  is one.

## Cross-references

- `src/commands/README.md` — operator CLI surface.
- `src/adapter/` — the wire engine all adapters share plus the
  reference oracle's fixture-script interpreter.
- `src/adapter_backends/` — the live tmux/pty effect boundaries behind
  the wire engine.
- `documentation/architecture/openspec/specs/acp-client/spec.md` — the
  ACP TUI driver contract.
- `src/pty/README.md` — the Pty transport the smoke POC exercises.
