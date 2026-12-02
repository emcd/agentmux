//! In-process raww dispatch through the public handler contract.
//!
//! Mirrors the `dispatch_look` suite shape: fusion matrix, validation
//! rejections, and wiring/brand enforcement over the same spine the
//! socket transport executes.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::sync::mpsc;
use std::time::Duration;

use agentmux::relay::{
    DispatchWiring, PeerConfiguration, RawwOperation, RelayResponse,
    dispatch_raww,
};
use serde_json::json;

use super::dispatch_fixtures::{
    provisioned_psk, send_fixture, verified_context,
};

fn raww_error_code(response: RelayResponse) -> String {
    let RelayResponse::Error { error } = response else {
        panic!("expected a raww error, got {response:?}");
    };
    error.code
}

fn raw_op(target: &str, bundle: Option<&str>) -> RawwOperation {
    RawwOperation {
        target_session: target.to_string(),
        text: "hello".to_string(),
        no_enter: false,
        operation_bundle: bundle.map(str::to_string),
    }
}

/// A bare target fuses against the explicit operation bundle. The
/// fixture denies cross-session writes, so the refusal carries the
/// fused target in its structured details, proving fusion resolved
/// the namespace before authorization ran.
#[test]
fn bare_target_fuses_against_operation_bundle() {
    let fixture = send_fixture("home");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_raww(
        &fixture.runtime,
        &context,
        &wiring,
        raw_op("carol", Some("other")),
    );
    let RelayResponse::Error { error } = response else {
        panic!("cross-session raww must be refused, got {response:?}");
    };
    assert_eq!(error.code, "authorization_forbidden");
    assert_eq!(
        error.details.as_ref().and_then(|details| details
            .get("target_session")
            .and_then(|target| target.as_str())),
        Some("carol@other"),
        "refusal names the fused target: {error:?}"
    );
}

/// Without a parameter, a bundle-scoped home is the last default.
#[test]
fn bare_target_falls_back_to_principal_home() {
    let fixture = send_fixture("home");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_raww(
        &fixture.runtime,
        &context,
        &wiring,
        raw_op("bravo", None),
    );
    let RelayResponse::Error { error } = response else {
        panic!("cross-session raww must be refused, got {response:?}");
    };
    assert_eq!(error.code, "authorization_forbidden");
    assert_eq!(
        error.details.as_ref().and_then(|details| details
            .get("target_session")
            .and_then(|target| target.as_str())),
        Some("bravo@party"),
        "refusal names the home-fused target: {error:?}"
    );
}

/// A blank target is refused with the socket spine's exact error
/// before fusion can rewrite it into "@bundle".
#[test]
fn blank_target_is_rejected_before_fusion() {
    let fixture = send_fixture("home");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_raww(
        &fixture.runtime,
        &context,
        &wiring,
        raw_op("   ", Some("party")),
    );
    let RelayResponse::Error { error } = response else {
        panic!("blank target must be refused, got {response:?}");
    };
    assert_eq!(error.code, "validation_invalid_params");
    assert_eq!(
        error.details.as_ref().and_then(|details| details
            .get("field")
            .and_then(|field| field.as_str())),
        Some("target_session"),
        "refusal names the field, not a routing error: {error:?}"
    );
}

/// Blank-target refusal precedes text validation: a blank target with
/// oversize text reports the target error, not the text error.
#[test]
fn blank_target_takes_precedence_over_oversize_text() {
    let fixture = send_fixture("home");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_raww(
        &fixture.runtime,
        &context,
        &wiring,
        RawwOperation {
            target_session: "  ".to_string(),
            text: "x".repeat(33 * 1024),
            no_enter: false,
            operation_bundle: None,
        },
    );
    let RelayResponse::Error { error } = response else {
        panic!("blank target must be refused, got {response:?}");
    };
    assert_eq!(error.code, "validation_invalid_params");
    assert_eq!(
        error.details.as_ref().and_then(|details| details
            .get("field")
            .and_then(|field| field.as_str())),
        Some("target_session"),
        "target refusal precedes text refusal: {error:?}"
    );
}

/// Relay-wide principals must qualify targets explicitly.
#[test]
fn relay_wide_bare_target_is_rejected() {
    let fixture = send_fixture("home");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "op@GLOBAL");
    let context = verified_context(&fixture.runtime, "op@GLOBAL", &psk);
    let response = dispatch_raww(
        &fixture.runtime,
        &context,
        &wiring,
        raw_op("bravo", None),
    );
    assert_eq!(
        raww_error_code(response),
        "validation_unqualified_target",
        "relay-wide bare targets are rejected, not defaulted"
    );
}

/// Oversize text is refused before any routing or admission work.
#[test]
fn oversize_text_is_rejected() {
    let fixture = send_fixture("home");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_raww(
        &fixture.runtime,
        &context,
        &wiring,
        RawwOperation {
            target_session: "bravo@party".to_string(),
            text: "x".repeat(33 * 1024),
            no_enter: false,
            operation_bundle: None,
        },
    );
    assert_eq!(
        raww_error_code(response),
        "validation_invalid_params",
        "oversize text is refused up front"
    );
}

/// Unknown sessions sort before authorization.
#[test]
fn unknown_target_is_refused() {
    let fixture = send_fixture("home");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_raww(
        &fixture.runtime,
        &context,
        &wiring,
        raw_op("ghost@party", None),
    );
    assert_eq!(
        raww_error_code(response),
        "validation_unknown_target",
        "unknown sessions are refused"
    );
}

/// Unconfigured bundles fail closed rather than resolving nowhere.
#[test]
fn unknown_bundle_is_refused() {
    let fixture = send_fixture("home");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_raww(
        &fixture.runtime,
        &context,
        &wiring,
        raw_op("bravo@nope", None),
    );
    assert_eq!(
        raww_error_code(response),
        "validation_unknown_bundle",
        "unconfigured bundles fail closed"
    );
}

/// A wiring built for another runtime is refused before any raww work.
#[test]
fn cross_runtime_wiring_is_refused() {
    let fixture = send_fixture("home");
    let other = send_fixture("home");
    let other_wiring = DispatchWiring::mirrored(&other.runtime, &[], true)
        .expect("mirror other domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_raww(
        &fixture.runtime,
        &context,
        &other_wiring,
        raw_op("bravo@party", None),
    );
    assert_eq!(
        raww_error_code(response),
        "validation_wiring_runtime_mismatch",
        "foreign wirings fail closed"
    );
}

/// A foreign verified context is rejected before any raww work, even
/// with the dispatching runtime's own wiring on an otherwise viable
/// target.
#[test]
fn foreign_context_is_rejected_before_raww() {
    let fixture = send_fixture("home");
    let other = send_fixture("home");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let other_psk = provisioned_psk(&other.runtime, "alpha@party");
    let foreign = verified_context(&other.runtime, "alpha@party", &other_psk);
    let response = dispatch_raww(
        &fixture.runtime,
        &foreign,
        &wiring,
        raw_op("alpha@party", None),
    );
    assert_eq!(
        raww_error_code(response),
        "validation_foreign_relay_instance",
        "foreign contexts fail before raww dispatch"
    );
}

/// Owned one-shot stub peer relay: completes the Hello handshake,
/// answers one request with `peer_response`, and reports the observed
/// request frame. The accept loop polls a nonblocking listener against
/// a deadline and a stop flag, and every socket read carries a timeout,
/// so the helper thread can never block forever — including on test
/// unwind when dispatch refuses before dialing. Drop signals stop and
/// joins the thread, bounding both success and unwind paths.
struct AnsweringStubPeer {
    observed: mpsc::Receiver<serde_json::Value>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl AnsweringStubPeer {
    fn spawn(
        socket_path: &std::path::Path,
        peer_response: serde_json::Value,
    ) -> Self {
        use std::sync::atomic::Ordering;

        let listener =
            UnixListener::bind(socket_path).expect("bind stub peer socket");
        listener
            .set_nonblocking(true)
            .expect("stub listener is polled, never parked");
        let (sender, receiver) = mpsc::channel();
        let stop =
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_thread = std::sync::Arc::clone(&stop);
        let start = std::time::Instant::now();
        let handle = std::thread::spawn(move || {
            let stream = loop {
                if stop_thread.load(Ordering::SeqCst)
                    || start.elapsed() > Duration::from_secs(10)
                {
                    return;
                }
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock =>
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    },
                    Err(_) => return,
                }
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            let mut reader = match stream.try_clone() {
                Ok(clone) => {
                    let _ =
                        clone.set_read_timeout(Some(Duration::from_secs(5)));
                    BufReader::new(clone)
                },
                Err(_) => return,
            };
            let mut stream = stream;
            let mut hello_line = String::new();
            if reader.read_line(&mut hello_line).is_err() {
                return;
            };
            let Ok(hello) = serde_json::from_str::<serde_json::Value>(
                hello_line.trim_end(),
            ) else {
                return;
            };
            let ack = json!({
                "frame": "hello_ack",
                "schema_version": hello.get("schema_version").cloned().unwrap_or(json!("")),
                "principal_id": hello.get("principal_id").cloned().unwrap_or(json!("")),
            });
            let _ = writeln!(stream, "{ack}");
            let _ = stream.flush();
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).is_ok()
                && let Ok(request) = serde_json::from_str::<serde_json::Value>(
                    request_line.trim_end(),
                )
            {
                let response_frame = json!({
                    "frame": "response",
                    "request_id": request.get("request_id").cloned().unwrap_or(json!(null)),
                    "response": peer_response,
                });
                let _ = writeln!(stream, "{response_frame}");
                let _ = stream.flush();
                let _ = sender.send(request);
            }
        });
        Self {
            observed: receiver,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for AnsweringStubPeer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// An authorized cross-relay raww is forwarded through the wiring's
/// installed peer manager: the stub peer observes the forwarded text,
/// the no_enter flag, the qualified foreign recipient, and the
/// verified origin attribution, then returns the queued response the
/// caller asserts. No live worker is needed on either side. All
/// fallible fixture setup completes before the stub spawns, so a setup
/// failure never strands a helper thread in accept.
#[test]
fn authorized_cross_relay_raww_forwards_text_and_no_enter() {
    let fixture = send_fixture("home");
    // The cross-relay target classifies at the `all` tier, so the
    // requester's raww scope must reach `all`: rewrite the fixture
    // policy accordingly (authorization reads it per dispatch).
    std::fs::write(
        fixture._temporary.path().join("conf").join("policies.toml"),
        r#"
format-version = 1
default = "default"

[[policies]]
id = "default"

[policies.controls]
list = "home"
look = "self"
send = "home"
raww = "all"
"#,
    )
    .expect("write raww-all policies file");
    let state_root = fixture.runtime.state_root().to_path_buf();
    let peers_dir = state_root.join("peers");
    std::fs::create_dir_all(&peers_dir).expect("create peers dir");
    std::fs::write(peers_dir.join("peer.psk"), "peer-secret-token")
        .expect("write peer psk");
    let socket_path = fixture._temporary.path().join("peer.sock");
    let wiring = DispatchWiring::mirrored(
        &fixture.runtime,
        &[PeerConfiguration {
            alias: "peer".to_string(),
            address: socket_path.to_string_lossy().into_owned(),
            connect_as: "this-relay".to_string(),
        }],
        true,
    )
    .expect("mirror domain wiring with peer");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let stub = AnsweringStubPeer::spawn(
        &socket_path,
        json!({
            "kind": "raww",
            "schema_version": "test",
            "status": "queued",
            "target_session": "claude@myapp",
            "transport": "tmux",
            "request_id": "origin-1",
            "message_id": "m1",
        }),
    );
    let response = dispatch_raww(
        &fixture.runtime,
        &context,
        &wiring,
        RawwOperation {
            target_session: "claude@myapp!peer".to_string(),
            text: "hello".to_string(),
            no_enter: true,
            operation_bundle: None,
        },
    );
    let RelayResponse::Raww {
        status,
        target_session,
        ..
    } = response
    else {
        panic!("expected a queued raww response, got {response:?}");
    };
    assert_eq!(status, "queued");
    assert_eq!(target_session, "claude@myapp");
    let forwarded = stub
        .observed
        .recv_timeout(Duration::from_secs(2))
        .expect("stub observed the forwarded request");
    let request = &forwarded["request"];
    assert_eq!(request["operation"], "raww");
    assert_eq!(request["text"], "hello");
    assert_eq!(request["no_enter"], true);
    assert_eq!(request["target_session"], "claude@myapp");
    assert_eq!(request["on_behalf_of"], "alpha@party");
}
