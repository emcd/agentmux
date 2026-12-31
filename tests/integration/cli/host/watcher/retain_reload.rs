use std::{
    fs,
    process::{Command, Stdio},
};

use serde_json::Value;
use tempfile::TempDir;

use super::super::*;
use super::hello_keepalive::*;
use super::inscriptions::*;
use crate::support::permissions::{
    deny_directory_access, report_permission_fixture_skip,
};

// A layer that becomes unreadable at runtime holds the last successful
// reconciliation rather than tearing the catalog down. Enumeration is ground
// truth for the unload pass, so a layer that cannot be enumerated reads as every
// bundle in it having been deleted — the relay would evict live sessions and
// unload a running bundle over a permission bit, and the only trace would be an
// ordinary unload. Retention is what makes the difference observable: the bundle
// stays connectable and the suppression is inscribed.
#[test]
fn host_relay_watcher_retains_the_catalog_when_a_layer_becomes_unreadable() {
    let temporary = TempDir::new().expect("temporary");
    let config_root = temporary.path().join("config");
    let state_root = temporary.path().join("state");
    let inscriptions_root = temporary.path().join("inscriptions");
    fs::create_dir_all(&config_root).expect("create config root");
    fs::create_dir_all(&state_root).expect("create state root");
    fs::create_dir_all(&inscriptions_root).expect("create inscriptions root");
    write_bundle_configuration_with_options(
        &config_root,
        "alpha",
        Some(&["dev"]),
        &["a"],
        Some(true),
    );
    let fake_tmux = temporary.path().join("fake-tmux.sh");
    write_fake_tmux_script(&fake_tmux);

    let child = process::RelayChildGuard::new(
        Command::new(env!("CARGO_BIN_EXE_agentmux"))
            .args([
                "host",
                "relay",
                "--configuration-directory",
                &config_root.to_string_lossy(),
                "--state-directory",
                &state_root.to_string_lossy(),
                "--inscriptions-directory",
                &inscriptions_root.to_string_lossy(),
            ])
            .env("AGENTMUX_TMUX_COMMAND", &fake_tmux)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn agentmux host relay"),
    );
    wait_for_relay_ready(&state_root, "alpha");
    assert_bundle_watch_started(&inscriptions_root);

    // Denying access to the watched bundles directory is itself a filesystem
    // event, so it drives the reconcile pass under test rather than merely
    // arranging the state for one.
    let bundles = config_root.join("bundles");
    let Some(restore) = deny_directory_access(&bundles) else {
        report_permission_fixture_skip(
            "host_relay_watcher_retains_the_catalog_when_a_layer_becomes_unreadable",
        );
        shutdown_relay_if_present(&state_root, "alpha");
        let _ = child.wait_with_output(process::HARNESS_CHILD_WAIT_DEFAULT);
        return;
    };

    let suppressed = poll_inscription_event_kind(
        &inscriptions_root,
        "relay.bundle.reconcile_suppressed_unreadable_layer",
    );
    // Admission reads the bundle file, which lives inside the directory just
    // denied, so this connection cannot be admitted either way. Its *error code*
    // is what separates the two worlds: a retained catalog still knows the
    // bundle and fails on the layer it cannot read, while a torn-down one would
    // have forgotten it and answered `validation_unknown_bundle` — the same
    // answer it gives for a bundle the operator deleted.
    let during =
        relay_hello_first_frame(&state_root, "a@alpha", "socket-trust");
    // Restored before shutdown so the relay's own teardown is not fighting a
    // directory it cannot traverse.
    drop(restore);
    // Readable again, and serving without an intervening reload: the runtime
    // that answers here is the one that was running before the layer went dark.
    let after = poll_hello_first_frame(
        &state_root,
        "a@alpha",
        "socket-trust",
        |frame| frame["frame"] == "hello_ack",
    );

    shutdown_relay_if_present(&state_root, "alpha");
    let output = child
        .wait_with_output(process::HARNESS_CHILD_WAIT_DEFAULT)
        .expect("wait for agentmux host relay");
    assert!(output.status.success(), "command should succeed");

    let inscriptions = fs::read_to_string(inscriptions_root.join("relay.log"))
        .expect("read relay inscriptions log");
    assert!(
        suppressed,
        "expected relay.bundle.reconcile_suppressed_unreadable_layer; relay inscriptions: {inscriptions}"
    );
    assert_eq!(
        during["response"]["error"]["code"],
        "validation_unreadable_configuration_layer",
        "a retained bundle must fail on the unreadable layer rather than be forgotten: \
         {during:?}; relay inscriptions: {inscriptions}"
    );
    assert_eq!(
        after["frame"], "hello_ack",
        "the bundle must still be served once the layer is readable again: {after:?}; \
         relay inscriptions: {inscriptions}"
    );
    let disturbed: Vec<String> = inscriptions
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|entry| entry["details"]["bundle_name"] == "alpha")
        .filter_map(|entry| {
            entry["event"]
                .as_str()
                .filter(|event| {
                    matches!(
                        *event,
                        "relay.bundle.unloaded"
                            | "relay.bundle.reloaded"
                            | "relay.bundle.loaded"
                    )
                })
                .map(str::to_string)
        })
        .collect();
    assert!(
        disturbed.is_empty(),
        "an unreadable layer must disturb neither the catalog nor the runtime, saw {disturbed:?}: \
         {inscriptions}"
    );
}

// A bundle TOML file modified at runtime is treated as a full teardown +
// reload: active sessions receive a `runtime_bundle_reloaded` error frame before
// disconnect, and the relay reloads the bundle (a fresh connection succeeds).
#[test]
fn host_relay_watcher_reloads_modified_bundle_file_at_runtime() {
    let temporary = TempDir::new().expect("temporary");
    let config_root = temporary.path().join("config");
    let state_root = temporary.path().join("state");
    let inscriptions_root = temporary.path().join("inscriptions");
    fs::create_dir_all(&config_root).expect("create config root");
    fs::create_dir_all(&state_root).expect("create state root");
    fs::create_dir_all(&inscriptions_root).expect("create inscriptions root");
    write_bundle_configuration_with_options(
        &config_root,
        "alpha",
        Some(&["dev"]),
        &["a"],
        Some(true),
    );
    let fake_tmux = temporary.path().join("fake-tmux.sh");
    write_fake_tmux_script(&fake_tmux);

    let child = process::RelayChildGuard::new(
        Command::new(env!("CARGO_BIN_EXE_agentmux"))
            .args([
                "host",
                "relay",
                "--configuration-directory",
                &config_root.to_string_lossy(),
                "--state-directory",
                &state_root.to_string_lossy(),
                "--inscriptions-directory",
                &inscriptions_root.to_string_lossy(),
            ])
            .env("AGENTMUX_TMUX_COMMAND", &fake_tmux)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn agentmux host relay"),
    );
    wait_for_relay_ready(&state_root, "alpha");
    assert_bundle_watch_started(&inscriptions_root);

    let (_stream, mut reader, hello) =
        relay_hello_keepalive(&state_root, "a@alpha", "socket-trust");
    // Modify the alpha bundle file (add a session): the watcher reloads it.
    write_bundle_configuration_with_options(
        &config_root,
        "alpha",
        Some(&["dev"]),
        &["a", "c"],
        Some(true),
    );
    let eviction = expect_watcher_signal(
        read_next_frame(&mut reader),
        "reload eviction frame",
        &inscriptions_root,
    );
    // After reload the bundle is still loaded: a fresh Hello succeeds.
    let after = poll_hello_first_frame(
        &state_root,
        "a@alpha",
        "socket-trust",
        |frame| frame["frame"] == "hello_ack",
    );

    shutdown_relay_if_present(&state_root, "alpha");
    let output = child
        .wait_with_output(process::HARNESS_CHILD_WAIT_DEFAULT)
        .expect("wait for agentmux host relay");
    assert!(output.status.success(), "command should succeed");

    assert_eq!(hello["frame"], "hello_ack", "expected hello_ack: {hello:?}");
    assert_eq!(
        eviction["frame"], "response",
        "expected eviction frame: {eviction:?}"
    );
    assert_eq!(
        eviction["response"]["error"]["code"],
        "runtime_bundle_reloaded"
    );
    assert_eq!(
        after["frame"],
        "hello_ack",
        "expected hello_ack after reload: {after:?}; relay inscriptions: {}",
        fs::read_to_string(inscriptions_root.join("relay.log"))
            .unwrap_or_default()
    );
    assert_eq!(after["principal_id"], "a@alpha");
}

// A waiting transient bound to a bundle member is evicted with the same typed
// reload frame as claiming sessions. It holds no registry claim, so the
// claim-based eviction never matches it — but its Hello-time binding is stale
// after the reload, and its first-request gate rechecks credentials, not
// bundle generation. Without waiter tracking the transient would outlive the
// generation it bound to.
#[test]
fn host_relay_watcher_evicts_waiting_transient_on_bundle_reload() {
    let temporary = TempDir::new().expect("temporary");
    let config_root = temporary.path().join("config");
    let state_root = temporary.path().join("state");
    let inscriptions_root = temporary.path().join("inscriptions");
    fs::create_dir_all(&config_root).expect("create config root");
    fs::create_dir_all(&state_root).expect("create state root");
    fs::create_dir_all(&inscriptions_root).expect("create inscriptions root");
    write_bundle_configuration_with_options(
        &config_root,
        "alpha",
        Some(&["dev"]),
        &["a"],
        Some(true),
    );
    let fake_tmux = temporary.path().join("fake-tmux.sh");
    write_fake_tmux_script(&fake_tmux);

    let child = process::RelayChildGuard::new(
        Command::new(env!("CARGO_BIN_EXE_agentmux"))
            .args([
                "host",
                "relay",
                "--configuration-directory",
                &config_root.to_string_lossy(),
                "--state-directory",
                &state_root.to_string_lossy(),
                "--inscriptions-directory",
                &inscriptions_root.to_string_lossy(),
            ])
            .env("AGENTMUX_TMUX_COMMAND", &fake_tmux)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn agentmux host relay"),
    );
    wait_for_relay_ready(&state_root, "alpha");
    assert_bundle_watch_started(&inscriptions_root);

    // Waiting transient for a bundle member: acked, then parked with no
    // request outstanding.
    let socket =
        agentmux::runtime::paths::RelayRuntimePaths::resolve(&state_root)
            .relay_socket;
    let mut stream =
        UnixStream::connect(&socket).expect("connect relay socket");
    // Arm the frame-wait bound up front: re-arming after the server closes
    // the evicted connection fails the syscall with EINVAL on macOS.
    stream
        .set_read_timeout(Some(WATCHER_SIGNAL_WAIT_BUDGET))
        .expect("arm frame-wait bound");
    let hello = json!({
        "frame": "hello",
        "schema_version": "1",
        "principal_id": "a@alpha",
        "identity_token": "socket-trust",
        "transient": true,
    });
    stream
        .write_all(
            format!("{}\n", serde_json::to_string(&hello).expect("encode"))
                .as_bytes(),
        )
        .expect("write transient hello");
    stream.flush().expect("flush hello");
    let reader_stream = stream.try_clone().expect("clone relay stream");
    let mut reader = BufReader::new(reader_stream);
    let ack = expect_watcher_signal(
        read_next_frame(&mut reader),
        "waiting transient hello ack",
        &inscriptions_root,
    );
    assert_eq!(ack["frame"], "hello_ack");

    // Modify the bundle file: the watcher reloads it.
    write_bundle_configuration_with_options(
        &config_root,
        "alpha",
        Some(&["dev"]),
        &["a", "c"],
        Some(true),
    );
    let eviction = expect_watcher_signal(
        read_next_frame(&mut reader),
        "waiting transient reload eviction frame",
        &inscriptions_root,
    );
    assert_eq!(
        eviction["response"]["error"]["code"], "runtime_bundle_reloaded",
        "waiting transient must be evicted on reload: {eviction:?}"
    );

    // The bundle is still served after reload: a fresh Hello succeeds.
    let after = poll_hello_first_frame(
        &state_root,
        "a@alpha",
        "socket-trust",
        |frame| frame["frame"] == "hello_ack",
    );
    assert_eq!(after["frame"], "hello_ack");

    shutdown_relay_if_present(&state_root, "alpha");
    let output = child
        .wait_with_output(process::HARNESS_CHILD_WAIT_DEFAULT)
        .expect("wait for agentmux host relay");
    assert!(output.status.success(), "command should succeed");
}

// A definition appearing in an earlier layer over a byte-identical one in a
// later layer — and later being removed to reveal it again — changes which file
// supplies the identifier without changing a single content byte. Both
// transitions must reload, since the relay now tracks a different file for edits
// and deletions.
#[test]
fn host_relay_watcher_reloads_when_a_byte_identical_earlier_layer_appears_and_is_removed()
 {
    let temporary = TempDir::new().expect("temporary");
    let config_root = temporary.path().join("config");
    let state_root = temporary.path().join("state");
    let inscriptions_root = temporary.path().join("inscriptions");
    fs::create_dir_all(&config_root).expect("create config root");
    fs::create_dir_all(&state_root).expect("create state root");
    fs::create_dir_all(&inscriptions_root).expect("create inscriptions root");
    write_bundle_configuration_with_options(
        &config_root,
        "alpha",
        Some(&["dev"]),
        &["a"],
        Some(true),
    );
    // A sibling layer, watched from startup so its bundles directory appearing
    // later is observed. The bundle file itself arrives mid-test.
    let override_layer = temporary.path().join("override");
    let override_bundles = override_layer.join("bundles");
    fs::create_dir_all(&override_bundles).expect("create override bundles");
    let base_bundle = config_root.join("bundles/alpha.toml");
    let override_bundle = override_bundles.join("alpha.toml");
    let fake_tmux = temporary.path().join("fake-tmux.sh");
    write_fake_tmux_script(&fake_tmux);

    let child = process::RelayChildGuard::new(
        Command::new(env!("CARGO_BIN_EXE_agentmux"))
            .args([
                "host",
                "relay",
                "--configuration-directory",
                &override_layer.to_string_lossy(),
                "--configuration-directory",
                &config_root.to_string_lossy(),
                "--state-directory",
                &state_root.to_string_lossy(),
                "--inscriptions-directory",
                &inscriptions_root.to_string_lossy(),
            ])
            .env("AGENTMUX_TMUX_COMMAND", &fake_tmux)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn agentmux host relay"),
    );
    wait_for_relay_ready(&state_root, "alpha");
    assert_bundle_watch_started(&inscriptions_root);

    let (_appearance_stream, mut appearance_reader, appearance_hello) =
        relay_hello_keepalive(&state_root, "a@alpha", "socket-trust");
    assert_eq!(
        appearance_hello["frame"], "hello_ack",
        "appearance hello must be acked before mutation: {appearance_hello:?}"
    );
    fs::copy(&base_bundle, &override_bundle)
        .expect("copy base bundle into the earlier layer");
    let appearance_eviction = expect_watcher_signal(
        read_next_frame(&mut appearance_reader),
        "earlier-layer appearance reload eviction frame",
        &inscriptions_root,
    );
    assert_eq!(
        appearance_eviction["response"]["error"]["code"],
        "runtime_bundle_reloaded",
        "an earlier layer appearing over identical base content must reload: \
         {appearance_eviction:?}"
    );
    assert!(
        poll_inscription_event(
            &inscriptions_root,
            "relay.bundle.reloaded",
            "alpha",
        ),
        "committed appearance reload not inscribed; relay inscriptions: {}",
        fs::read_to_string(inscriptions_root.join("relay.log"))
            .unwrap_or_default()
    );
    // Retain the successful post-appearance Hello as the removal
    // keepalive: opening a second claiming Hello for the same
    // identity can be refused as a duplicate while the poll
    // connection above is still unregistering server-side.
    let (_removal_stream, mut removal_reader, after_appearance) =
        validated_hello_keepalive(
            &state_root,
            "a@alpha",
            "socket-trust",
            |frame| frame["frame"] == "hello_ack",
        );
    assert_eq!(
        after_appearance["frame"], "hello_ack",
        "retained post-appearance hello must be acked before removal: \
         {after_appearance:?}"
    );
    fs::remove_file(&override_bundle)
        .expect("remove the earlier-layer bundle");
    let removal_eviction = expect_watcher_signal(
        read_next_frame(&mut removal_reader),
        "earlier-layer removal reload eviction frame",
        &inscriptions_root,
    );
    assert_eq!(
        removal_eviction["response"]["error"]["code"],
        "runtime_bundle_reloaded",
        "removing an earlier layer to reveal identical base content must reload: \
         {removal_eviction:?}"
    );
    let after_removal = poll_hello_first_frame(
        &state_root,
        "a@alpha",
        "socket-trust",
        |frame| frame["frame"] == "hello_ack",
    );

    shutdown_relay_if_present(&state_root, "alpha");
    let output = child
        .wait_with_output(process::HARNESS_CHILD_WAIT_DEFAULT)
        .expect("wait for agentmux host relay");
    assert!(output.status.success(), "command should succeed");

    assert_eq!(after_appearance["frame"], "hello_ack");
    assert_eq!(after_removal["frame"], "hello_ack");
}

// A second claiming Hello for an identity whose first claim is
// still held is refused with the typed claim-conflict error and
// the connection then closes. This pins the exact refusal
// shape a competing throwaway claim would surface, so a test
// that opens a second claim while holding the first fails on
// the refusal frame itself instead of a later EOF. The pin ends
// at refusal+EOF: reclaim after dropping the first claim is
// asynchronous server-side and is not asserted here.
#[test]
fn host_relay_second_claiming_hello_is_refused_while_first_is_held() {
    let temporary = TempDir::new().expect("temporary");
    let config_root = temporary.path().join("config");
    let state_root = temporary.path().join("state");
    let inscriptions_root = temporary.path().join("inscriptions");
    fs::create_dir_all(&config_root).expect("create config root");
    fs::create_dir_all(&state_root).expect("create state root");
    fs::create_dir_all(&inscriptions_root).expect("create inscriptions root");
    write_bundle_configuration_with_options(
        &config_root,
        "alpha",
        Some(&["dev"]),
        &["a"],
        Some(true),
    );
    let fake_tmux = temporary.path().join("fake-tmux.sh");
    write_fake_tmux_script(&fake_tmux);

    let child = process::RelayChildGuard::new(
        Command::new(env!("CARGO_BIN_EXE_agentmux"))
            .args([
                "host",
                "relay",
                "--configuration-directory",
                &config_root.to_string_lossy(),
                "--state-directory",
                &state_root.to_string_lossy(),
                "--inscriptions-directory",
                &inscriptions_root.to_string_lossy(),
            ])
            .env("AGENTMUX_TMUX_COMMAND", &fake_tmux)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn agentmux host relay"),
    );
    wait_for_relay_ready(&state_root, "alpha");
    assert_bundle_watch_started(&inscriptions_root);

    let (a_stream, a_reader, a_hello) =
        relay_hello_keepalive(&state_root, "a@alpha", "socket-trust");
    assert_eq!(
        a_hello["frame"], "hello_ack",
        "first claim acked: {a_hello:?}"
    );

    let (_b_stream, mut b_reader, b_hello) =
        relay_hello_keepalive(&state_root, "a@alpha", "socket-trust");
    assert_eq!(
        b_hello["response"]["error"]["code"],
        "runtime_identity_claim_conflict",
        "second claim must be refused as a duplicate: {b_hello:?}"
    );
    let closed = read_next_frame(&mut b_reader)
        .expect_err("refused connection must close after the refusal frame");
    assert!(closed.contains("EOF"), "detail was {closed}");
    // The pin ends here: dropping the first claim locally does
    // not prove server-side release, so no immediate fresh ack
    // is required of a following connection.
    drop(a_reader);
    drop(a_stream);

    shutdown_relay_if_present(&state_root, "alpha");
    let output = child
        .wait_with_output(process::HARNESS_CHILD_WAIT_DEFAULT)
        .expect("wait for agentmux host relay");
    assert!(output.status.success(), "command should succeed");
}
