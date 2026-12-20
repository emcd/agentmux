//! Shared primitives for agentmux executables.

pub mod acp;
pub mod adapter;
pub mod adapter_acp;
pub mod adapter_backends;
pub mod commands;
pub mod configuration;
pub mod envelope;
pub mod mcp;
pub mod operations;
pub mod protocol;
pub mod relay;
pub mod runtime;
pub mod tmux;
pub mod transports;
pub mod tui;

#[cfg(feature = "pty")]
pub mod pty;

/// Returns a human-readable startup line for a binary.
pub fn startup_line(binary: &str) -> String {
    format!(
        "{binary} starting ({name} v{version})",
        name = env!("CARGO_PKG_NAME"),
        version = env!("CARGO_PKG_VERSION"),
    )
}
