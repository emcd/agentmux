//! Supervisor launch mapping for the dedicated live adapters.
//!
//! The supervisor composes the child argv as
//! `<executable> --target <session> --profile <name> --executable
//! <exe>` followed by `AdapterSupervisorConfig::args` — these
//! builders produce exactly that config for each transport: the
//! executable the operator named, profile `generic` (the only
//! dialect either binary speaks; `--profile tmux` refuses at
//! startup), and the transport argv in `args`:
//! `--initial-command <cmd>` always, `--directory <dir>` when
//! given, and for pty `--term-protocol/--cols/--rows` when given.
//! Absent optionals are simply not emitted — the binaries own
//! their defaults (directory `.`, term protocol
//! `xterm-256color`, 120x40).
//!
//! There is no environment contract: every knob is argv, and
//! `env` stays empty — meaning no extra overrides are added,
//! not an empty inherited environment. Backend's dispatcher
//! routes against these builders; changing the argv shape here
//! changes it in lockstep with the binaries' parsers. On
//! composition the dispatcher retains its own policy fields
//! (notably `payload_sweep_required=true` for both transports);
//! these builders supply executable/profile/argv only.
//!
//! Directory inputs are `&str`, never `&Path`: argv elements are
//! strings, and a lossy `Path::display()` conversion of a
//! non-UTF8 directory would silently name a different directory
//! (one containing U+FFFD). A dispatcher holding a non-UTF8
//! path must reject it BEFORE calling — never lossy-convert,
//! and never drop it to absent/default.

use crate::relay::{AdapterProfile, AdapterSupervisorConfig};

/// Builds the supervisor config for one `agentmux-adapter-pty`
/// instance serving `target_session` with `initial_command`
/// running as its child in the adapter's pty.
pub fn build_supervisor_config_pty(
    executable: impl Into<String>,
    target_session: impl Into<String>,
    initial_command: impl Into<String>,
    directory: Option<&str>,
    term_protocol: Option<&str>,
    cols: Option<u16>,
    rows: Option<u16>,
) -> AdapterSupervisorConfig {
    let mut args =
        vec!["--initial-command".to_string(), initial_command.into()];
    if let Some(directory) = directory {
        args.push("--directory".to_string());
        args.push(directory.to_string());
    }
    if let Some(term_protocol) = term_protocol {
        args.push("--term-protocol".to_string());
        args.push(term_protocol.to_string());
    }
    if let Some(cols) = cols {
        args.push("--cols".to_string());
        args.push(cols.to_string());
    }
    if let Some(rows) = rows {
        args.push("--rows".to_string());
        args.push(rows.to_string());
    }
    AdapterSupervisorConfig::minimal(
        executable,
        target_session,
        AdapterProfile::Generic,
    )
    .with_args(args)
}

/// Builds the supervisor config for one `agentmux-adapter-tmux`
/// instance serving `target_session` with `initial_command`
/// running in its private tmux server's bound session.
pub fn build_supervisor_config_tmux(
    executable: impl Into<String>,
    target_session: impl Into<String>,
    initial_command: impl Into<String>,
    directory: Option<&str>,
) -> AdapterSupervisorConfig {
    let mut args =
        vec!["--initial-command".to_string(), initial_command.into()];
    if let Some(directory) = directory {
        args.push("--directory".to_string());
        args.push(directory.to_string());
    }
    AdapterSupervisorConfig::minimal(
        executable,
        target_session,
        AdapterProfile::Generic,
    )
    .with_args(args)
}

impl AdapterSupervisorConfig {
    /// Attaches transport argv assembled by the launch mapping.
    /// Kept as a builder over `minimal` so every other knob stays
    /// at its contract default.
    fn with_args(mut self, args: Vec<String>) -> Self {
        self.args = args;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pty_mapping_carries_command_and_optionals() {
        let config = build_supervisor_config_pty(
            "/opt/agentmux-adapter-pty",
            "seat-1",
            "sleep 30",
            Some("/work"),
            Some("screen-256color"),
            Some(80),
            Some(24),
        );
        assert_eq!(config.executable, "/opt/agentmux-adapter-pty");
        assert_eq!(config.target_session, "seat-1");
        assert_eq!(config.profile, AdapterProfile::Generic);
        assert_eq!(
            config.args,
            [
                "--initial-command",
                "sleep 30",
                "--directory",
                "/work",
                "--term-protocol",
                "screen-256color",
                "--cols",
                "80",
                "--rows",
                "24",
            ]
        );
        assert!(config.env.is_empty(), "no environment contract");
        assert!(config.validate().is_ok());
    }

    #[test]
    fn directory_with_whitespace_and_unicode_is_one_argv_element() {
        // The directory boundary is lossless &str: whitespace or
        // non-ASCII content travels as exactly one argv element,
        // never split, never lossy-converted. (A non-UTF8 path
        // cannot be represented here at all — the dispatcher
        // must reject it before calling; see the module docs.)
        let config = build_supervisor_config_tmux(
            "agentmux-adapter-tmux",
            "seat-3",
            "seed.sh",
            Some("/work/my dir-ü"),
        );
        assert_eq!(
            config.args,
            [
                "--initial-command",
                "seed.sh",
                "--directory",
                "/work/my dir-ü"
            ]
        );
        assert!(config.validate().is_ok());
    }

    #[test]
    fn tmux_mapping_omits_absent_optionals() {
        let config = build_supervisor_config_tmux(
            "agentmux-adapter-tmux",
            "seat-2",
            "seed.sh",
            None,
        );
        assert_eq!(config.profile, AdapterProfile::Generic);
        assert_eq!(config.args, ["--initial-command", "seed.sh"]);
        assert!(config.validate().is_ok());
    }
}
