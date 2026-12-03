//! In-process raww dispatch through the public handler contract.
//!
//! Mirrors the `dispatch_look` suite shape: fusion matrix, validation
//! rejections, and wiring/brand enforcement over the same spine the
//! socket transport executes.

use std::io::Write;
use std::os::unix::net::{UnixListener, UnixStream};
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

/// Reads one newline-terminated frame from a nonblocking stub socket,
/// polling against a stop flag and an absolute deadline. Returns the
/// line without its trailing newline, or `None` when the peer closes
/// mid-frame, sends invalid UTF-8, or the deadline (or stop) wins.
/// Every iteration rechecks the clock, so dribbled bytes cannot stretch
/// the wait the way a per-call read timeout would.
fn read_frame_line(
    stream: &mut UnixStream,
    stop: &std::sync::atomic::AtomicBool,
    deadline: std::time::Instant,
) -> Option<String> {
    use std::io::Read as _;
    use std::sync::atomic::Ordering;
    let mut bytes = Vec::new();
    loop {
        if stop.load(Ordering::SeqCst) || std::time::Instant::now() >= deadline
        {
            return None;
        }
        let mut chunk = [0u8; 1024];
        match stream.read(&mut chunk) {
            Ok(0) => return None,
            Ok(read) => {
                bytes.extend_from_slice(&chunk[..read]);
                if bytes.contains(&b'\n') {
                    break;
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5));
            },
            Err(_) => return None,
        }
    }
    let line = String::from_utf8(bytes).ok()?;
    Some(line.trim_end().to_string())
}

/// Writes a whole frame to a nonblocking stub socket, polling against
/// a stop flag and an absolute deadline. Returns false when the peer
/// stops draining, the deadline (or stop) wins, or the socket errors,
/// so a stuck writer cannot outlive the stub bound either.
fn write_frame_all(
    stream: &mut UnixStream,
    stop: &std::sync::atomic::AtomicBool,
    deadline: std::time::Instant,
    mut frame: &[u8],
) -> bool {
    use std::io::Write as _;
    use std::sync::atomic::Ordering;
    while !frame.is_empty() {
        if stop.load(Ordering::SeqCst) || std::time::Instant::now() >= deadline
        {
            return false;
        }
        match stream.write(frame) {
            Ok(0) => return false,
            Ok(written) => frame = &frame[written..],
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5));
            },
            Err(_) => return false,
        }
    }
    true
}

/// Owned one-shot stub peer relay: completes the Hello handshake,
/// answers one request with `peer_response`, and reports the observed
/// request frame. The accept loop polls a nonblocking listener against
/// a deadline and a stop flag, and the Hello/request exchange runs
/// deadline-checked I/O loops on a nonblocking socket, so a slow peer
/// cannot stretch the stub past the one absolute deadline and a failed
/// nonblocking setup aborts the stub instead of leaving a blocking
/// socket behind. The helper thread can never block forever —
/// including on test unwind when dispatch refuses before dialing. Drop
/// signals stop and joins the thread, bounding both success and unwind
/// paths.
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
            // One absolute deadline for the whole stub lifetime. The
            // exchange below runs on a nonblocking socket and rechecks
            // this deadline (and the stop flag) on every I/O iteration,
            // so a slow peer cannot stretch the stub past the bound one
            // dribbled read at a time. A blocking socket with per-call
            // timeouts could not promise that: each syscall rearms its
            // own budget, and a partial line spans many of them.
            const STUB_LIFETIME: Duration = Duration::from_secs(10);
            let deadline = start
                .checked_add(STUB_LIFETIME)
                .expect("stub deadline is representable");
            let stream = loop {
                if stop_thread.load(Ordering::SeqCst)
                    || std::time::Instant::now() >= deadline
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
            // A nonblocking setup failure aborts the stub: every loop
            // below assumes WouldBlock polling, and a blocking socket
            // could park the helper thread past Drop's join.
            if stream.set_nonblocking(true).is_err() {
                return;
            }
            let mut stream = stream;
            let Some(hello_line) =
                read_frame_line(&mut stream, &stop_thread, deadline)
            else {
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
            if !write_frame_all(
                &mut stream,
                &stop_thread,
                deadline,
                format!("{ack}\n").as_bytes(),
            ) {
                return;
            }
            let Some(request_line) =
                read_frame_line(&mut stream, &stop_thread, deadline)
            else {
                return;
            };
            if let Ok(request) = serde_json::from_str::<serde_json::Value>(
                request_line.trim_end(),
            ) {
                let response_frame = json!({
                    "frame": "response",
                    "request_id": request.get("request_id").cloned().unwrap_or(json!(null)),
                    "response": peer_response,
                });
                if write_frame_all(
                    &mut stream,
                    &stop_thread,
                    deadline,
                    format!("{response_frame}\n").as_bytes(),
                ) {
                    let _ = sender.send(request);
                }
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

/// A partial frame with no newline never completes: the bounded reader
/// gives up at the deadline instead of parking on the socket.
#[test]
fn stub_line_reader_aborts_partial_frame_at_deadline() {
    let (mut reader_end, mut writer_end) =
        UnixStream::pair().expect("stub socket pair");
    reader_end
        .set_nonblocking(true)
        .expect("nonblocking stub reader");
    writer_end
        .write_all(b"{\"frame\":")
        .expect("write partial stub frame");
    let stop = std::sync::atomic::AtomicBool::new(false);
    let deadline = std::time::Instant::now() + Duration::from_millis(200);
    let started = std::time::Instant::now();
    let line = read_frame_line(&mut reader_end, &stop, deadline);
    assert!(line.is_none(), "partial frame must not complete");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "reader must stop at the deadline, not hang"
    );
}

/// A complete frame on a live socket returns promptly with the newline
/// stripped.
#[test]
fn stub_line_reader_returns_complete_frame() {
    let (mut reader_end, mut writer_end) =
        UnixStream::pair().expect("stub socket pair");
    reader_end
        .set_nonblocking(true)
        .expect("nonblocking stub reader");
    writer_end
        .write_all(b"{\"frame\":1}\n")
        .expect("write complete stub frame");
    let stop = std::sync::atomic::AtomicBool::new(false);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let line = read_frame_line(&mut reader_end, &stop, deadline);
    assert_eq!(line.as_deref(), Some("{\"frame\":1}"));
}

/// A writer whose peer never drains gives up at the deadline instead of
/// parking in the write loop.
#[test]
fn stub_writer_aborts_when_peer_never_drains() {
    let (mut writer_end, reader_end) =
        UnixStream::pair().expect("stub socket pair");
    writer_end
        .set_nonblocking(true)
        .expect("nonblocking stub writer");
    // Fill the pair's buffer so the next write cannot complete: keep
    // writing until the socket reports WouldBlock, then hold the reader
    // end open without ever reading.
    let chunk = [0x61u8; 65536];
    loop {
        use std::io::Write as _;
        match writer_end.write(&chunk) {
            Ok(_) => {},
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                break;
            },
            Err(error) => panic!("fill stub socket: {error}"),
        }
    }
    let stop = std::sync::atomic::AtomicBool::new(false);
    let deadline = std::time::Instant::now() + Duration::from_millis(200);
    let started = std::time::Instant::now();
    let frame = vec![0x62u8; 65536];
    let written = write_frame_all(&mut writer_end, &stop, deadline, &frame);
    assert!(!written, "stuck writer must give up at the deadline");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "writer must stop at the deadline, not hang"
    );
    drop(reader_end);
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
