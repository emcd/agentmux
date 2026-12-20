//! ACP-profile standalone wire adapter (`agentmux-adapter-acp`).
//!
//! Implements the ADAPTER SIDE of the frozen agent-adapter wire for the
//! ACP profile, against a live ACP agent child: the ordered ACP
//! bootstrap runs inside the adapter, submits drive real framed
//! `session/prompt` writes, agent permissions raise `requestChoice`,
//! looks render from the live replay buffer, and per-turn persist
//! markers flow to the supervisor. Sibling [`crate::adapter`] is the
//! scripted reference implementation whose wire machinery (framing,
//! binding, pending tables, handshake math) this tree reuses by
//! composition; nothing here forks it.
//!
//! No-back-edge: this tree never imports `crate::relay`,
//! `crate::mcp`, `crate::transports`, `crate::acp`, `crate::tmux`, or
//! `crate::pty`. The ACP client behavior it needs (agent-protocol
//! framing, permission handling, replay snapshots) is ported onto
//! adapter-owned types — see [`resolve`] — never reached through the
//! in-process transport modules. Enforced by
//! `scripts/lint-delivery-protocol-boundary.py`.

pub mod agent;
pub mod backend;
pub mod bootstrap;
pub mod replay_buf;
pub mod resolve;
pub mod turn;

/// ACP agent protocol version offered at `initialize`.
pub const AGENT_PROTOCOL_VERSION: u64 = 1;

/// Client name reported to the agent child.
pub const AGENT_CLIENT_NAME: &str = "agentmux-adapter-acp";
