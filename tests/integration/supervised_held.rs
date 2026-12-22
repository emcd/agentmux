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
            // Deadline-shaped record: the tmux bind failure spends
            // the supervisor handshake budget, so the prime wait
            // concludes on its deadline (the prompt-refusal cause
            // carriage pin is the ACP variant below). Pinning the
            // code + timeout here keeps the two distinguishable.
            let beta_failed =
                bundle.recent_startup_failures.iter().any(|failure| {
                    failure.session_id == "beta"
                        && failure.code == "runtime_startup_failed"
                        && failure
                            .details
                            .as_ref()
                            .and_then(|details| details.get("timeout_ms"))
                            .is_some()
                });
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

/// Supervised ACP held config: one ACP beta member behind the
/// `term-live` registration, stub agent at the far boundary (the
/// same fixture shape the conformance/live ACP suites drive).
fn write_acp_held_config(
    root: &Path,
    adapter_exe: &str,
) -> agentmux::configuration::ConfigurationRoots {
    let bundles = root.join("bundles");
    let profiles = root.join("profiles");
    fs::create_dir_all(&bundles).expect("bundles dir");
    fs::create_dir_all(&profiles).expect("profiles dir");
    fs::write(
        root.join("adapters.toml"),
        format!(
            "\nformat-version = 1\n\n[[adapters]]\nname = \"term-live\"\nexecutable = \"{adapter_exe}\"\nprotocol-major = 2\n"
        ),
    )
    .expect("adapters.toml writes");
    let stub = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/adapter/agent-stub.py");
    fs::write(
        profiles.join("b.toml"),
        format!(
            "\nformat-version = 1\nadapter = \"term-live\"\n\n[acp]\nchannel = \"stdio\"\ncommand = \"python3 {}\"\n",
            stub.display()
        ),
    )
    .expect("profile writes");
    fs::write(
        root.join("coders.toml"),
        "\nformat-version = 1\n\n[[coders]]\nid = \"default\"\n\n[coders.tmux]\ninitial-command = \"sh -lc 'exec sleep 45'\"\nresume-command = \"sh -lc 'exec sleep 45'\"\n",
    )
    .expect("coders.toml writes");
    fs::write(
        root.join("policies.toml"),
        "\nformat-version = 1\ndefault = \"default\"\n\n[[policies]]\nid = \"default\"\n\n[policies.controls]\nlist = \"home\"\nlook = \"home\"\nraww = \"home\"\nsend = \"home\"\nupdown = \"home\"\n",
    )
    .expect("policies.toml writes");
    fs::write(root.join("users.toml"), "").expect("users.toml writes");
    fs::write(
        bundles.join("party.toml"),
        format!(
            "\nformat-version = 1\nautostart = false\n\n[[sessions]]\nid = \"alpha\"\ndirectory = \"{dir}\"\ncoder = \"default\"\npolicy = \"default\"\n\n[[sessions]]\nid = \"beta\"\ndirectory = \"{dir}\"\nprofile = \"b\"\npolicy = \"default\"\n",
            dir = root.display()
        ),
    )
    .expect("bundle writes");
    agentmux::configuration::ConfigurationRoots::single(root.to_path_buf())
}

fn wait_for_sentinel(state_root: &Path, relay_socket: &Path) {
    let sentinel = state_root.join("relay.ready");
    let deadline = Instant::now() + Duration::from_secs(25);
    while !(sentinel.exists() && relay_socket.exists()) {
        assert!(
            Instant::now() < deadline,
            "relay ready sentinel never appeared"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Classification of one send against the gated ACP worker.
#[derive(Debug, PartialEq, Eq)]
enum GatedSend {
    Queued,
    QueueFull,
    Other(String),
}

fn send_to_beta(socket: &Path, message: &str) -> GatedSend {
    let response = request_relay(
        socket,
        "party",
        "alpha",
        &RelayRequest::Send {
            request_id: Some(message.to_string()),
            requester_session: "alpha".to_string(),
            message: message.to_string(),
            targets: vec!["beta@party".to_string()],
            broadcast: false,
            on_behalf_of: None,
        },
    )
    .expect("send answers");
    match &response {
        RelayResponse::Error { error }
            if error.code == "runtime_acp_queue_full" =>
        {
            GatedSend::QueueFull
        },
        RelayResponse::Send { results, .. }
            if matches!(
                results.first().map(|r| &r.outcome),
                Some(agentmux::protocol::SendOutcome::Queued)
            ) =>
        {
            GatedSend::Queued
        },
        other => GatedSend::Other(format!("{other:?}")),
    }
}

/// Queue-bound pin (Tier-1 blocker at c84b6aa0): while the
/// supervised ACP worker is still binding (wrapper parked before
/// exec, nothing consumes tasks), sequential sends queue up to
/// the ACP pending bound (64) and the next is refused
/// `runtime_acp_queue_full`; after release and settlement the
/// capacity returns (a fresh send queues again — not a lifetime
/// cap).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supervised_acp_queue_bound_overflows_while_gated_then_recovers() {
    if !tmux_available() {
        return;
    }
    #[cfg(not(unix))]
    return;
    let temporary = TempDir::new().expect("tempdir");
    let config_root = temporary.path().join("config");
    let entered = temporary.path().join("entered");
    let release = temporary.path().join("release");
    let real_adapter = env!("CARGO_BIN_EXE_agentmux-adapter-acp");
    let wrapper = temporary.path().join("wrap-acp.sh");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\ntouch \"{}\"\nwhile [ ! -f \"{}\" ]; do sleep 0.05; done\nexec {} \"$@\"\n",
            entered.display(),
            release.display(),
            real_adapter
        ),
    )
    .expect("wrapper writes");
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))
            .expect("wrapper chmod");
    }
    let roots =
        write_acp_held_config(&config_root, &wrapper.to_string_lossy());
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
    wait_for_sentinel(&state_root, &relay_socket);

    // `up` runs on its own thread: it blocks in the prime wait
    // while the wrapper is parked, exactly the gated shape.
    let up_socket = relay_socket.clone();
    let up_thread = std::thread::spawn(move || {
        request_relay(&up_socket, "party", "alpha", &RelayRequest::Up)
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    while !entered.exists() {
        assert!(
            Instant::now() < deadline,
            "adapter wrapper never entered launch"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Sequential sends while gated: 64 queue, the 65th is refused.
    let mut queued = 0usize;
    let mut overflow_at: Option<usize> = None;
    for index in 1..=80usize {
        match send_to_beta(&relay_socket, &format!("probe{index}")) {
            GatedSend::Queued => queued += 1,
            GatedSend::QueueFull => {
                overflow_at = Some(index);
                break;
            },
            GatedSend::Other(detail) => {
                panic!("send {index} neither queued nor queue-full: {detail}")
            },
        }
    }
    assert_eq!(
        overflow_at,
        Some(65),
        "the 65th gated send is refused past the 64 pending bound \
         (queued before it: {queued})"
    );
    assert_eq!(queued, 64, "exactly the pending bound queued");

    // Release: up completes hosted; the gated queue drains through
    // the stub agent and capacity returns.
    fs::write(&release, "").expect("release writes");
    let up_response = up_thread
        .join()
        .expect("up thread joins")
        .expect("up answers after release");
    assert!(
        matches!(
            &up_response,
            RelayResponse::BundleTransition { bundles, .. }
                if bundles.first().is_some_and(|b| b.outcome == "hosted")
        ),
        "up reports hosted after release: {up_response:?}"
    );
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        match send_to_beta(&relay_socket, "after-settlement") {
            GatedSend::Queued => break,
            GatedSend::QueueFull => {
                assert!(
                    Instant::now() < deadline,
                    "capacity never returned after settlement; \
                     inscriptions tail: {}",
                    {
                        let log = fs::read_to_string(
                            inscriptions_root.join("relay.log"),
                        )
                        .unwrap_or_default();
                        let tail: Vec<&str> = log
                            .lines()
                            .rev()
                            .filter(|line| {
                                line.contains("beta")
                                    || line.contains("supervisor")
                                    || line.contains("submit")
                                    || line.contains("receipt")
                            })
                            .take(10)
                            .collect();
                        tail.join(" | ")
                    }
                );
            },
            GatedSend::Other(detail) => {
                panic!(
                    "post-settlement send neither queued nor full: {detail}"
                )
            },
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Prompt-refusal cause carriage pin: a supervised ACP adapter
/// that exits immediately (`/bin/false`) refuses bind Lost; the
/// startup failure recorded through `up` carries that specific
/// code (not the generic deadline shape the slow tmux refusal
/// produces), and the held inscription is discharged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supervised_acp_bind_refusal_records_specific_cause() {
    if !tmux_available() {
        return;
    }
    let temporary = TempDir::new().expect("tempdir");
    let config_root = temporary.path().join("config");
    let roots = write_acp_held_config(&config_root, "/bin/false");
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
    wait_for_sentinel(&state_root, &relay_socket);

    let up_socket = relay_socket.clone();
    let up_thread = std::thread::spawn(move || {
        request_relay(&up_socket, "party", "alpha", &RelayRequest::Up)
    });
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
        if let Some(failure) = bundle
            .recent_startup_failures
            .iter()
            .find(|failure| failure.session_id == "beta")
        {
            assert_eq!(
                failure.code, "relay.adapter_lost",
                "the prompt bind refusal carries its specific cause: {failure:?}"
            );
            let beta_status = bundle
                .principals
                .iter()
                .find(|principal| principal.id == "beta@party")
                .and_then(|principal| principal.status.clone());
            assert_eq!(
                beta_status, None,
                "the failed attempt discharged the held inscription"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "beta's bind refusal never became the visible record; \
             inscriptions tail: {}",
            {
                let log =
                    fs::read_to_string(inscriptions_root.join("relay.log"))
                        .unwrap_or_default();
                let tail: Vec<&str> = log.lines().rev().take(12).collect();
                tail.join(" | ")
            }
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let _ = up_thread.join();
}
