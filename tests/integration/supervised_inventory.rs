//! Inventory residual pins (Tier-1 HOLD #3, finding 5): refused
//! legacy creation retires held and closes inventory cleanly;
//! a corrupt failure history still closes inventory before the
//! persistence error returns.

use agentmux::relay::{RelayRequest, RelayResponse, request_relay};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

use super::supervised_activation::resolve_tmux;
use super::supervised_held::wait_for_sentinel;
use crate::support::relay_delivery::{
    spawn_relay_with_fake_tmux_and_env_and_args, tmux_available,
};

/// Legacy held-config for the inventory residual pins: one
/// coder-backed tmux beta whose creation the fake-tmux wrapper
/// refuses (new-session for beta exits 1 before spawn; every
/// other call delegates to the real tmux).
fn write_legacy_refused_config(
    root: &Path,
    counter: &Path,
) -> agentmux::configuration::ConfigurationRoots {
    let bundles = root.join("bundles");
    fs::create_dir_all(&bundles).expect("bundles dir");
    fs::write(
        root.join("coders.toml"),
        format!(
            "\nformat-version = 1\n\n[[coders]]\nid = \"beta-coder\"\n\n[coders.tmux]\ninitial-command = \"sh -c 'echo run >> {}; exec cat'\"\nresume-command = \"cat\"\n",
            counter.display()
        ),
    )
    .expect("coders writes");
    fs::write(
        root.join("policies.toml"),
        "\nformat-version = 1\ndefault = \"default\"\n\n[[policies]]\nid = \"default\"\n\n[policies.controls]\nlist = \"home\"\nlook = \"home\"\nraww = \"home\"\nsend = \"home\"\nupdown = \"home\"\n",
    )
    .expect("policies writes");
    fs::write(root.join("users.toml"), "").expect("users writes");
    fs::write(
        bundles.join("party.toml"),
        format!(
            "\nformat-version = 1\nautostart = false\n\n[[sessions]]\nid = \"beta\"\ndirectory = \"{}\"\ncoder = \"beta-coder\"\npolicy = \"default\"\n",
            root.display()
        ),
    )
    .expect("bundle writes");
    agentmux::configuration::ConfigurationRoots::single(root.to_path_buf())
}

fn write_refusing_wrapper(path: &Path) {
    fs::write(
        path,
        format!(
            "#!/bin/sh\ncase \"$*\" in *new-session*beta*) echo 'refused before spawn' >&2; exit 1;; *) exec {} \"$@\";; esac\n",
            resolve_tmux().display()
        ),
    )
    .expect("refusing wrapper writes");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))
            .expect("wrapper chmod");
    }
}

fn list_beta_status(socket: &Path) -> (bool, Option<String>) {
    let response = request_relay(
        socket,
        "party",
        "beta",
        &RelayRequest::List {
            requester_session: Some("beta".to_string()),
        },
    )
    .expect("list answers");
    let RelayResponse::List { bundle, .. } = response else {
        panic!("expected a list response, got {response:?}");
    };
    let beta = bundle
        .principals
        .iter()
        .find(|principal| principal.id == "beta@party")
        .expect("beta listed");
    (beta.ready, beta.status.clone())
}

fn inventory_lines(log: &str) -> Vec<&str> {
    log.lines()
        .filter(|line| line.contains("\"event\":\"relay.startup.inventory\""))
        .collect()
}

/// Residual pin 1 (finding 5): a legacy creation failure during
/// `up` retires the held inscription when the attempt begins —
/// list shows the failure with no held status, and the closing
/// inventory accounts the member failed with no mismatch.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_legacy_creation_clears_held_and_closes_inventory() {
    if !tmux_available() {
        return;
    }
    let temporary = TempDir::new().expect("tempdir");
    let config_root = temporary.path().join("config");
    let counter = temporary.path().join("initial-runs");
    let roots = write_legacy_refused_config(&config_root, &counter);
    let refusing = temporary.path().join("refusing-tmux.sh");
    write_refusing_wrapper(&refusing);
    let state_root = temporary.path().join("state");
    let inscriptions_root = temporary.path().join("inscriptions");
    let relay_socket = state_root.join("relay.sock");
    let _child = spawn_relay_with_fake_tmux_and_env_and_args(
        "party",
        &roots,
        &state_root,
        &inscriptions_root,
        &refusing,
        &[],
        &["--no-autostart"],
    );
    wait_for_sentinel(&state_root, &relay_socket);
    let (ready, status) = list_beta_status(&relay_socket);
    assert!(!ready);
    assert_eq!(
        status.as_deref(),
        Some("held (process-only host; election on up)"),
        "initially held"
    );

    let up = request_relay(&relay_socket, "party", "beta", &RelayRequest::Up)
        .expect("up answers");
    assert!(
        matches!(
            &up,
            RelayResponse::BundleTransition { bundles, .. }
                if bundles.first().is_some_and(|b| b.outcome == "failed")
        ),
        "single refused member reports failed: {up:?}"
    );
    let (ready, status) = list_beta_status(&relay_socket);
    assert!(!ready);
    assert_eq!(
        status, None,
        "creation attempt retired the held inscription"
    );
    let log = fs::read_to_string(inscriptions_root.join("relay.log"))
        .unwrap_or_default();
    let inventories = inventory_lines(&log);
    assert!(
        inventories.len() >= 2,
        "process-only and closing inventories both landed: {inventories:?}"
    );
    let closing = inventories.last().expect("closing inventory");
    assert!(
        closing.contains("\"configured\":1")
            && closing.contains("\"failed\":1")
            && closing.contains("\"held\":0")
            && closing.contains("\"unaccounted\":0"),
        "closing inventory accounts the failure cleanly: {closing}"
    );
    assert_eq!(
        log.matches("relay.startup.inventory_mismatch").count(),
        0,
        "no inventory mismatch is recorded"
    );
}

/// Residual pin 2 (finding 5): with a corrupt startup-failure
/// history file, `up` errors at persistence — but the closing
/// inventory still lands before the error returns, on every
/// attempt.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn broken_failure_history_still_closes_inventory() {
    if !tmux_available() {
        return;
    }
    let temporary = TempDir::new().expect("tempdir");
    let config_root = temporary.path().join("config");
    let counter = temporary.path().join("initial-runs");
    let roots = write_legacy_refused_config(&config_root, &counter);
    let refusing = temporary.path().join("refusing-tmux.sh");
    write_refusing_wrapper(&refusing);
    let state_root = temporary.path().join("state");
    // Corrupt history at the exact path the persistence layer reads.
    let history_dir = state_root.join("bundles").join("party");
    fs::create_dir_all(&history_dir).expect("history dir");
    fs::write(history_dir.join("startup_failures.json"), "not json")
        .expect("corrupt history writes");
    let inscriptions_root = temporary.path().join("inscriptions");
    let relay_socket = state_root.join("relay.sock");
    let _child = spawn_relay_with_fake_tmux_and_env_and_args(
        "party",
        &roots,
        &state_root,
        &inscriptions_root,
        &refusing,
        &[],
        &["--no-autostart"],
    );
    wait_for_sentinel(&state_root, &relay_socket);

    for attempt in 1..=2 {
        let up =
            request_relay(&relay_socket, "party", "beta", &RelayRequest::Up)
                .expect("up answers (error response)");
        assert!(
            matches!(up, RelayResponse::Error { .. }),
            "attempt {attempt} surfaces the persistence error: {up:?}"
        );
        let log = fs::read_to_string(inscriptions_root.join("relay.log"))
            .unwrap_or_default();
        let inventories = inventory_lines(&log);
        assert!(
            inventories.len() > attempt,
            "attempt {attempt} still closed with an inventory \
             ({} inventories so far); tail: {}",
            inventories.len(),
            log.lines().rev().take(4).collect::<Vec<_>>().join(" | ")
        );
        let closing = inventories.last().expect("closing inventory");
        assert!(
            closing.contains("\"failed\":1")
                && closing.contains("\"unaccounted\":0"),
            "closing inventory accounts the failure: {closing}"
        );
        // List itself refuses on the corrupt history (pre-existing
        // load behavior, out of scope here); the held retirement
        // is proven by the closing inventory's held=0 above.
        assert!(
            closing.contains("\"held\":0"),
            "held retired despite history error: {closing}"
        );
    }
}
