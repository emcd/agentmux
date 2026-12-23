//! Shared command execution for agentmux binaries.

use std::{io::IsTerminal, path::PathBuf};

use crate::runtime::error::RuntimeError;

mod bundle;
mod change;
mod check;
mod down;
mod drop;
mod host;
mod link;
mod list;
mod look;
mod new;
mod raww;
mod send;
mod shared;
mod tui;
mod up;

#[derive(Clone, Debug, Default)]
pub(super) struct RuntimeArguments {
    pub(super) configuration_layers: Vec<PathBuf>,
    pub(super) state_root: Option<PathBuf>,
    pub(super) inscriptions_root: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub(super) struct RelayHostArguments {
    pub(super) no_autostart: bool,
    /// CLI override for `require-session-credentials`. `Some(true)` from
    /// `--require-credentials`; `None` when the flag is absent, leaving the value
    /// to the environment override, `relay.toml`, then the default. Not itself a
    /// default — precedence resolution lives in the relay configuration loader.
    pub(super) require_session_credentials: Option<bool>,
    /// CLI override for `watch-bundles`. `Some(false)` from `--no-watch`; `None`
    /// when the flag is absent, deferring to environment, `relay.toml`, then the
    /// default-on behavior.
    pub(super) watch_bundles: Option<bool>,
    /// Opt-in journal/syslog mirror for startup-family
    /// inscriptions (`--journal-sink`): critical startup outcomes
    /// also land in the system journal where stderr may be
    /// swallowed. Inscriptions stay authoritative either way.
    pub(super) journal_sink: bool,
    pub(super) runtime: RuntimeArguments,
}

#[derive(Clone, Debug)]
pub(super) enum BundleAction {
    Up,
    Down,
}

#[derive(Clone, Debug)]
pub(super) enum BundleSelector {
    Bundle(String),
    Group(String),
}

#[derive(Clone, Debug)]
pub(super) struct BundleArguments {
    pub(super) action: BundleAction,
    pub(super) selector: BundleSelector,
    pub(super) runtime: RuntimeArguments,
}

#[derive(Clone, Debug, Default)]
pub(super) struct McpHostArguments {
    pub(super) bundle_name: Option<String>,
    /// Bundle supplied in the *default* tier, below the injected bring-up
    /// environment. Exists so generated client configuration can seed a bundle
    /// without impersonating invocation intent, which `--bundle` asserts.
    pub(super) default_bundle: Option<String>,
    pub(super) session_name: Option<String>,
    pub(super) runtime: RuntimeArguments,
}

#[derive(Clone, Debug, Default)]
pub(super) struct ListArguments {
    pub(super) namespace: Option<String>,
    pub(super) session_selector: Option<String>,
    pub(super) output_json: bool,
    pub(super) runtime: RuntimeArguments,
}

#[derive(Clone, Debug)]
pub(super) struct LookArguments {
    pub(super) bundle_name: Option<String>,
    pub(super) session_selector: Option<String>,
    pub(super) target_session: String,
    pub(super) lines: Option<u64>,
    pub(super) runtime: RuntimeArguments,
}

#[derive(Clone, Debug)]
pub(super) struct TuiArguments {
    pub(super) bundle_name: Option<String>,
    pub(super) session_selector: Option<String>,
    pub(super) lines: Option<u64>,
    pub(super) runtime: RuntimeArguments,
}

#[derive(Clone, Debug)]
pub(super) struct SendArguments {
    pub(super) bundle_name: Option<String>,
    pub(super) session_selector: Option<String>,
    pub(super) request_id: Option<String>,
    pub(super) message: String,
    pub(super) targets: Vec<String>,
    pub(super) broadcast: bool,
    pub(super) output_json: bool,
    pub(super) runtime: RuntimeArguments,
}

#[derive(Clone, Debug)]
pub(super) struct NewPeerArguments {
    pub(super) principal_id: String,
    pub(super) scope: Option<String>,
    pub(super) output_path: Option<String>,
    pub(super) write_to_config: bool,
    pub(super) bundle_name: Option<String>,
    pub(super) session_selector: Option<String>,
    pub(super) output_json: bool,
    pub(super) runtime: RuntimeArguments,
}

#[derive(Clone, Debug)]
pub(super) struct ChangePskArguments {
    pub(super) principal_id: String,
    pub(super) output_path: Option<String>,
    pub(super) write_to_config: bool,
    pub(super) bundle_name: Option<String>,
    pub(super) session_selector: Option<String>,
    pub(super) output_json: bool,
    pub(super) runtime: RuntimeArguments,
}

#[derive(Clone, Debug)]
pub(super) struct ChangeScopeArguments {
    pub(super) principal_id: String,
    pub(super) scope: String,
    pub(super) bundle_name: Option<String>,
    pub(super) session_selector: Option<String>,
    pub(super) output_json: bool,
    pub(super) runtime: RuntimeArguments,
}

#[derive(Clone, Debug)]
pub(super) struct DropPeerArguments {
    pub(super) principal_id: String,
    pub(super) bundle_name: Option<String>,
    pub(super) session_selector: Option<String>,
    pub(super) output_json: bool,
    pub(super) runtime: RuntimeArguments,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LinkPeerMode {
    OneWay,
    Paired,
}

#[derive(Clone, Debug)]
pub(super) struct LinkPeerPairedArguments {
    pub(super) peer_alias: String,
    pub(super) peer_scope: Option<String>,
    pub(super) peer_connect_as: String,
}

#[derive(Clone, Debug)]
pub(super) struct LinkPeerArguments {
    pub(super) mode: LinkPeerMode,
    pub(super) issuer_state_root: std::path::PathBuf,
    pub(super) destination_state_root: std::path::PathBuf,
    pub(super) issuer_configuration_layers: Vec<std::path::PathBuf>,
    pub(super) destination_configuration_layers: Vec<std::path::PathBuf>,
    pub(super) inscriptions_root: Option<std::path::PathBuf>,
    pub(super) alias: String,
    pub(super) connect_as: String,
    pub(super) scope: Option<String>,
    pub(super) alias_scope: Option<String>,
    pub(super) paired: Option<LinkPeerPairedArguments>,
    pub(super) upgrade: bool,
    pub(super) bundle_name: Option<String>,
    pub(super) session_selector: Option<String>,
    pub(super) issuer_bundle_name: Option<String>,
    pub(super) issuer_session_selector: Option<String>,
    pub(super) destination_bundle_name: Option<String>,
    pub(super) destination_session_selector: Option<String>,
    pub(super) output_json: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct CheckArguments {
    /// Optional single bundle to validate; `None` validates every discoverable
    /// bundle.
    pub(super) bundle_id: Option<String>,
    /// Suppresses success output, leaving the exit code and any failure report.
    pub(super) quiet: bool,
    pub(super) runtime: RuntimeArguments,
}

#[derive(Clone, Debug)]
pub(super) struct RawwArguments {
    pub(super) bundle_name: Option<String>,
    pub(super) session_selector: Option<String>,
    pub(super) target_session: String,
    pub(super) text: String,
    pub(super) no_enter: bool,
    pub(super) output_json: bool,
    pub(super) runtime: RuntimeArguments,
}

#[derive(Clone, Debug)]
pub(super) struct RelayHostStartupBundle {
    pub(super) bundle_name: String,
    pub(super) outcome: String,
    pub(super) reason_code: Option<String>,
    pub(super) reason: Option<String>,
    pub(super) details: Option<serde_json::Value>,
}

#[derive(Clone, Debug)]
pub(super) struct RelayHostStartupSummary {
    pub(super) schema_version: u32,
    pub(super) host_mode: String,
    pub(super) bundles: Vec<RelayHostStartupBundle>,
    pub(super) hosted_bundle_count: usize,
    pub(super) degraded_bundle_count: usize,
    pub(super) skipped_bundle_count: usize,
    pub(super) failed_bundle_count: usize,
    pub(super) hosted_any: bool,
}

#[derive(Clone, Debug)]
pub(super) struct BundleTransitionResult {
    pub(super) bundle_name: String,
    pub(super) outcome: String,
    pub(super) reason_code: Option<String>,
    pub(super) reason: Option<String>,
    pub(super) details: Option<serde_json::Value>,
}

#[derive(Clone, Debug)]
pub(super) struct BundleTransitionSummary {
    pub(super) schema_version: u32,
    pub(super) action: String,
    pub(super) bundles: Vec<BundleTransitionResult>,
    pub(super) changed_bundle_count: usize,
    pub(super) degraded_bundle_count: usize,
    pub(super) skipped_bundle_count: usize,
    pub(super) failed_bundle_count: usize,
    pub(super) changed_any: bool,
}

pub(super) const LOOK_LINES_MINIMUM: u64 = 1;
pub(super) const LOOK_LINES_MAXIMUM: u64 = 1000;

/// Runs the unified `agentmux` CLI entrypoint.
pub async fn run_agentmux(arguments: Vec<String>) -> Result<(), RuntimeError> {
    if arguments.is_empty() {
        if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
            return tui::run_agentmux_tui(&[]);
        }
        print_agentmux_help();
        return Err(RuntimeError::validation(
            "validation_missing_subcommand",
            "no subcommand provided in non-interactive context",
        ));
    }

    match arguments[0].as_str() {
        "--help" | "-h" => {
            print_agentmux_help();
            Ok(())
        },
        "--version" | "-V" => {
            print_agentmux_version();
            Ok(())
        },
        "host" => host::run_agentmux_host(&arguments[1..]).await,
        "up" => up::run_agentmux_up(&arguments[1..]),
        "down" => down::run_agentmux_down(&arguments[1..]),
        "list" => list::run_agentmux_list(&arguments[1..]),
        "look" => look::run_agentmux_look(&arguments[1..]),
        "raww" => raww::run_agentmux_raww(&arguments[1..]),
        "new" => new::run_agentmux_new(&arguments[1..]),
        "link" => link::run_agentmux_link(&arguments[1..]),
        "change" => change::run_agentmux_change(&arguments[1..]),
        "drop" => drop::run_agentmux_drop(&arguments[1..]),
        "check" => check::run_agentmux_check(&arguments[1..]),
        "tui" => tui::run_agentmux_tui(&arguments[1..]),
        "send" => send::run_agentmux_send(&arguments[1..]),
        unknown => Err(RuntimeError::InvalidArgument {
            argument: unknown.to_string(),
            message: "unknown subcommand".to_string(),
        }),
    }
}

fn print_agentmux_version() {
    println!(concat!(
        env!("CARGO_PKG_NAME"),
        " ",
        env!("CARGO_PKG_VERSION")
    ));
}

fn print_agentmux_help() {
    println!(concat!(
        "Usage: agentmux <command> [options]\n",
        "\n",
        "Commands:\n",
        "  host relay [--no-autostart] [--require-credentials] [--no-watch] [--configuration-directory PATH] ",
        "[--state-directory PATH] [--inscriptions-directory PATH|",
        "--logs-directory PATH]\n",
        "  host mcp [--bundle NAME] [--default-bundle NAME] [--session-name NAME] ",
        "[--configuration-directory PATH] [--state-directory PATH] ",
        "[--inscriptions-directory PATH|--logs-directory PATH]\n",
        "  up (<bundle-id> | --group GROUP) [--configuration-directory PATH] ",
        "[--state-directory PATH] [--inscriptions-directory PATH|",
        "--logs-directory PATH]\n",
        "  down (<bundle-id> | --group GROUP) [--configuration-directory PATH] ",
        "[--state-directory PATH] [--inscriptions-directory PATH|",
        "--logs-directory PATH]\n",
        "  list principals [--namespace NAME|GLOBAL|*] [--as-session NAME] [--json] ",
        "[--configuration-directory PATH] [--state-directory PATH] ",
        "[--inscriptions-directory PATH|--logs-directory PATH]\n",
        "  look <target-session> [--bundle NAME] [--as-session NAME] [--lines N] ",
        "[--configuration-directory PATH] [--state-directory PATH] ",
        "[--inscriptions-directory PATH|--logs-directory PATH]\n",
        "  raww <target-session> --text TEXT [--no-enter] [--bundle NAME] ",
        "[--as-session NAME] [--json] [--configuration-directory PATH] ",
        "[--state-directory PATH] [--inscriptions-directory PATH|",
        "--logs-directory PATH]\n",
        "  new peer <principal_id> [--scope SCOPE] [--output PATH] [--bundle NAME] ",
        "[--as-session NAME] [--json] [--configuration-directory PATH] ",
        "[--state-directory PATH] [--inscriptions-directory PATH|",
        "--logs-directory PATH]\n",
        "  change psk <principal_id> [--bundle NAME] [--as-session NAME] [--json] ",
        "[--configuration-directory PATH] [--state-directory PATH] ",
        "[--inscriptions-directory PATH|--logs-directory PATH]\n",
        "  drop peer <principal_id> [--bundle NAME] [--as-session NAME] [--json] ",
        "[--configuration-directory PATH] [--state-directory PATH] ",
        "[--inscriptions-directory PATH|--logs-directory PATH]\n",
        "  link peer --issuer-state-directory PATH --destination-state-directory PATH ",
        "--alias ALIAS --connect-as ID [--scope SCOPE] [--alias-scope SCOPE] ",
        "[--paired --peer-alias ALIAS --peer-scope SCOPE --peer-connect-as ID] ",
        "[--upgrade] [--bundle NAME] [--as-session NAME] [--json]\n",
        "  check configuration [<bundle-id>] [-q|--quiet] [--configuration-directory PATH] ",
        "[--state-directory PATH] [--inscriptions-directory PATH|",
        "--logs-directory PATH]\n",
        "  tui [--bundle NAME] [--as-session NAME] [--lines N] ",
        "[--configuration-directory PATH] [--state-directory PATH] ",
        "[--inscriptions-directory PATH|--logs-directory PATH]\n",
        "  send (--target NAME ... | --broadcast) [--message TEXT] ",
        "[--request-id ID] [--bundle NAME] ",
        "[--as-session NAME] [--json] [--configuration-directory PATH] ",
        "[--state-directory PATH] [--inscriptions-directory PATH|",
        "--logs-directory PATH]\n",
        "\n",
        "Global flags:\n",
        "  --configuration-directory PATH\n",
        "                 Configuration layer. Repeatable; layers are searched in the\n",
        "                 order given, so the FIRST occurrence wins. Also settable as\n",
        "                 AGENTMUX_CONFIGURATION_DIRECTORY, a ':'-separated list in the\n",
        "                 same order. Supplying any layer replaces the default entirely.\n",
        "  --state-directory PATH\n",
        "                 State root. Also settable as AGENTMUX_STATE_DIRECTORY, which the\n",
        "                 flag outranks. One state root is one relay: isolate a deployment\n",
        "                 by naming a distinct root.\n",
        "  -h, --help     Print this help and exit\n",
        "  -V, --version  Print the agentmux version and exit"
    ));
}
