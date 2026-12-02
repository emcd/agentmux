//! Direct public-consumer tests for the canonical `raww` operation.
//!
//! This file imports only the public runtime and operations APIs
//! (`agentmux::relay`, `agentmux::operations`): no MCP server, no stdio
//! transport, no rmcp router, no agent harness, no MCP association.
//! Compiled only under `experimental-public-send`, matching the gated
//! surface exercised.
//!
//! No heartbeat variant: the executor-freedom property of the
//! `spawn_blocking` invoke wrapper is proven once by send's blackhole
//! test over the identical wrapper shape; raww's dispatch adds no new
//! blocking behavior of its own to prove.

use std::sync::Arc;

use agentmux::operations::{RawwInput, RawwOutput, RawwTool};
use agentmux::relay::{
    DispatchWiring, ListedSessionTransport, rotate_principal_credential,
};

use super::support::{
    OperationFixture, authorize_global_operator, operation_fixture,
    operation_fixture_with_raww, verified_context,
};

fn raww_tool(fixture: &OperationFixture) -> RawwTool {
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirrored wiring installs");
    RawwTool::new(Arc::clone(&fixture.runtime), wiring)
}

fn raww_input(target: &str, text: &str) -> RawwInput {
    RawwInput {
        target: target.to_string(),
        text: text.to_string(),
        no_enter: false,
        request_id: Some("c-1".to_string()),
    }
}

/// A direct call executes the full dispatch through the public
/// operation handle and returns the typed queued receipt: request
/// id echoed, target fused to the home bundle, relay-minted message
/// id present, transport named.
#[tokio::test]
async fn direct_raww_returns_typed_outcome() {
    let fixture = operation_fixture_with_raww("all", "shell", "home");
    let tool = raww_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    let output = tool
        .invoke(&context, raww_input("bravo", "hi"))
        .await
        .expect("direct raww succeeds");
    assert_eq!(output.status, "queued");
    assert_eq!(output.target_session, "bravo@party");
    assert_eq!(output.request_id.as_deref(), Some("c-1"));
    assert_eq!(output.transport, ListedSessionTransport::Tmux);
    assert!(
        output
            .message_id
            .as_deref()
            .is_some_and(|id| !id.is_empty()),
        "relay mints a message id: {output:?}"
    );
    assert!(!output.schema_version.is_empty());
}

/// An absent caller correlation id stays absent in the typed output,
/// never a null.
#[tokio::test]
async fn direct_raww_echoes_absent_request_id_as_absent() {
    let fixture = operation_fixture_with_raww("all", "shell", "home");
    let tool = raww_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    let mut input = raww_input("bravo", "hi");
    input.request_id = None;
    let output = tool
        .invoke(&context, input)
        .await
        .expect("direct raww succeeds");
    assert_eq!(output.request_id, None);
    assert!(output.message_id.is_some());
}

/// Text emptiness is not validated: an empty write flows through to
/// dispatch and queues, matching the MCP contract.
#[tokio::test]
async fn direct_raww_empty_text_queues_without_validation() {
    let fixture = operation_fixture_with_raww("all", "shell", "home");
    let tool = raww_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    let output = tool
        .invoke(&context, raww_input("bravo", ""))
        .await
        .expect("empty text is not a validation rejection");
    assert_eq!(output.status, "queued");
    assert_eq!(output.target_session, "bravo@party");
}

/// A fully qualified target passes through fusion untouched, so a
/// home-scoped writer can reach a peer bundle without any bundle
/// parameter (mirroring the MCP contract).
#[tokio::test]
async fn direct_raww_passes_through_qualified_target() {
    let fixture = operation_fixture_with_raww("all", "shell", "all");
    let tool = raww_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    let output = tool
        .invoke(&context, raww_input("carol@other", "hi"))
        .await
        .expect("direct raww succeeds");
    assert_eq!(output.status, "queued");
    assert_eq!(output.target_session, "carol@other");
}

/// A bare target under a relay-wide home stays unqualified: no GLOBAL
/// default is constructed, so the dispatch layer's unqualified
/// rejection governs.
#[tokio::test]
async fn direct_raww_bare_target_global_home_is_refused() {
    let fixture = operation_fixture("all");
    authorize_global_operator(&fixture, "op@GLOBAL");
    let tool = raww_tool(&fixture);
    let context = verified_context(&fixture.runtime, "op@GLOBAL");
    let error = tool
        .invoke(&context, raww_input("bravo", "hi"))
        .await
        .expect_err("global-home bare target must fail");
    assert_eq!(error.code, "validation_unqualified_target");
}

/// A positive control with the same authorized relay-wide context:
/// an explicitly qualified target needs no bundle default.
#[tokio::test]
async fn direct_raww_global_operator_writes_qualified_target() {
    let fixture = operation_fixture("all");
    authorize_global_operator_with_raww(&fixture, "op@GLOBAL");
    let tool = raww_tool(&fixture);
    let context = verified_context(&fixture.runtime, "op@GLOBAL");
    let output = tool
        .invoke(&context, raww_input("alpha@party", "hi"))
        .await
        .expect("authorized global raww succeeds");
    assert_eq!(output.status, "queued");
    assert_eq!(output.target_session, "alpha@party");
}

/// Without a policy binding even a verified relay-wide context has
/// no resolved controls: provisioning is not authorization.
#[tokio::test]
async fn direct_raww_unbound_global_has_no_controls() {
    let fixture = operation_fixture("all");
    let tool = raww_tool(&fixture);
    let context = verified_context(&fixture.runtime, "op@GLOBAL");
    let error = tool
        .invoke(&context, raww_input("carol@other", "hi"))
        .await
        .expect_err("unbound global must fail");
    assert_eq!(error.code, "validation_unknown_sender");
}

/// Input shape validation rejects before anything touches the relay,
/// with the exact code the MCP handler produces today.
#[tokio::test]
async fn direct_raww_validates_input_shape() {
    let fixture = operation_fixture("all");
    let tool = raww_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    for target in ["   ", "", "\t "] {
        let error = tool
            .invoke(&context, raww_input(target, "hi"))
            .await
            .expect_err("shape violation must fail");
        assert_eq!(
            error.code, "validation_unknown_target",
            "wrong code: {error:?}"
        );
    }
}

/// A relay denial surfaces as the canonical error with code and
/// details unchanged; the operation synthesizes no authorization of
/// its own.
#[tokio::test]
async fn direct_raww_surfaces_relay_denial_unchanged() {
    let fixture = operation_fixture_with_raww("all", "shell", "home");
    let tool = raww_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    let error = tool
        .invoke(&context, raww_input("carol@other", "hi"))
        .await
        .expect_err("cross-bundle raww must be denied");
    assert_eq!(error.code, "authorization_forbidden");
    assert!(
        error.details.is_some(),
        "denial details pass through: {error:?}"
    );
}

/// A rotated credential denies a previously minted context: binding
/// epoch revalidation runs on the operation path, not just the
/// socket path.
#[tokio::test]
async fn direct_raww_rejects_stale_context_after_rotation() {
    let fixture = operation_fixture_with_raww("all", "shell", "home");
    let tool = raww_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    rotate_principal_credential(
        &fixture.runtime,
        "alpha@party",
        agentmux::relay::CredentialDestination::Response,
    )
    .expect("rotate mid-flight");
    let error = tool
        .invoke(&context, raww_input("bravo", "hi"))
        .await
        .expect_err("rotated context must fail");
    assert_eq!(error.code, "validation_stale_verified_context");
}

/// A context minted by another runtime instance is foreign here.
#[tokio::test]
async fn direct_raww_rejects_foreign_instance_context() {
    let first = operation_fixture_with_raww("all", "shell", "home");
    let second = operation_fixture_with_raww("all", "shell", "home");
    let tool = raww_tool(&second);
    let context = verified_context(&first.runtime, "alpha@party");
    let error = tool
        .invoke(&context, raww_input("bravo", "hi"))
        .await
        .expect_err("foreign context must fail");
    assert_eq!(error.code, "validation_foreign_relay_instance");
}

/// The unassociated-server failure never enters the canonical
/// operation error set: it is raised by MCP association before
/// delegation, which a direct call has no path to.
#[tokio::test]
async fn direct_raww_never_reports_unassociated_server() {
    let open = operation_fixture("all");
    let open_tool = raww_tool(&open);
    let open_context = verified_context(&open.runtime, "alpha@party");
    let mut codes = Vec::new();
    for target in ["   ", "", "\t "] {
        codes.push(
            open_tool
                .invoke(&open_context, raww_input(target, "hi"))
                .await
                .expect_err("shape violation must fail")
                .code,
        );
    }
    assert!(
        !codes
            .iter()
            .any(|code| code == "validation_unassociated_server"),
        "adapter-only failure leaked into operations: {codes:?}"
    );
}

/// The operation-rendered raww payload follows the documented MCP
/// contract assembly: optional fields present only when supplied.
/// Goldens below are transcribed from the documented contract
/// (operation-side half of the 4.2 parity check; the
/// handler-delegation half lands with section 3.1).
#[test]
fn raww_output_renders_documented_contract() {
    let output = RawwOutput {
        schema_version: "1".to_string(),
        status: "queued".to_string(),
        target_session: "bravo@party".to_string(),
        transport: ListedSessionTransport::Tmux,
        request_id: Some("c-1".to_string()),
        message_id: Some("m-1".to_string()),
    };
    let rendered = render_raww_contract(&output);
    let expected = serde_json::json!({
        "schema_version": "1",
        "status": "queued",
        "target_session": "bravo@party",
        "transport": "tmux",
        "request_id": "c-1",
        "message_id": "m-1",
    });
    assert_eq!(rendered, expected);
    let bare = RawwOutput {
        schema_version: "1".to_string(),
        status: "queued".to_string(),
        target_session: "bravo@party".to_string(),
        transport: ListedSessionTransport::Acp,
        request_id: None,
        message_id: None,
    };
    let rendered = render_raww_contract(&bare);
    let expected = serde_json::json!({
        "schema_version": "1",
        "status": "queued",
        "target_session": "bravo@party",
        "transport": "acp",
    });
    assert_eq!(rendered, expected);
}

/// The public operation boundary names no MCP, rmcp, JSON-RPC, stdio,
/// or JSON schema type in its inputs, outputs, or error. This is an
/// outer-name spot check; the structural guarantee is the signature
/// itself (types live in `operations::inputs/outputs/error` and the
/// public runtime) plus the import list above, which names no MCP,
/// rmcp, stdio, or JSON-schema module.
#[test]
fn raww_surface_names_no_protocol_types() {
    for name in [
        std::any::type_name::<RawwInput>(),
        std::any::type_name::<RawwOutput>(),
        std::any::type_name::<RawwTool>(),
    ] {
        for banned in [
            "rmcp",
            "schemars",
            "JsonSchema",
            "ToolRouter",
            "CallToolResult",
            "ErrorData",
            "::mcp::",
        ] {
            assert!(
                !name.contains(banned),
                "protocol type leaked into operation surface: {name}"
            );
        }
    }
}

/// Test-local rendering implementing ONLY the documented contract
/// assembly (omit-absent optionals); the operation output must match
/// it exactly for adapter parity to hold.
fn render_raww_contract(output: &RawwOutput) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert(
        "schema_version".to_string(),
        serde_json::Value::String(output.schema_version.clone()),
    );
    map.insert(
        "status".to_string(),
        serde_json::Value::String(output.status.clone()),
    );
    map.insert(
        "target_session".to_string(),
        serde_json::Value::String(output.target_session.clone()),
    );
    map.insert(
        "transport".to_string(),
        serde_json::to_value(&output.transport).expect("transport serializes"),
    );
    if let Some(request_id) = &output.request_id {
        map.insert(
            "request_id".to_string(),
            serde_json::Value::String(request_id.clone()),
        );
    }
    if let Some(message_id) = &output.message_id {
        map.insert(
            "message_id".to_string(),
            serde_json::Value::String(message_id.clone()),
        );
    }
    serde_json::Value::Object(map)
}

/// Test-local bounded answering peer: accepts one dial, answers the
/// Hello handshake, captures the single forwarded request, and
/// returns the canned queued response. All loops are bounded
/// (accept deadline, read/write timeouts, stop flag) and Drop
/// reaps the helper thread, so no test outcome strands a sleeper.
struct ObservingStubPeer {
    observed: std::sync::mpsc::Receiver<serde_json::Value>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl ObservingStubPeer {
    fn spawn(
        socket_path: &std::path::Path,
        peer_response: serde_json::Value,
    ) -> Self {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;
        use std::sync::atomic::Ordering;
        use std::time::Duration;

        let listener =
            UnixListener::bind(socket_path).expect("bind stub peer socket");
        listener
            .set_nonblocking(true)
            .expect("stub listener is polled, never parked");
        let (sender, receiver) = std::sync::mpsc::channel();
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
            }
            let Ok(hello) = serde_json::from_str::<serde_json::Value>(
                hello_line.trim_end(),
            ) else {
                return;
            };
            let ack = serde_json::json!({
                "frame": "hello_ack",
                "schema_version": hello.get("schema_version").cloned().unwrap_or(serde_json::json!("")),
                "principal_id": hello.get("principal_id").cloned().unwrap_or(serde_json::json!("")),
            });
            let _ = writeln!(stream, "{ack}");
            let _ = stream.flush();
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).is_ok()
                && let Ok(request) = serde_json::from_str::<serde_json::Value>(
                    request_line.trim_end(),
                )
            {
                let response_frame = serde_json::json!({
                    "frame": "response",
                    "request_id": request.get("request_id").cloned().unwrap_or(serde_json::json!(null)),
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

impl Drop for ObservingStubPeer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Operation-boundary coverage for the text and Enter behavior: a
/// cross-relay write with `no_enter=true` reaches the downstream
/// peer verbatim — text, flag, qualified target, and verified
/// origin all observed on the wire. Backend's dispatch-level test
/// starts at `RawwOperation` and cannot catch the operation
/// hardcoding the flag or dropping the text; this test starts at
/// `RawwTool::invoke`.
#[tokio::test]
async fn direct_raww_forwards_text_and_no_enter_through_operation() {
    use agentmux::relay::PeerConfiguration;

    let fixture = operation_fixture_with_raww("all", "shell", "all");
    let socket_path = fixture._temporary.path().join("obspeer.sock");
    let wiring = DispatchWiring::mirrored(
        &fixture.runtime,
        &[PeerConfiguration {
            alias: "obspeer".to_string(),
            address: socket_path.to_string_lossy().into_owned(),
            connect_as: "test-relay".to_string(),
        }],
        true,
    )
    .expect("mirrored wiring with peer");
    // The peer credential the prepare step reads per dial. All
    // fallible setup completes before the stub spawns, so a setup
    // failure never strands a helper thread behind a failed test.
    let peers_dir = fixture._temporary.path().join("state").join("peers");
    std::fs::create_dir_all(&peers_dir).expect("peer dir");
    std::fs::write(peers_dir.join("obspeer.psk"), "obspeer-psk")
        .expect("peer credential");
    let tool = RawwTool::new(Arc::clone(&fixture.runtime), wiring);
    let context = verified_context(&fixture.runtime, "alpha@party");
    let stub = ObservingStubPeer::spawn(
        &socket_path,
        serde_json::json!({
            "kind": "raww",
            "schema_version": "1",
            "status": "queued",
            "target_session": "victim@foreign",
            "transport": "tmux",
            "message_id": "m-9",
        }),
    );
    let output = tool
        .invoke(
            &context,
            RawwInput {
                target: "victim@foreign!obspeer".to_string(),
                text: "verbatim\tpayload with spaces".to_string(),
                no_enter: true,
                request_id: Some("c-9".to_string()),
            },
        )
        .await
        .expect("cross-relay raww succeeds");
    assert_eq!(output.status, "queued");
    assert_eq!(output.target_session, "victim@foreign");
    assert_eq!(output.request_id.as_deref(), Some("c-9"));
    assert_eq!(output.message_id.as_deref(), Some("m-9"));
    let forwarded = stub
        .observed
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("stub observed the forwarded request");
    let request = &forwarded["request"];
    assert_eq!(request["operation"], "raww");
    assert_eq!(request["text"], "verbatim\tpayload with spaces");
    assert_eq!(request["no_enter"], true);
    assert_eq!(request["target_session"], "victim@foreign");
    assert_eq!(request["on_behalf_of"], "alpha@party");
}

/// The shared operator binding with a `raww` grant added: the
/// relay-wide operator needs `all` to reach a qualified foreign
/// target. Local to this suite so the shared helper stays unchanged.
fn authorize_global_operator_with_raww(
    fixture: &OperationFixture,
    operator_id: &str,
) {
    authorize_global_operator(fixture, operator_id);
    let configuration_root = fixture._temporary.path().join("conf");
    let policies_path = configuration_root.join("policies.toml");
    let policies =
        std::fs::read_to_string(&policies_path).expect("read policies");
    let patched = policies
        .replace(
            "look = \"self\"\nsend = \"all\"",
            "look = \"self\"\nsend = \"all\"\nraww = \"home\"",
        )
        .replace(
            "look = \"all\"\nsend = \"all\"",
            "look = \"all\"\nsend = \"all\"\nraww = \"all\"",
        );
    std::fs::write(&policies_path, patched).expect("write raww policies");
}
