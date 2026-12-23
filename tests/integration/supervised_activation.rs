//! Live activation e2e (supervised-delivery task 5.1): a
//! profile-registered terminal target is served through its
//! live adapter over the supervisor pipe — adapter-parented
//! initial-command execution, the sent marker visible through
//! wire look, and no shadow in-process execution beside it.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use agentmux::configuration::ConfigurationRoots;
use agentmux::relay::{
    LookSnapshotPayload, RelayRequest, RelayResponse, request_relay,
};
use tempfile::TempDir;

use crate::support::relay_delivery::{
    spawn_relay_with_fake_tmux, spawn_relay_with_fake_tmux_and_env,
    tmux_available, tmux_command,
};

pub(crate) fn resolve_tmux() -> PathBuf {
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("tmux");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("tmux")
}

pub(crate) fn write_activation_config(
    root: &Path,
    counter: &Path,
    adapter_exe: &str,
    kind: &str,
    registered: bool,
) -> ConfigurationRoots {
    let bundles = root.join("bundles");
    let profiles = root.join("profiles");
    fs::create_dir_all(&bundles).expect("bundles dir");
    fs::create_dir_all(&profiles).expect("profiles dir");
    // Corrected-schema registration: the adapter declares its
    // argument keys, template kinds, fresh/resume conditional,
    // and payload-format contract; the terminal kinds carry the
    // fail-closed sweep default (absent = may-daemonize).
    let argument_keys = match kind {
        "pty" => {
            r#"["initial-command", "resume-command", "directory", "term-protocol", "cols", "rows"]"#
        },
        _ => r#"["initial-command", "resume-command", "directory"]"#,
    };
    fs::write(
        root.join("adapters.toml"),
        format!(
            r#"
format-version = 1

[[adapters]]
name = "term-live"
executable = "{adapter_exe}"
protocol-major = 2
argument-keys = {argument_keys}
required-argument-keys = ["initial-command"]
payload-format = "paste-text"

[adapters.argument-templates]
initial-command = "command"
resume-command = "command"
directory = "scalar"

[[adapters.conditional-arguments]]
destination = "initial-command"
fresh = "initial-command"
resume = "resume-command"
"#
        ),
    )
    .expect("adapters.toml writes");
    let counting =
        format!("sh -c 'echo run >> {}; exec cat'", counter.display());
    if registered {
        fs::write(
            profiles.join("alpha-prof.toml"),
            format!(
                "\nformat-version = 2\nadapter = \"term-live\"\n\n[arguments]\ninitial-command = \"{counting}\"\nresume-command = \"{counting}\"\ndirectory = \"{{{{session-directory}}}}\"\n"
            ),
        )
        .expect("profile writes");
    }
    let legacy_coder = if registered {
        String::new()
    } else {
        format!(
            "\n[[coders]]\nid = \"alpha-prof\"\n\n[coders.tmux]\ninitial-command = \"{counting}\"\nresume-command = \"{counting}\"\n"
        )
    };
    fs::write(
        root.join("coders.toml"),
        format!(
            r#"
format-version = 1

[[coders]]
id = "default"

[coders.tmux]
initial-command = "sh -lc 'exec sleep 45'"
resume-command = "sh -lc 'exec sleep 45'"
{legacy_coder}"#
        ),
    )
    .expect("coders.toml writes");
    fs::write(
        root.join("policies.toml"),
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
"#,
    )
    .expect("policies.toml writes");
    fs::write(root.join("users.toml"), "").expect("users.toml writes");
    let beta_ref = if registered {
        r#"profile = "alpha-prof""#
    } else {
        r#"coder = "alpha-prof""#
    };
    fs::write(
        bundles.join("party.toml"),
        format!(
            r#"
format-version = 1
autostart = true

[[sessions]]
id = "alpha"
directory = "{dir}"
coder = "default"
policy = "default"

[[sessions]]
id = "beta"
directory = "{dir}"
{beta_ref}
policy = "default"
"#,
            dir = root.display()
        ),
    )
    .expect("bundle writes");
    ConfigurationRoots::single(root.to_path_buf())
}

pub(crate) fn counter_runs(counter: &Path) -> usize {
    fs::read_to_string(counter)
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

async fn run_activation_scenario(adapter_exe: &str, kind: &str) {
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
        kind,
        true,
    );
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
    // Longer than the shared helper's 5s bound: pty bring-up
    // legitimately spends seconds in its readiness poll.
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

    let send_response = request_relay(
        &relay_socket,
        "party",
        "alpha",
        &RelayRequest::Send {
            request_id: Some("req-activation".to_string()),
            requester_session: "alpha".to_string(),
            message: "activation-marker-123".to_string(),
            targets: vec!["beta@party".to_string()],
            broadcast: false,
            on_behalf_of: None,
        },
    )
    .expect("relay answers the send request");
    let RelayResponse::Send { results, .. } = send_response else {
        panic!("expected a send response, got {send_response:?}");
    };
    assert_eq!(results.len(), 1, "one target result: {results:?}");
    assert!(
        matches!(results[0].outcome, agentmux::protocol::SendOutcome::Queued),
        "send admitted to the wire worker: {results:?}"
    );

    // The adapter seeds its pane at bind: wait for the counting
    // initial command, then poll wire look until the submitted
    // marker is visible in the adapter's pane.
    let deadline = Instant::now() + Duration::from_secs(25);
    let mut marker_seen = false;
    while Instant::now() < deadline {
        if counter_runs(&counter) >= 1 {
            let look_response = request_relay(
                &relay_socket,
                "party",
                "alpha",
                &RelayRequest::Look {
                    requester_session: "alpha".to_string(),
                    target_session: "beta@party".to_string(),
                    lines: Some(50),
                    offset: None,
                },
            )
            .expect("look answers");
            if let RelayResponse::Look {
                snapshot: LookSnapshotPayload::Lines { snapshot_lines },
                ..
            } = look_response
                && snapshot_lines
                    .iter()
                    .any(|line| line.contains("activation-marker-123"))
            {
                marker_seen = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        marker_seen,
        "sent marker visible through wire look (initial runs: {}); inscriptions tail: {}",
        counter_runs(&counter),
        {
            let log = fs::read_to_string(inscriptions_root.join("relay.log"))
                .unwrap_or_default();
            let tail: Vec<&str> = log
                .lines()
                .rev()
                .filter(|line| {
                    line.contains("beta")
                        || line.contains("supervisor")
                        || line.contains("submit")
                        || line.contains("generation")
                })
                .take(10)
                .collect();
            tail.join(" | ")
        }
    );

    // Exactly one adapter-parented seed across reconcile +
    // first send, and no legacy session for beta on the relay's
    // own tmux socket: supervised bring-up must not create the
    // in-process custody pane beside the wire election (the
    // dual-owner shape Tier-1 executed). Stability after
    // delivery is asserted supplementally below.
    let runs_at_marker = counter_runs(&counter);
    assert_eq!(
        runs_at_marker, 1,
        "exactly one adapter-parented initial-command execution"
    );
    let legacy_socket = state_root.join("bundles/party/tmux.sock");
    if legacy_socket.exists() {
        let listed = tmux_command(&legacy_socket, &["list-sessions"]);
        if listed.status.success() {
            let sessions = String::from_utf8_lossy(&listed.stdout);
            assert!(
                !sessions.lines().any(|line| line.trim() == "beta"),
                "no beta session on the legacy relay tmux socket: {sessions}"
            );
        }
    }
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(
        counter_runs(&counter),
        runs_at_marker,
        "no new payload execution after wire delivery (no shadow spawn)"
    );

    // Profile-change custody (Tier-1 executed transition): drop
    // the adapter registration from beta's profile and touch the
    // bundle file so the watcher reloads. Under the corrected
    // schema an adapter-less profile refuses at load and the
    // reload leaves the bundle unloaded — no legacy creation
    // path exists for a profile member in any case: no beta
    // session ever appears on the relay tmux socket and the
    // counting initial command never runs again.
    let counting =
        format!("sh -c 'echo run >> {}; exec cat'", counter.display());
    fs::write(
        config_root.join("profiles/alpha-prof.toml"),
        format!(
            "\nformat-version = 2\n\n[arguments]\ninitial-command = \"{counting}\"\nresume-command = \"{counting}\"\ndirectory = \"{{{{session-directory}}}}\"\n"
        ),
    )
    .expect("adapter-less profile writes");
    let bundle_path = config_root.join("bundles/party.toml");
    let mut bundle_text =
        fs::read_to_string(&bundle_path).expect("bundle reads");
    // A comment-only content change: the watcher dedupes
    // byte-identical rewrites, so the reload needs a real diff.
    bundle_text.push_str("\n# profile-change reload trigger\n");
    fs::write(&bundle_path, bundle_text).expect("bundle touch writes");

    let legacy_socket = state_root.join("bundles/party/tmux.sock");
    let assert_no_legacy_beta = |socket: &Path| {
        if socket.exists() {
            let listed = tmux_command(socket, &["list-sessions"]);
            if listed.status.success() {
                let sessions = String::from_utf8_lossy(&listed.stdout);
                assert!(
                    !sessions.lines().any(|line| line.trim() == "beta"),
                    "no beta session on the legacy relay tmux socket: {sessions}"
                );
            }
        }
    };
    // Poll until the watcher-driven restart lands (second
    // startup inscription), asserting the invariants throughout.
    let reload_deadline = Instant::now() + Duration::from_secs(20);
    loop {
        assert_no_legacy_beta(&legacy_socket);
        assert_eq!(
            counter_runs(&counter),
            1,
            "profile change must not seed a legacy payload"
        );
        let log = fs::read_to_string(inscriptions_root.join("relay.log"))
            .unwrap_or_default();
        if log.matches("\"event\":\"relay.bundle.reloaded\"").count() >= 1
            || log
                .matches("\"event\":\"relay.bundle.load_failed\"")
                .count()
                >= 1
        {
            break;
        }
        assert!(
            Instant::now() < reload_deadline,
            "bundle reload after profile edit never landed;              inscriptions tail: {}",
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
    assert_no_legacy_beta(&legacy_socket);
    assert_eq!(
        counter_runs(&counter),
        1,
        "still exactly one seed after reconcile"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supervised_tmux_target_delivers_over_the_wire() {
    run_activation_scenario(
        env!("CARGO_BIN_EXE_agentmux-adapter-tmux"),
        "tmux",
    )
    .await;
}

#[cfg(feature = "pty")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supervised_pty_target_delivers_over_the_wire() {
    run_activation_scenario(env!("CARGO_BIN_EXE_agentmux-adapter-pty"), "pty")
        .await;
}

/// Started-but-not-bound transition (Tier-1 executed control):
/// the adapter launch is in flight (wrapper entered, real
/// adapter not yet exec'd) when the profile loses its
/// registration and the bundle reloads. The ownership claim
/// reserved before spawn must block legacy creation across the
/// whole window; after release the bind completes on the
/// adapter pane only — exactly one seed, no legacy pane.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supervised_tmux_starting_transition_never_dual_owns() {
    if !tmux_available() {
        return;
    }
    let temporary = TempDir::new().expect("tempdir");
    let config_root = temporary.path().join("config");
    let counter = temporary.path().join("initial-runs");
    let started = temporary.path().join("adapter-started");
    let release = temporary.path().join("adapter-release");
    let real_adapter = env!("CARGO_BIN_EXE_agentmux-adapter-tmux");
    let wrapper = temporary.path().join("wrapper-adapter.sh");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\ntouch \"{}\"\nwhile [ ! -f \"{}\" ]; do sleep 0.1; done\nexec {} \"$@\"\n",
            started.display(),
            release.display(),
            real_adapter
        ),
    )
    .expect("wrapper writes");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))
            .expect("wrapper chmod");
    }
    let state_root = temporary.path().join("state");
    let inscriptions_root = temporary.path().join("inscriptions");
    let roots = write_activation_config(
        &config_root,
        &counter,
        &wrapper.to_string_lossy(),
        "tmux",
        true,
    );
    let _relay_socket = state_root.join("relay.sock");
    let _child = spawn_relay_with_fake_tmux_and_env(
        "party",
        &roots,
        &state_root,
        &inscriptions_root,
        &resolve_tmux(),
        &[
            (
                "AGENTMUX_TEST_STARTED",
                started.to_str().expect("started path utf8"),
            ),
            (
                "AGENTMUX_TEST_RELEASE",
                release.to_str().expect("release path utf8"),
            ),
        ],
    );
    // Eager staging (restaged for host-time election): the
    // bundle host's own eager bring-up elects beta's worker and
    // launches the wrapper, which holds before exec — the
    // supervised spawn is in flight (ownership claim reserved)
    // but nothing is bound yet, and the startup prime wait is
    // parked on this attempt. No send is involved: under eager
    // startup the launch in flight at host time is the window
    // this control pins, exactly as the first-send election was
    // under the superseded lazy shape.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !started.exists() {
        assert!(
            Instant::now() < deadline,
            "adapter wrapper never entered launch"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let legacy_socket = state_root.join("bundles/party/tmux.sock");
    let assert_no_legacy_beta = |socket: &Path| {
        if socket.exists() {
            let listed = tmux_command(socket, &["list-sessions"]);
            if listed.status.success() {
                let sessions = String::from_utf8_lossy(&listed.stdout);
                assert!(
                    !sessions.lines().any(|line| line.trim() == "beta"),
                    "no beta session on the legacy relay tmux socket: {sessions}"
                );
            }
        }
    };

    // Remove only the registration and touch the bundle: the
    // reload racing the in-flight launch must not create a
    // second payload (the corrected schema refuses the
    // adapter-less profile at load besides).
    let counting =
        format!("sh -c 'echo run >> {}; exec cat'", counter.display());
    fs::write(
        config_root.join("profiles/alpha-prof.toml"),
        format!(
            "\nformat-version = 2\n\n[arguments]\ninitial-command = \"{counting}\"\nresume-command = \"{counting}\"\ndirectory = \"{{{{session-directory}}}}\"\n"
        ),
    )
    .expect("adapter-less profile writes");
    let bundle_path = config_root.join("bundles/party.toml");
    let mut bundle_text =
        fs::read_to_string(&bundle_path).expect("bundle reads");
    bundle_text.push_str("\n# starting-transition reload trigger\n");
    fs::write(&bundle_path, bundle_text).expect("bundle touch writes");

    let window_end = Instant::now() + Duration::from_secs(6);
    while Instant::now() < window_end {
        assert_no_legacy_beta(&legacy_socket);
        assert_eq!(
            counter_runs(&counter),
            0,
            "no payload seeded while launch is held"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // Release the wrapper: the in-flight launch completes its
    // bind (or is torn down by the reload — either way exactly
    // one adapter-side seed may ever run, and the legacy socket
    // must never gain beta). The invariant pinned here is
    // ownership, not delivery: one seed, no legacy pane.
    fs::write(&release, "").expect("release writes");
    let deadline = Instant::now() + Duration::from_secs(25);
    while counter_runs(&counter) == 0 {
        assert_no_legacy_beta(&legacy_socket);
        assert!(
            Instant::now() < deadline,
            "released adapter never seeded its pane"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(
        counter_runs(&counter),
        1,
        "exactly one adapter-parented seed across the starting transition"
    );
    assert_no_legacy_beta(&legacy_socket);
}

async fn wait_relay_ready(state_root: &Path, socket: &Path) {
    let sentinel = state_root.join("relay.ready");
    let deadline = Instant::now() + Duration::from_secs(25);
    while !(sentinel.exists() && socket.exists()) {
        assert!(
            Instant::now() < deadline,
            "relay ready sentinel never appeared"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Clean-refusal pin: a legacy creation refused BEFORE any
/// spawn (wrapper exits before exec) must release its ownership
/// attempt — no phantom owner may strand the target. Correcting
/// the profile to registered then elects the supervised path
/// successfully in the same relay lifetime, with no legacy
/// session ever created.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_clean_refusal_then_registered_election() {
    if !tmux_available() {
        return;
    }
    let temporary = TempDir::new().expect("tempdir");
    let config_root = temporary.path().join("config");
    let counter = temporary.path().join("initial-runs");
    let refusing = temporary.path().join("refusing-tmux.sh");
    // Refuse only beta's creation (before spawn); every other
    // tmux invocation execs the real binary so alpha's legacy
    // session still brings the bundle up hosted.
    fs::write(
        &refusing,
        format!(
            "#!/bin/sh\ncase \"$*\" in *new-session*beta*) echo 'refused before spawn' >&2; exit 1;; *) exec {} \"$@\";; esac\n",
            resolve_tmux().display()
        ),
    )
    .expect("refusing wrapper writes");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&refusing, fs::Permissions::from_mode(0o755))
            .expect("refusing wrapper chmod");
    }
    let real_adapter = env!("CARGO_BIN_EXE_agentmux-adapter-tmux");
    let roots = write_activation_config(
        &config_root,
        &counter,
        real_adapter,
        "tmux",
        false,
    );
    let state_root = temporary.path().join("state");
    let inscriptions_root = temporary.path().join("inscriptions");
    let relay_socket = state_root.join("relay.sock");
    let _child = spawn_relay_with_fake_tmux(
        "party",
        &roots,
        &state_root,
        &inscriptions_root,
        &refusing,
    );
    wait_relay_ready(&state_root, &relay_socket).await;

    // Phase 1 settle: the refusal happened (startup failure
    // inscribed) and no beta session exists anywhere.
    let legacy_socket = state_root.join("bundles/party/tmux.sock");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let log = fs::read_to_string(inscriptions_root.join("relay.log"))
            .unwrap_or_default();
        if log.contains("runtime_startup_failed") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "legacy refusal never inscribed; tail: {}",
            log.lines().rev().take(3).collect::<Vec<_>>().join(" | ")
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(counter_runs(&counter), 0, "no payload seeded yet");

    // Phase 2: register the adapter (real tmux binary now
    // reachable — the refusing wrapper only stood in for the
    // relay's tmux command, but the adapter spawns its private
    // server through the same env point, so point the relay's
    // tmux command back at a working binary by restarting...
    // no: the claim released on proven refusal is the point —
    // a corrected profile elects supervised with the SAME
    // relay process once the tmux command works again. The
    // wrapper is replaced in place by a shim that execs real
    // tmux, so no relay restart is involved.
    let shim =
        format!("#!/bin/sh\nexec {} \"$@\"\n", resolve_tmux().display());
    fs::write(&refusing, shim).expect("shim writes");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&refusing, fs::Permissions::from_mode(0o755))
            .expect("shim chmod");
    }
    let counting =
        format!("sh -c 'echo run >> {}; exec cat'", counter.display());
    fs::write(
        config_root.join("profiles/alpha-prof.toml"),
        format!(
            "\nformat-version = 2\nadapter = \"term-live\"\n\n[arguments]\ninitial-command = \"{counting}\"\nresume-command = \"{counting}\"\ndirectory = \"{{{{session-directory}}}}\"\n"
        ),
    )
    .expect("registered profile writes");
    // The legacy alpha-prof coder entry leaves coders.toml (dual
    // definition would refuse) and beta switches coder= -> profile=.
    fs::write(
        config_root.join("coders.toml"),
        r#"
format-version = 1

[[coders]]
id = "default"

[coders.tmux]
initial-command = "sh -lc 'exec sleep 45'"
resume-command = "sh -lc 'exec sleep 45'"
"#,
    )
    .expect("coders.toml without alpha-prof writes");
    let bundle_path = config_root.join("bundles/party.toml");
    let mut bundle_text =
        fs::read_to_string(&bundle_path).expect("bundle reads");
    bundle_text = bundle_text
        .replace("coder = \"alpha-prof\"", "profile = \"alpha-prof\"");
    bundle_text.push_str("\n# corrected-profile reload trigger\n");
    fs::write(&bundle_path, bundle_text).expect("bundle touch writes");
    // Wait for the reload to land before sending: sending into
    // the teardown window would race the bundle restart rather
    // than pin the claim release.
    let reload_deadline = Instant::now() + Duration::from_secs(25);
    loop {
        let log = fs::read_to_string(inscriptions_root.join("relay.log"))
            .unwrap_or_default();
        if log.matches("\"event\":\"relay.bundle.reloaded\"").count() >= 1 {
            break;
        }
        assert!(
            Instant::now() < reload_deadline,
            "bundle reload after corrected profile never landed"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // Send: election must claim supervised ownership (the
    // released legacy attempt must not block it) and deliver
    // through the adapter pane.
    let send_response = request_relay(
        &relay_socket,
        "party",
        "alpha",
        &RelayRequest::Send {
            request_id: Some("req-after-refusal".to_string()),
            requester_session: "alpha".to_string(),
            message: "activation-marker-123".to_string(),
            targets: vec!["beta@party".to_string()],
            broadcast: false,
            on_behalf_of: None,
        },
    )
    .expect("relay answers the send request");
    let RelayResponse::Send { results, .. } = send_response else {
        panic!("expected a send response, got {send_response:?}");
    };
    assert!(
        matches!(results[0].outcome, agentmux::protocol::SendOutcome::Queued),
        "send admitted after corrected profile: {results:?}"
    );

    let deadline = Instant::now() + Duration::from_secs(25);
    let mut marker_seen = false;
    while Instant::now() < deadline {
        if counter_runs(&counter) >= 1
            && let Ok(look_response) = request_relay(
                &relay_socket,
                "party",
                "alpha",
                &RelayRequest::Look {
                    requester_session: "alpha".to_string(),
                    target_session: "beta@party".to_string(),
                    lines: Some(50),
                    offset: None,
                },
            )
            && let RelayResponse::Look {
                snapshot: LookSnapshotPayload::Lines { snapshot_lines },
                ..
            } = look_response
            && snapshot_lines
                .iter()
                .any(|line| line.contains("activation-marker-123"))
        {
            marker_seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        marker_seen,
        "corrected profile elects supervised and delivers (runs: {})",
        counter_runs(&counter)
    );
    assert_eq!(counter_runs(&counter), 1, "exactly one adapter seed");
    if legacy_socket.exists() {
        let listed = tmux_command(&legacy_socket, &["list-sessions"]);
        if listed.status.success() {
            let sessions = String::from_utf8_lossy(&listed.stdout);
            assert!(
                !sessions.lines().any(|line| line.trim() == "beta"),
                "no beta session on the legacy relay tmux socket: {sessions}"
            );
        }
    }
}

/// Eager startup pin (operator directive 2026-12-22, restoring
/// host-time bring-up): a supervised member's adapter process is
/// launched and serving BY BUNDLE HOST, before any send — the
/// adapter-seeded initial command has run and `list` reports the
/// member ready — and a repeated `up` before any send keeps the
/// same single owner (no second seed, still ready). Under the
/// superseded lazy election the counter would stay at zero until
/// the first send and `list` would show the member neither ready
/// nor failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supervised_member_is_serving_at_host_before_any_send() {
    if !tmux_available() {
        return;
    }
    let temporary = TempDir::new().expect("tempdir");
    let config_root = temporary.path().join("config");
    let counter = temporary.path().join("initial-runs");
    let roots = write_activation_config(
        &config_root,
        &counter,
        env!("CARGO_BIN_EXE_agentmux-adapter-tmux"),
        "tmux",
        true,
    );
    // This scenario also drives a repeated `up`, which the shared
    // fixture policy does not authorize: add the updown control.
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
            .expect("beta is listed at host time, never silently absent")
    };

    // Before ANY send: poll `list` until beta reports ready. The
    // lazy shape could never satisfy this — its first election
    // waited for a send that this test has not issued.
    let deadline = Instant::now() + Duration::from_secs(25);
    let mut beta = list_beta(&relay_socket);
    while !beta.ready {
        assert!(
            Instant::now() < deadline,
            "beta never became ready at host time before any send \
             (status: {:?}); inscriptions tail: {}",
            beta.status,
            {
                let log =
                    fs::read_to_string(inscriptions_root.join("relay.log"))
                        .unwrap_or_default();
                let tail: Vec<&str> = log.lines().rev().take(12).collect();
                tail.join(" | ")
            }
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        beta = list_beta(&relay_socket);
    }
    assert_eq!(
        beta.status, None,
        "a serving supervised member carries no deferred status"
    );
    assert!(
        counter_runs(&counter) >= 1,
        "the adapter seeded its pane at host time, before any send"
    );

    // Repeated `up` before any send: the same single owner keeps
    // serving — no second adapter seed, still ready in `list`.
    let up_response =
        request_relay(&relay_socket, "party", "alpha", &RelayRequest::Up)
            .expect("up answers");
    assert!(
        matches!(up_response, RelayResponse::BundleTransition { .. }),
        "up returns a bundle transition, got {up_response:?}"
    );
    let beta = list_beta(&relay_socket);
    assert!(beta.ready, "beta still ready after a repeated up");
    assert_eq!(
        counter_runs(&counter),
        1,
        "exactly one adapter-parented seed across host + repeated up"
    );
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
        "sh -c 'echo run >> {}; echo $PAYLOAD_MARKER >> {}; exec cat'",
        counter.display(),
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
    assert_eq!(counter_runs(&counter), 1, "exactly one adapter seed");
}
