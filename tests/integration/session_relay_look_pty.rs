//! Look against pty members: the unstarted-member stale answer (default
//! features) and, with the pty transport built in, a live pty session
//! returning real terminal snapshots through the registry-published
//! view.

use std::{
    fs,
    path::{Path, PathBuf},
};

use agentmux::{
    relay::{
        DeliveryConfiguration, DeliveryContext, LookFreshness,
        LookSnapshotPayload, RelayRequest, RelayResponse, handle_request,
    },
    runtime::paths::{BundleRuntimePaths, ensure_bundle_runtime_directory},
};
use tempfile::TempDir;

/// Bundle fixture with a single pty coder. The member never starts a
/// worker on its own: look does not spawn transports, so without a
/// prior delivery the registry holds no published view.
fn write_pty_bundle(root: &Path, bundle_name: &str, command: &str) -> PathBuf {
    let config_root = root.join("config");
    let bundles = config_root.join("bundles");
    fs::create_dir_all(&bundles).expect("create bundles directory");
    fs::write(
        config_root.join("coders.toml"),
        format!(
            r#"
format-version = 1

[[coders]]
id = "ptshell"

[coders.pty]
initial-command = {command:?}
resume-command = {command:?}
"#
        ),
    )
    .expect("write coders file");
    fs::write(
        config_root.join("policies.toml"),
        r#"
format-version = 1
default = "default"

[[policies]]
id = "default"

[policies.controls]
list = "home"
look = "self"
raww = "home"
send = "home"
"#,
    )
    .expect("write policies file");
    fs::write(
        bundles.join(format!("{bundle_name}.toml")),
        "\nformat-version = 1\n\n[[sessions]]\nid = \"alpha\"\nname = \"alpha\"\ndirectory = \"/tmp\"\ncoder = \"ptshell\"\n",
    )
    .expect("write bundle config");
    config_root
}

fn look_alpha(
    delivery: &std::sync::Arc<DeliveryContext>,
    config_roots: &agentmux::configuration::ConfigurationRoots,
    bundle_name: &str,
    runtime_directory: &Path,
    lines: Option<usize>,
    offset: Option<usize>,
) -> Result<RelayResponse, agentmux::relay::RelayError> {
    handle_request(
        delivery,
        RelayRequest::Look {
            requester_session: "alpha".to_string(),
            target_session: "alpha@pty-party".to_string(),
            lines,
            offset,
        },
        config_roots,
        bundle_name,
        runtime_directory,
    )
}

/// A pty member with no worker answers stale/unavailable — and names
/// the pty worker, not the ACP one. Runs without the pty feature:
/// no transport is ever built on this path.
#[test]
fn pty_look_unstarted_member_reports_stale_unavailable() {
    let delivery = std::sync::Arc::new(DeliveryContext::new(
        DeliveryConfiguration::default(),
    ));
    let temporary = TempDir::new().expect("temporary");
    let bundle_name = "pty-party";
    let config_root = write_pty_bundle(
        temporary.path(),
        bundle_name,
        "sh -c 'echo never-started; sleep 45'",
    );
    let config_roots = agentmux::configuration::ConfigurationRoots::single(
        config_root.clone(),
    );
    let paths = BundleRuntimePaths::resolve(temporary.path(), bundle_name)
        .expect("resolve paths");
    ensure_bundle_runtime_directory(&paths).expect("create runtime directory");

    let response = look_alpha(
        &delivery,
        &config_roots,
        bundle_name,
        &paths.runtime_directory,
        Some(20),
        None,
    )
    .expect("unstarted pty look answers stale, not error");
    let RelayResponse::Look {
        snapshot:
            LookSnapshotPayload::StructuredEntriesV1 {
                freshness,
                stale_reason_code,
                snapshot_entries,
                ..
            },
        ..
    } = response
    else {
        panic!("expected structured stale look response");
    };
    assert_eq!(freshness, LookFreshness::Stale);
    assert!(
        snapshot_entries.is_empty(),
        "unstarted pty carries no entries"
    );
    assert_eq!(
        stale_reason_code.as_deref(),
        Some("pty_worker_unavailable"),
        "the stale code names the pty worker, not the ACP one",
    );
}

/// A nonzero offset on an *unstarted* pty target is still a
/// validation refusal, not a stale snapshot: the offset policy is
/// enforced after authorization but before the view lookup, so an
/// unsupported request is never hidden behind unavailability.
#[test]
fn pty_look_rejects_nonzero_offset_before_any_view() {
    let delivery = std::sync::Arc::new(DeliveryContext::new(
        DeliveryConfiguration::default(),
    ));
    let temporary = TempDir::new().expect("temporary");
    let bundle_name = "pty-party";
    let config_root = write_pty_bundle(
        temporary.path(),
        bundle_name,
        "sh -c 'echo never-started; sleep 45'",
    );
    let config_roots =
        agentmux::configuration::ConfigurationRoots::single(config_root);
    let paths = BundleRuntimePaths::resolve(temporary.path(), bundle_name)
        .expect("resolve paths");
    ensure_bundle_runtime_directory(&paths).expect("create runtime directory");
    // No worker primed: the view lookup would answer stale, but
    // the offset check runs first.
    let error = look_alpha(
        &delivery,
        &config_roots,
        bundle_name,
        &paths.runtime_directory,
        Some(20),
        Some(3),
    )
    .expect_err("nonzero pty offset must refuse even unstarted");
    assert_eq!(error.code, "validation_offset_unsupported");
}

/// A nonzero offset on a pty look is a typed validation refusal,
/// mirroring the tmux arm: terminal tails have no replay-window
/// origin to skip from, so answering would return the wrong
/// window rather than failing loudly. Needs a live view (the
/// unstarted path answers stale before any view runs), so this
/// is pty-gated like the live snapshot test below.
#[cfg(feature = "pty")]
#[test]
fn pty_look_rejects_nonzero_offset() {
    let delivery = std::sync::Arc::new(DeliveryContext::new(
        DeliveryConfiguration::default(),
    ));
    let temporary = TempDir::new().expect("temporary");
    let bundle_name = "pty-party";
    let config_root = write_pty_bundle(
        temporary.path(),
        bundle_name,
        "sh -c 'echo never-started; sleep 45'",
    );
    let config_roots = agentmux::configuration::ConfigurationRoots::single(
        config_root.clone(),
    );
    let paths = BundleRuntimePaths::resolve(temporary.path(), bundle_name)
        .expect("resolve paths");
    ensure_bundle_runtime_directory(&paths).expect("create runtime directory");

    prime_pty_worker(&delivery, &config_roots, bundle_name, &paths);
    // The offset check lives in the view, past the stale
    // short-circuit: wait for the live view first.
    wait_for_live_look(
        &delivery,
        &config_roots,
        bundle_name,
        &paths,
        std::time::Duration::from_secs(30),
    );
    let error = look_alpha(
        &delivery,
        &config_roots,
        bundle_name,
        &paths.runtime_directory,
        Some(20),
        Some(2),
    )
    .expect_err("nonzero pty offset must refuse");
    assert_eq!(error.code, "validation_offset_unsupported");
}

/// Starts the pty worker for the fixture member by delivering a
/// no-op raww through the normal async path (first delivery
/// elects and builds the worker, which publishes its look view).
/// Test-only: production priming happens through real traffic.
#[cfg(feature = "pty")]
fn prime_pty_worker(
    delivery: &std::sync::Arc<DeliveryContext>,
    config_roots: &agentmux::configuration::ConfigurationRoots,
    bundle_name: &str,
    paths: &BundleRuntimePaths,
) {
    use agentmux::relay::RelayRequest;

    handle_request(
        delivery,
        RelayRequest::Raww {
            request_id: Some("req-pty-prime".to_string()),
            requester_session: "alpha".to_string(),
            target_session: "alpha@pty-party".to_string(),
            text: "prime\n".to_string(),
            no_enter: false,
            on_behalf_of: None,
        },
        config_roots,
        bundle_name,
        &paths.runtime_directory,
    )
    .expect("prime raww accepted for async delivery");
}

/// Polls look until the worker has published its view, i.e. the
/// answer stops being the unstarted-stale snapshot and becomes
/// live `Lines` (possibly still empty while the terminal renders).
/// Returns once live; panics only past the bound.
#[cfg(feature = "pty")]
fn wait_for_live_look(
    delivery: &std::sync::Arc<DeliveryContext>,
    config_roots: &agentmux::configuration::ConfigurationRoots,
    bundle_name: &str,
    paths: &BundleRuntimePaths,
    timeout: std::time::Duration,
) {
    use std::time::Instant;

    let started = Instant::now();
    loop {
        let response = look_alpha(
            delivery,
            config_roots,
            bundle_name,
            &paths.runtime_directory,
            Some(20),
            None,
        )
        .expect("pty look dispatches while waiting for the worker");
        if matches!(
            response,
            RelayResponse::Look {
                snapshot: LookSnapshotPayload::Lines { .. },
                ..
            }
        ) {
            return;
        }
        assert!(
            started.elapsed() < timeout,
            "pty worker never published its look view"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// A live pty session returns a real terminal snapshot through
/// the registry-published view: the marker printed by the shell
/// appears in `Lines`. Fails without the arm (no published
/// handle means no snapshot) and without the sync look path.
#[cfg(feature = "pty")]
#[test]
fn pty_look_live_session_returns_snapshot() {
    use std::time::{Duration, Instant};

    const MARKER: &str = "LOOK-LIVE-pty-marker-9f2c";
    let delivery = std::sync::Arc::new(DeliveryContext::new(
        DeliveryConfiguration::default(),
    ));
    let temporary = TempDir::new().expect("temporary");
    let bundle_name = "pty-party";
    let config_root = write_pty_bundle(
        temporary.path(),
        bundle_name,
        &format!("sh -c 'echo {MARKER}; sleep 45'"),
    );
    let config_roots =
        agentmux::configuration::ConfigurationRoots::single(config_root);
    let paths = BundleRuntimePaths::resolve(temporary.path(), bundle_name)
        .expect("resolve paths");
    ensure_bundle_runtime_directory(&paths).expect("create runtime directory");

    prime_pty_worker(&delivery, &config_roots, bundle_name, &paths);

    // The worker election, transport build, view publication, and
    // terminal render are all asynchronous; poll until the marker
    // arrives rather than asserting on any one of their clocks.
    let started = Instant::now();
    let timeout = Duration::from_secs(30);
    let snapshot_lines = loop {
        let response = look_alpha(
            &delivery,
            &config_roots,
            bundle_name,
            &paths.runtime_directory,
            Some(50),
            None,
        )
        .expect("pty look dispatches");
        // Stale structured answers mean the worker has not
        // published yet: keep polling. Only a live `Lines`
        // snapshot counts toward the marker.
        let RelayResponse::Look {
            snapshot: LookSnapshotPayload::Lines { snapshot_lines },
            ..
        } = response
        else {
            assert!(
                started.elapsed() < timeout,
                "worker never published; still stale"
            );
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        if snapshot_lines.iter().any(|line| line.contains(MARKER)) {
            break snapshot_lines;
        }
        assert!(
            started.elapsed() < timeout,
            "live pty never showed the marker; last snapshot: {snapshot_lines:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        snapshot_lines.iter().any(|line| line.contains(MARKER)),
        "live snapshot carries the marker: {snapshot_lines:?}"
    );
    // A zero offset is the default window and stays accepted.
    look_alpha(
        &delivery,
        &config_roots,
        bundle_name,
        &paths.runtime_directory,
        Some(20),
        Some(0),
    )
    .expect("zero pty offset stays accepted");
}
