//! Bundle lifecycle ordering for transient (non-claiming) connections.
//!
//! A bundle-scoped transient binds its bundle at Hello and is admitted on
//! its first request. A watcher unload/reload in between either evicts the
//! tracked waiter with a typed frame or — when the transition lands between
//! binding resolution and waiter publication — is missed by the sweep. The
//! lifecycle epoch captured atomically with the Hello lookup plus the
//! in-flight flag are re-checked both before ACK and at first-request
//! admission, so the old binding cannot dispatch and a missed waiter never
//! parks silently: it is refused with the typed transition disposition.

use agentmux::relay::test_hooks::{
    TransientHelloParkPoint, abort_transient_hello_reload_for_testing,
    arm_transient_hello_park, begin_transient_hello_reload_for_testing,
    commit_transient_hello_reload_for_testing, disarm_transient_hello_park,
};

use super::*;

fn setup(
    bundle_name: &str,
) -> (
    TempDir,
    ConfigurationRoots,
    agentmux::relay::BundleCatalog,
    std::path::PathBuf,
) {
    let temporary = TempDir::new().expect("temporary directory");
    let configuration_roots =
        write_bundle_configuration(&temporary, bundle_name);
    let state_root = temporary.path().join("state");
    let bundle_paths = BundleRuntimePaths::resolve(&state_root, bundle_name)
        .expect("bundle paths");
    let catalog =
        agentmux::relay::BundleCatalog::from_paths([bundle_paths.clone()]);
    (temporary, configuration_roots, catalog, state_root)
}

/// Clones a connected stream for reading and arms the frame-wait bound
/// immediately, before the server can close its end: re-arming after a
/// server-initiated close fails the syscall with EINVAL on macOS while
/// Linux lets it through, so every read bound is installed up front here
/// and never re-armed afterwards. Setup errors stay loud: a fresh socket
/// cannot be post-close.
fn cloned_reader(stream: &UnixStream, context: &str) -> BufReader<UnixStream> {
    let reader = stream.try_clone().expect(context);
    reader
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("arm frame-wait bound");
    BufReader::new(reader)
}

fn transient_hello(client: &mut UnixStream, principal_id: &str) {
    send_json(
        client,
        json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": principal_id,
            "identity_token": "socket-trust",
            "transient": true,
        }),
    );
}

fn claiming_hello(client: &mut UnixStream, principal_id: &str) {
    send_json(
        client,
        json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": principal_id,
            "identity_token": "socket-trust",
        }),
    );
}

fn list_request(client: &mut UnixStream, request_id: &str, bundle: &str) {
    send_json(
        client,
        json!({
            "frame": "request",
            "request_id": request_id,
            "namespace": bundle,
            "request": {"operation": "list", "requester_session": "alpha"},
        }),
    );
}

fn error_code(frame: &serde_json::Value) -> &str {
    frame
        .get("response")
        .and_then(|response| response.get("error"))
        .and_then(|error| error.get("code"))
        .and_then(|code| code.as_str())
        .expect("typed error frame")
}

/// Asserts the connection was torn down: the next read is EOF, not another
/// frame and not a hang. The read bound was armed at connect time (see
/// `cloned_reader`), so no syscall here can observe a post-close socket.
fn expect_eof(reader: &mut BufReader<UnixStream>, context: &str) {
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => {},
        Ok(_) => panic!("{context}: expected EOF, got frame: {line}"),
        Err(source) => {
            panic!("{context}: expected EOF, got error: {source:?}")
        },
    }
}

// A reload completing between binding resolution and waiter publication
// must not let the old binding dispatch: the waiter is published past the
// (real) sweep — the coexisting claiming holder's typed eviction proves the
// sweep ran — and the pre-ACK re-check refuses the Hello with the reload
// disposition instead of parking an undispatched claim.
#[test]
fn transient_hello_after_mid_hello_reload_is_refused_before_ack() {
    let delivery = std::sync::Arc::new(agentmux::relay::DeliveryContext::new(
        agentmux::relay::DeliveryConfiguration::default(),
    ));
    let bundle_name = "party_transient_mid_hello_reload";
    let (_temporary, configuration_roots, catalog, state_root) =
        setup(bundle_name);
    let principal_id = format!("alpha@{bundle_name}");

    // Claiming holder for the same bundle: its eviction below proves the
    // sweep in the transition actually ran.
    let (mut holder, holder_join) = spawn_relay_connection_with_catalog(
        &delivery,
        &configuration_roots,
        &state_root,
        catalog.clone(),
    );
    let mut holder_reader = cloned_reader(&holder, "clone holder stream");
    claiming_hello(&mut holder, &principal_id);
    assert_eq!(
        read_json(&mut holder_reader)["frame"],
        "hello_ack",
        "holder hello not acked"
    );

    // Park the transient Hello between binding resolution and waiter
    // publication, then run the real transition: bump plus replacement plus
    // sweep. The waiter does not exist yet, so the sweep cannot reach it.
    let (reached, proceed) = arm_transient_hello_park(
        &state_root,
        bundle_name,
        TransientHelloParkPoint::BeforeTrack,
    );
    let (mut client, join) = spawn_relay_connection_with_catalog(
        &delivery,
        &configuration_roots,
        &state_root,
        catalog.clone(),
    );
    let mut reader = cloned_reader(&client, "clone stream");
    transient_hello(&mut client, &principal_id);
    reached
        .recv_timeout(Duration::from_secs(30))
        .expect("hello reached the pre-track park");
    let evicted = begin_transient_hello_reload_for_testing(
        &delivery,
        &catalog,
        &state_root,
        bundle_name,
    );
    assert!(evicted >= 1, "the real sweep must evict the tracked holder");
    assert_eq!(
        error_code(&read_json(&mut holder_reader)),
        "runtime_bundle_reloaded",
        "holder must observe the typed reload eviction"
    );
    proceed.send(()).expect("release the parked hello");
    disarm_transient_hello_park(
        &state_root,
        bundle_name,
        TransientHelloParkPoint::BeforeTrack,
    );

    // The old binding loses: refused before ACK, never dispatched.
    let refusal = read_json(&mut reader);
    assert_eq!(refusal["frame"], "response");
    assert_eq!(
        error_code(&refusal),
        "runtime_bundle_reloaded",
        "missed sweep must refuse before ACK: {refusal:?}"
    );
    expect_eof(&mut reader, "refused transient must close");

    shutdown_stream(&holder, "shutdown holder stream");
    holder_join.join().expect("join holder relay thread");
    shutdown_stream(&client, "shutdown transient stream");
    join.join().expect("join transient relay thread");
}

// The same ordering with the request already buffered when the transition
// lands: pipelining Hello and the request must not let the buffered frame
// reach dispatch — the Hello is refused first and the request is never
// read.
#[test]
fn transient_buffered_request_after_mid_hello_reload_is_refused_before_ack() {
    let delivery = std::sync::Arc::new(agentmux::relay::DeliveryContext::new(
        agentmux::relay::DeliveryConfiguration::default(),
    ));
    let bundle_name = "party_transient_buffered_mid_hello_reload";
    let (_temporary, configuration_roots, catalog, state_root) =
        setup(bundle_name);
    let principal_id = format!("alpha@{bundle_name}");

    let (mut holder, holder_join) = spawn_relay_connection_with_catalog(
        &delivery,
        &configuration_roots,
        &state_root,
        catalog.clone(),
    );
    let mut holder_reader = cloned_reader(&holder, "clone holder stream");
    claiming_hello(&mut holder, &principal_id);
    assert_eq!(
        read_json(&mut holder_reader)["frame"],
        "hello_ack",
        "holder hello not acked"
    );

    let (reached, proceed) = arm_transient_hello_park(
        &state_root,
        bundle_name,
        TransientHelloParkPoint::BeforeTrack,
    );
    let (mut client, join) = spawn_relay_connection_with_catalog(
        &delivery,
        &configuration_roots,
        &state_root,
        catalog.clone(),
    );
    let mut reader = cloned_reader(&client, "clone stream");
    transient_hello(&mut client, &principal_id);
    list_request(&mut client, "buffered-mid-hello-reload-1", bundle_name);
    reached
        .recv_timeout(Duration::from_secs(30))
        .expect("hello reached the pre-track park");
    let evicted = begin_transient_hello_reload_for_testing(
        &delivery,
        &catalog,
        &state_root,
        bundle_name,
    );
    assert!(evicted >= 1, "the real sweep must evict the tracked holder");
    assert_eq!(
        error_code(&read_json(&mut holder_reader)),
        "runtime_bundle_reloaded",
        "holder must observe the typed reload eviction"
    );
    proceed.send(()).expect("release the parked hello");
    disarm_transient_hello_park(
        &state_root,
        bundle_name,
        TransientHelloParkPoint::BeforeTrack,
    );

    let refusal = read_json(&mut reader);
    assert_eq!(refusal["frame"], "response");
    assert_eq!(
        error_code(&refusal),
        "runtime_bundle_reloaded",
        "buffered request must never reach dispatch: {refusal:?}"
    );
    expect_eof(&mut reader, "refused transient must close");

    shutdown_stream(&holder, "shutdown holder stream");
    holder_join.join().expect("join holder relay thread");
    shutdown_stream(&client, "shutdown transient stream");
    join.join().expect("join transient relay thread");
}

// A fresh Hello resolving after the sweep but before the commit observes
// the new epoch, so the epoch check alone cannot catch it: the in-flight
// flag refuses it. The epoch matches here by construction, isolating the
// flag path.
#[test]
fn transient_hello_during_reload_is_refused_until_commit() {
    let delivery = std::sync::Arc::new(agentmux::relay::DeliveryContext::new(
        agentmux::relay::DeliveryConfiguration::default(),
    ));
    let bundle_name = "party_transient_reload_in_flight";
    let (_temporary, configuration_roots, catalog, state_root) =
        setup(bundle_name);
    let principal_id = format!("alpha@{bundle_name}");

    let (mut holder, holder_join) = spawn_relay_connection_with_catalog(
        &delivery,
        &configuration_roots,
        &state_root,
        catalog.clone(),
    );
    let mut holder_reader = cloned_reader(&holder, "clone holder stream");
    claiming_hello(&mut holder, &principal_id);
    assert_eq!(
        read_json(&mut holder_reader)["frame"],
        "hello_ack",
        "holder hello not acked"
    );

    // Complete the transition up front: the Hello below resolves the new
    // entry with the new epoch, but the commit has not happened.
    let evicted = begin_transient_hello_reload_for_testing(
        &delivery,
        &catalog,
        &state_root,
        bundle_name,
    );
    assert!(evicted >= 1, "the real sweep must evict the tracked holder");
    assert_eq!(
        error_code(&read_json(&mut holder_reader)),
        "runtime_bundle_reloaded",
        "holder must observe the typed reload eviction"
    );

    let (mut client, join) = spawn_relay_connection_with_catalog(
        &delivery,
        &configuration_roots,
        &state_root,
        catalog.clone(),
    );
    let mut reader = cloned_reader(&client, "clone stream");
    transient_hello(&mut client, &principal_id);
    let refusal = read_json(&mut reader);
    assert_eq!(refusal["frame"], "response");
    assert_eq!(
        error_code(&refusal),
        "runtime_bundle_reloaded",
        "uncommitted reload must refuse the fresh binding: {refusal:?}"
    );
    expect_eof(&mut reader, "refused transient must close");

    shutdown_stream(&holder, "shutdown holder stream");
    holder_join.join().expect("join holder relay thread");
    shutdown_stream(&client, "shutdown transient stream");
    join.join().expect("join transient relay thread");
}

// Committing the in-flight reload admits fresh Hellos again: the later
// reconnect binds the committed generation and its request dispatches.
#[test]
fn transient_hello_after_reload_commit_dispatches() {
    let delivery = std::sync::Arc::new(agentmux::relay::DeliveryContext::new(
        agentmux::relay::DeliveryConfiguration::default(),
    ));
    let bundle_name = "party_transient_reload_commit";
    let (_temporary, configuration_roots, catalog, state_root) =
        setup(bundle_name);
    let principal_id = format!("alpha@{bundle_name}");

    begin_transient_hello_reload_for_testing(
        &delivery,
        &catalog,
        &state_root,
        bundle_name,
    );
    commit_transient_hello_reload_for_testing(&catalog, bundle_name);

    let (mut client, join) = spawn_relay_connection_with_catalog(
        &delivery,
        &configuration_roots,
        &state_root,
        catalog.clone(),
    );
    let mut reader = cloned_reader(&client, "clone stream");
    transient_hello(&mut client, &principal_id);
    assert_eq!(
        read_json(&mut reader)["frame"],
        "hello_ack",
        "post-commit hello must be acked"
    );
    list_request(&mut client, "post-commit-1", bundle_name);
    let response = read_json(&mut reader);
    assert!(
        response["response"].get("error").is_none(),
        "post-commit request must dispatch: {response:?}"
    );

    shutdown_stream(&client, "shutdown transient stream");
    join.join().expect("join transient relay thread");
}

// Aborting the in-flight reload removes the entry: a later Hello fails
// fast as unknown instead of binding a dead generation.
#[test]
fn transient_hello_after_reload_abort_fails_fast() {
    let delivery = std::sync::Arc::new(agentmux::relay::DeliveryContext::new(
        agentmux::relay::DeliveryConfiguration::default(),
    ));
    let bundle_name = "party_transient_reload_abort";
    let (_temporary, configuration_roots, catalog, state_root) =
        setup(bundle_name);
    let principal_id = format!("alpha@{bundle_name}");

    begin_transient_hello_reload_for_testing(
        &delivery,
        &catalog,
        &state_root,
        bundle_name,
    );
    abort_transient_hello_reload_for_testing(&catalog, bundle_name);

    let (mut client, join) = spawn_relay_connection_with_catalog(
        &delivery,
        &configuration_roots,
        &state_root,
        catalog.clone(),
    );
    let mut reader = cloned_reader(&client, "clone stream");
    transient_hello(&mut client, &principal_id);
    let refusal = read_json(&mut reader);
    assert_eq!(
        error_code(&refusal),
        "validation_unknown_bundle",
        "post-abort hello must fail fast: {refusal:?}"
    );

    shutdown_stream(&client, "shutdown transient stream");
    join.join().expect("join transient relay thread");
}

// A ready request buffered before the transition still reaches admission:
// parking the admission check, completing the transition (which evicts the
// tracked waiter with its own typed frame), and releasing must refuse the
// request instead of dispatching it.
#[test]
fn transient_ready_request_after_transition_is_refused_at_admission() {
    let delivery = std::sync::Arc::new(agentmux::relay::DeliveryContext::new(
        agentmux::relay::DeliveryConfiguration::default(),
    ));
    let bundle_name = "party_transient_ready_request_admission";
    let (_temporary, configuration_roots, catalog, state_root) =
        setup(bundle_name);
    let principal_id = format!("alpha@{bundle_name}");

    let (mut client, join) = spawn_relay_connection_with_catalog(
        &delivery,
        &configuration_roots,
        &state_root,
        catalog.clone(),
    );
    let mut reader = cloned_reader(&client, "clone stream");
    transient_hello(&mut client, &principal_id);
    assert_eq!(
        read_json(&mut reader)["frame"],
        "hello_ack",
        "transient hello not acked"
    );

    let (reached, proceed) = arm_transient_hello_park(
        &state_root,
        bundle_name,
        TransientHelloParkPoint::BeforeAdmission,
    );
    list_request(&mut client, "ready-request-1", bundle_name);
    reached
        .recv_timeout(Duration::from_secs(30))
        .expect("request reached admission");
    let evicted = begin_transient_hello_reload_for_testing(
        &delivery,
        &catalog,
        &state_root,
        bundle_name,
    );
    assert!(evicted >= 1, "the real sweep must evict the tracked waiter");
    proceed.send(()).expect("release admission");
    disarm_transient_hello_park(
        &state_root,
        bundle_name,
        TransientHelloParkPoint::BeforeAdmission,
    );

    // The sweep's typed eviction arrives first, then the admission refusal:
    // the ready request never dispatches.
    let eviction = read_json(&mut reader);
    assert_eq!(
        error_code(&eviction),
        "runtime_bundle_reloaded",
        "tracked waiter must observe the sweep: {eviction:?}"
    );
    let refusal = read_json(&mut reader);
    assert_eq!(
        error_code(&refusal),
        "runtime_bundle_reloaded",
        "ready request must not dispatch past the transition: {refusal:?}"
    );
    expect_eof(&mut reader, "refused transient must close");

    shutdown_stream(&client, "shutdown transient stream");
    join.join().expect("join transient relay thread");
}
