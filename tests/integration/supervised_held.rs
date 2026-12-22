//! Held-bundle pins for supervised startup (Tier-1 findings on
//! the eager-startup stack): a process-only host holds supervised
//! members until `up`, the first `up` election reports hosted,
//! and a bind failure through `up` is typed and visible.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use agentmux::relay::{RelayRequest, RelayResponse, request_relay};
use tempfile::TempDir;

use super::supervised_activation::{
    counter_runs, resolve_tmux, write_activation_config,
};
use crate::support::relay_delivery::{
    spawn_relay_with_fake_tmux_and_env_and_args, tmux_available,
};

/// Held-bundle pins (Tier-1 findings on the eager-startup stack):
/// under a process-only (`--no-autostart`) host the supervised
/// member is HELD — visible in `list` with the held status, sends
/// refused `runtime_bundle_held`, no election scheduled — and the
/// first `up` that elects it reports hosted (changed), while a
/// repeated `up` reports skipped with exactly one adapter seed.
/// The failure variant drives a real bind failure through `up`
/// (nonexistent adapter executable): the attempt discharges the
/// held inscription and records a typed startup failure instead
/// of leaving a stale deferral behind.
async fn run_held_scenario(adapter_exe: &str, expect_success: bool) {
    if !tmux_available() {
        return;
    }
    let temporary = TempDir::new().expect("tempdir");
    let config_root = temporary.path().join("config");
    let counter = temporary.path().join("initial-runs");
    let roots = write_activation_config(
        &config_root,
        &counter,
        adapter_exe,
        "tmux",
        true,
    );
    // Held staging: bundle does not autostart, the host runs
    // process-only, and the policy authorizes up for the requester.
    fs::write(
        config_root.join("policies.toml"),
        r#"
format-version = 1
default = "default"

[[policies]]
id = "default"

[policies.controls]
list = "home"
look = "home"
raww = "home"
send = "home"
updown = "home"
"#,
    )
    .expect("policies with updown write");
    let bundle_path = config_root.join("bundles/party.toml");
    let bundle_text = fs::read_to_string(&bundle_path).expect("bundle reads");
    fs::write(
        &bundle_path,
        bundle_text.replace("autostart = true", "autostart = false"),
    )
    .expect("autostart=false writes");

    let state_root = temporary.path().join("state");
    let inscriptions_root = temporary.path().join("inscriptions");
    let relay_socket = state_root.join("relay.sock");
    let _child = spawn_relay_with_fake_tmux_and_env_and_args(
        "party",
        &roots,
        &state_root,
        &inscriptions_root,
        &resolve_tmux(),
        &[],
        &["--no-autostart"],
    );
    {
        let sentinel = state_root.join("relay.ready");
        let deadline = Instant::now() + Duration::from_secs(25);
        while !(sentinel.exists() && relay_socket.exists()) {
            assert!(
                Instant::now() < deadline,
                "relay ready sentinel never appeared"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    let list_beta = |socket: &Path| {
        let response = request_relay(
            socket,
            "party",
            "alpha",
            &RelayRequest::List {
                requester_session: Some("alpha".to_string()),
            },
        )
        .expect("list answers");
        let RelayResponse::List { bundle, .. } = response else {
            panic!("expected a list response, got {response:?}");
        };
        bundle
            .principals
            .into_iter()
            .find(|principal| principal.id == "beta@party")
            .expect("beta is listed while held, never silently absent")
    };

    // Held posture before any `up`: held status, not ready, and a
    // send is refused because no election is scheduled — the
    // first-send deferred spelling would lie here.
    let beta = list_beta(&relay_socket);
    assert!(!beta.ready, "a held member is not ready");
    assert_eq!(
        beta.status.as_deref(),
        Some("held (process-only host; election on up)"),
        "the held disposition is shown, not a first-send deferral"
    );
    let send_response = request_relay(
        &relay_socket,
        "party",
        "alpha",
        &RelayRequest::Send {
            request_id: Some("req-held".to_string()),
            requester_session: "alpha".to_string(),
            message: "held-marker".to_string(),
            targets: vec!["beta@party".to_string()],
            broadcast: false,
            on_behalf_of: None,
        },
    )
    .expect("send answers");
    assert!(
        matches!(
            &send_response,
            RelayResponse::Error { error } if error.code == "runtime_bundle_held"
        ),
        "a send to a held bundle is refused held, got {send_response:?}"
    );
    assert_eq!(counter_runs(&counter), 0, "no adapter seed while held");

    // First `up`: attempts beta's startup. Success elects the
    // worker and reports hosted; bind failure records a typed
    // startup failure. Either way the held inscription is
    // discharged by the attempt. On the failure path the bind
    // refusal spends the supervisor handshake budget before the
    // worker records it — longer than the socket client's own
    // response timeout — so the `up` call may time out
    // client-side while the relay completes the attempt; the
    // failure variant asserts on the recorded outcome polled
    // from `list`, not on the `up` response arriving.
    let up_result =
        request_relay(&relay_socket, "party", "alpha", &RelayRequest::Up);
    if expect_success {
        let up_response = up_result.expect("up answers");
        let RelayResponse::BundleTransition {
            bundles,
            changed_any,
            ..
        } = up_response
        else {
            panic!("expected a bundle transition, got {up_response:?}");
        };
        assert_eq!(bundles.len(), 1, "one bundle transition: {bundles:?}");
        assert_eq!(
            bundles[0].outcome, "hosted",
            "first up that elects the adapter reports hosted: {bundles:?}"
        );
        assert!(changed_any, "first up is a change");
        let beta = list_beta(&relay_socket);
        assert_eq!(
            beta.status, None,
            "the up attempt discharged the held inscription"
        );
        assert!(beta.ready, "beta serving after first up");
        assert_eq!(
            counter_runs(&counter),
            1,
            "exactly one adapter seed from the first up election"
        );

        // Repeated `up`: adoption, not a new election — skipped,
        // and still exactly one seed.
        let up_response =
            request_relay(&relay_socket, "party", "alpha", &RelayRequest::Up)
                .expect("repeated up answers");
        let RelayResponse::BundleTransition {
            bundles,
            changed_any,
            ..
        } = up_response
        else {
            panic!("expected a bundle transition, got {up_response:?}");
        };
        assert_eq!(
            bundles[0].outcome, "skipped",
            "repeated up over the serving worker reports skipped: {bundles:?}"
        );
        assert!(!changed_any, "repeated up changes nothing");
        assert!(list_beta(&relay_socket).ready, "beta still serving");
        assert_eq!(
            counter_runs(&counter),
            1,
            "still exactly one adapter seed after repeated up"
        );
    } else {
        // If the response arrived, the attempt reports degraded
        // (alpha ready, beta failed); if it timed out client-side,
        // the relay-side attempt is still the authority — the
        // poll below waits for its recorded outcome either way.
        if let Ok(RelayResponse::BundleTransition { bundles, .. }) = &up_result
        {
            assert_eq!(
                bundles[0].outcome, "degraded",
                "alpha ready + beta bind failure reports degraded: {bundles:?}"
            );
        }
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            let list_response = request_relay(
                &relay_socket,
                "party",
                "alpha",
                &RelayRequest::List {
                    requester_session: Some("alpha".to_string()),
                },
            )
            .expect("list answers");
            let RelayResponse::List { bundle, .. } = list_response else {
                panic!("expected a list response, got {list_response:?}");
            };
            let beta_failed = bundle
                .recent_startup_failures
                .iter()
                .any(|failure| failure.session_id == "beta");
            let beta_status = bundle
                .principals
                .iter()
                .find(|principal| principal.id == "beta@party")
                .map(|principal| (principal.ready, principal.status.clone()));
            if beta_failed && matches!(beta_status, Some((false, None))) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "beta's bind failure never became the visible record                  (failures: {:?}, beta: {beta_status:?}); inscriptions                  tail: {}",
                bundle.recent_startup_failures,
                {
                    let log = fs::read_to_string(
                        inscriptions_root.join("relay.log"),
                    )
                    .unwrap_or_default();
                    let tail: Vec<&str> = log.lines().rev().take(12).collect();
                    tail.join(" | ")
                }
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        assert_eq!(
            counter_runs(&counter),
            0,
            "no adapter seed from a failed bind"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supervised_member_held_until_up_then_elected_once() {
    run_held_scenario(env!("CARGO_BIN_EXE_agentmux-adapter-tmux"), true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supervised_member_bind_failure_through_up_is_visible() {
    // /bin/false exists and is executable (registry resolution
    // rejects a nonexistent path at load time, before any bind):
    // the launch spawns, the child exits without a hello, and the
    // bind refuses Lost — a prompt, typed bind failure.
    run_held_scenario("/bin/false", false).await;
}
