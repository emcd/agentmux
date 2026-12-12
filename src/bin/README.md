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
  - the only wire-adapter binary that ships: deterministic reference
    adapter for the frozen agent-adapter wire.
  - reads newline-delimited JSON-RPC 2.0 frames on stdin, executes
    scripted turns from a TOML fixture, writes response frames on
    stdout; diagnostics go to stderr, stdout carries frames only.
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
  (operator CLI), `src/adapter/` (reference adapter), and `src/acp/`
  (ACP client used by the TUI driver).
- There is no tmux adapter binary: tmux is a hosting mechanism (child
  process management for coder sessions), not an adapter transport.
- Per-transport adapter executables beyond the reference adapter are
  follow-on work; no other binary in this directory is one.

## Cross-references

- `src/commands/README.md` — operator CLI surface.
- `src/adapter/` — the reference adapter implementation and the frozen
  agent-adapter wire contract it speaks.
- `documentation/architecture/openspec/specs/acp-client/spec.md` — the
  ACP TUI driver contract.
- `src/pty/README.md` — the Pty transport the smoke POC exercises.
