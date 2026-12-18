//! Live effect boundaries for the wire-adapter executables.
//!
//! The reference adapter (`src/adapter/`) is driven by fixture
//! scripts; these backends drive the same wire engine against real
//! terminal transports. Each backend owns its agent child and effect
//! set under the adapter process: spawn at startup, write for
//! submit, capture for look, reap at teardown. Cleanup is
//! adapter-owned: the supervisor's out-of-band process-group fence
//! reaches the adapter (and, for tmux, its foreground server
//! spawned inside the group), but a payload that leaves the group
//! by design — a setsid pty child above all — is not covered by
//! group absence, per the cessation-evidence scope in
//! `supervise.rs`. A backend must therefore kill and reap its own
//! tracked children on every teardown path, cooperative or
//! signal-driven, and leave no lingering children on clean
//! shutdown either.
//!
//! This tree is deliberately outside `src/adapter/`: the wire engine
//! stays product-import-free per the no-back-edge lint, while the
//! backends reuse leaf transport helpers (`crate::tmux` pane I/O,
//! `crate::pty` command tokenization) as ordinary library code.

pub mod launch;
pub mod supervise;
pub mod tmux;

#[cfg(feature = "pty")]
pub mod pty;
#[cfg(feature = "pty")]
pub(crate) mod pty_terminal;
