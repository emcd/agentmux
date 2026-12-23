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
    spawn_relay_with_fake_tmux, spawn_relay_with_fake_tmux_and_env_and_args,
    tmux_available,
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
    // Corrected-schema ACP registration: mail payload format, the
    // cooperative (explicit no-sweep) deployment policy, declared
    // argument keys with template kinds, and the optional
    // native-session argument.
    fs::write(
        root.join("adapters.toml"),
        format!(
            "\nformat-version = 1\n\n[[adapters]]\nname = \"term-live\"\nexecutable = \"{adapter_exe}\"\nprotocol-major = 2\nargument-keys = [\"agent-command\", \"agent-cwd\", \"agent-session-id\"]\nrequired-argument-keys = [\"agent-command\", \"agent-cwd\"]\npayload-format = \"mail\"\npayload-sweep-required = false\noptional-arguments = [\"agent-session-id\"]\n\n[adapters.argument-templates]\nagent-command = \"command\"\nagent-cwd = \"scalar\"\nagent-session-id = \"scalar\"\n"
        ),
    )
    .expect("adapters.toml writes");
    let stub = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/adapter/agent-stub.py");
    fs::write(
        profiles.join("b.toml"),
        format!(
            "\nformat-version = 2\nadapter = \"term-live\"\n\n[arguments]\nagent-command = \"python3 {}\"\nagent-cwd = \"{{{{session-directory}}}}\"\nagent-session-id = \"{{{{coder-session-id}}}}\"\n",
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

pub(super) fn wait_for_sentinel(state_root: &Path, relay_socket: &Path) {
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

/// Payload-environment delivery pin (corrected-schema parity):
/// the member's merged environment reaches the adapter's payload
/// (here: the tmux pane's shell sees the marker the initial
/// command echoes), carried on the reserved channel — never as
/// adapter argv. A missing delivery leaves the marker file empty.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supervised_payload_environment_reaches_the_pane() {
    if !tmux_available() {
        return;
    }
    let temporary = TempDir::new().expect("tempdir");
    let config_root = temporary.path().join("config");
    let counter = temporary.path().join("initial-runs");
    let marker = temporary.path().join("env-marker");
    let roots = write_activation_config(
        &config_root,
        &counter,
        env!("CARGO_BIN_EXE_agentmux-adapter-tmux"),
        "tmux",
        true,
    );
    // Rewrite beta's profile: initial command also records the
    // payload marker it observes; the marker arrives only via
    // the merged profile environment layer.
    let counting = format!(
        "sh -c 'echo run >> {}; echo $PAYLOAD_MARKER >> {}; echo ${{AGENTMUX_PAYLOAD_ENV_JSON:-CHANNEL-ABSENT}} >> {}; exec cat'",
        counter.display(),
        marker.display(),
        marker.display()
    );
    fs::write(
        config_root.join("profiles/alpha-prof.toml"),
        format!(
            "\nformat-version = 2\nadapter = \"term-live\"\n\n[[environment]]\nname = \"PAYLOAD_MARKER\"\nvalue = \"payload-ok-123\"\n\n[arguments]\ninitial-command = \"{counting}\"\nresume-command = \"{counting}\"\ndirectory = \"{{{{session-directory}}}}\"\n"
        ),
    )
    .expect("profile with environment writes");
    let state_root = temporary.path().join("state");
    let inscriptions_root = temporary.path().join("inscriptions");
    let relay_socket = state_root.join("relay.sock");
    let _child = spawn_relay_with_fake_tmux(
        "party",
        &roots,
        &state_root,
        &inscriptions_root,
        &resolve_tmux(),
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
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        let seen = fs::read_to_string(&marker).unwrap_or_default();
        if seen.contains("payload-ok-123") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "payload environment never reached the pane (marker: {seen:?}, runs: {}); inscriptions tail: {}",
            counter_runs(&counter),
            {
                let log =
                    fs::read_to_string(inscriptions_root.join("relay.log"))
                        .unwrap_or_default();
                let tail: Vec<&str> = log.lines().rev().take(8).collect();
                tail.join(" | ")
            }
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let seen = fs::read_to_string(&marker).unwrap_or_default();
    assert!(
        seen.contains("CHANNEL-ABSENT"),
        "the reserved channel variable never reaches the pane: {seen:?}"
    );
    assert_eq!(counter_runs(&counter), 1, "exactly one adapter seed");
}

/// Race pin (Tier-1 finding 2): a send winning the election race
/// for a not-yet-elected supervised member must NOT lazily elect
/// an unbounded worker. With beta's gated launch parking startup
/// before gamma's election runs, sends to gamma refuse typed
/// (`runtime_adapter_worker_unavailable`) — never queued past
/// the bound — and gamma's adapter never even enters launch
/// until startup reaches it after release.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supervised_send_before_election_refuses_not_unbounded_queues() {
    if !tmux_available() {
        return;
    }
    let temporary = TempDir::new().expect("tempdir");
    let config_root = temporary.path().join("config");
    let bundles = config_root.join("bundles");
    let profiles = config_root.join("profiles");
    fs::create_dir_all(&bundles).expect("bundles dir");
    fs::create_dir_all(&profiles).expect("profiles dir");
    let release = temporary.path().join("release");
    let real_adapter = env!("CARGO_BIN_EXE_agentmux-adapter-acp");
    let make_wrapper = |name: &str| {
        let entered = temporary.path().join(format!("entered-{name}"));
        let wrapper = temporary.path().join(format!("wrap-{name}.sh"));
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
        (wrapper, entered)
    };
    let (wrap_beta, entered_beta) = make_wrapper("beta");
    let (wrap_gamma, entered_gamma) = make_wrapper("gamma");
    let registration = |name: &str, exe: &std::path::Path| {
        format!(
            "\n[[adapters]]\nname = \"{name}\"\nexecutable = \"{}\"\nprotocol-major = 2\nargument-keys = [\"agent-command\", \"agent-cwd\"]\nrequired-argument-keys = [\"agent-command\", \"agent-cwd\"]\npayload-format = \"mail\"\npayload-sweep-required = false\n\n[adapters.argument-templates]\nagent-command = \"command\"\nagent-cwd = \"scalar\"\n",
            exe.display()
        )
    };
    fs::write(
        config_root.join("adapters.toml"),
        format!(
            "format-version = 1\n{}\n{}",
            registration("term-beta", &wrap_beta),
            registration("term-gamma", &wrap_gamma)
        ),
    )
    .expect("adapters writes");
    let stub = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/adapter/agent-stub.py");
    for (file, registration_name) in
        [("b.toml", "term-beta"), ("g.toml", "term-gamma")]
    {
        fs::write(
            profiles.join(file),
            format!(
                "\nformat-version = 2\nadapter = \"{registration_name}\"\n\n[arguments]\nagent-command = \"python3 {}\"\nagent-cwd = \"{{{{session-directory}}}}\"\n",
                stub.display()
            ),
        )
        .expect("profile writes");
    }
    fs::write(
        config_root.join("coders.toml"),
        "\nformat-version = 1\n\n[[coders]]\nid = \"default\"\n\n[coders.tmux]\ninitial-command = \"sh -lc 'exec sleep 45'\"\nresume-command = \"sh -lc 'exec sleep 45'\"\n",
    )
    .expect("coders writes");
    fs::write(
        config_root.join("policies.toml"),
        "\nformat-version = 1\ndefault = \"default\"\n\n[[policies]]\nid = \"default\"\n\n[policies.controls]\nlist = \"home\"\nlook = \"home\"\nraww = \"home\"\nsend = \"home\"\nupdown = \"home\"\n",
    )
    .expect("policies writes");
    fs::write(config_root.join("users.toml"), "").expect("users writes");
    fs::write(
        bundles.join("party.toml"),
        format!(
            "\nformat-version = 1\nautostart = false\n\n[[sessions]]\nid = \"alpha\"\ndirectory = \"{dir}\"\ncoder = \"default\"\npolicy = \"default\"\n\n[[sessions]]\nid = \"beta\"\ndirectory = \"{dir}\"\nprofile = \"b\"\npolicy = \"default\"\n\n[[sessions]]\nid = \"gamma\"\ndirectory = \"{dir}\"\nprofile = \"g\"\npolicy = \"default\"\n",
            dir = config_root.display()
        ),
    )
    .expect("bundle writes");
    let roots = agentmux::configuration::ConfigurationRoots::single(
        config_root.clone(),
    );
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
    let deadline = Instant::now() + Duration::from_secs(20);
    while !entered_beta.exists() {
        assert!(
            Instant::now() < deadline,
            "beta wrapper never entered launch"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Sends to gamma while beta's launch parks startup: every one
    // refuses typed; none queues; gamma's adapter never enters.
    let mut first_code: Option<String> = None;
    for index in 1..=66usize {
        let response = request_relay(
            &relay_socket,
            "party",
            "alpha",
            &RelayRequest::Send {
                request_id: Some(format!("race-{index}")),
                requester_session: "alpha".to_string(),
                message: format!("race{index}"),
                targets: vec!["gamma@party".to_string()],
                broadcast: false,
                on_behalf_of: None,
            },
        )
        .expect("send answers");
        match &response {
            RelayResponse::Error { error } => {
                if first_code.is_none() {
                    first_code = Some(error.code.clone());
                }
            },
            RelayResponse::Send { results, .. } => {
                panic!(
                    "send {index} to unelected gamma must refuse, got queued/other: {results:?}"
                );
            },
            other => panic!("unexpected send response: {other:?}"),
        }
    }
    assert_eq!(
        first_code.as_deref(),
        Some("runtime_adapter_worker_unavailable"),
        "pre-election sends refuse typed adapter-unavailable"
    );
    assert!(
        !entered_gamma.exists(),
        "gamma's adapter never entered launch during the gated race"
    );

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
    assert!(entered_gamma.exists(), "gamma elected after release");

    // Post-election sends queue normally through the bounded path.
    let response = request_relay(
        &relay_socket,
        "party",
        "alpha",
        &RelayRequest::Send {
            request_id: Some("race-after".to_string()),
            requester_session: "alpha".to_string(),
            message: "after-election".to_string(),
            targets: vec!["gamma@party".to_string()],
            broadcast: false,
            on_behalf_of: None,
        },
    )
    .expect("post-election send answers");
    assert!(
        matches!(
            &response,
            RelayResponse::Send { results, .. }
                if matches!(results.first().map(|r| &r.outcome), Some(agentmux::protocol::SendOutcome::Queued))
        ),
        "post-election send queues: {response:?}"
    );
}
