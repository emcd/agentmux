//! SEP-2575 discovery conformance: `server/discover` answers both
//! before and after the `initialize` handshake.
//!
//! The rmcp 1.x server rejected any first message other than
//! `initialize` and terminated the session, breaking
//! stateless-discovery clients that probe first. These tests pin
//! the fixed behavior at the stdio boundary: a discover-first probe
//! gets a result and the session continues, and the
//! initialize-first path is regression-free.

use super::helpers::*;
use serde_json::Value;

fn assert_discover_result(response: &Value, id: i64) {
    assert!(
        response.get("error").is_none(),
        "discover must not error: {response}"
    );
    let result = response.get("result").unwrap_or(&Value::Null);
    assert_eq!(
        response.get("id").and_then(Value::as_i64),
        Some(id),
        "discover echoes the request id: {response}"
    );
    assert!(
        result
            .get("supportedVersions")
            .and_then(Value::as_array)
            .is_some_and(|versions| !versions.is_empty()),
        "discover advertises protocol versions: {response}"
    );
    assert!(
        result.pointer("/capabilities/tools").is_some(),
        "discover advertises the tools capability: {response}"
    );
    assert!(
        result
            .get("instructions")
            .and_then(Value::as_str)
            .is_some_and(|instructions| !instructions.is_empty()),
        "discover carries server instructions: {response}"
    );
}

/// A discover-first probe — the SEP-2575 stateless-discovery shape —
/// answers without terminating, and the session then completes the
/// normal handshake and serves tools.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discover_first_probe_answers_and_session_continues() {
    let runtime = TestRuntime::create();
    let _relay = FakeRelay::start(
        runtime.relay_socket.clone(),
        std::sync::Arc::new(|_| {
            panic!("no relay traffic expected during discovery")
        }),
    );
    let mut harness = McpHarness::spawn_raw(&runtime).await;

    let probe = harness
        .discover(1, rmcp::model::ProtocolVersion::V_2025_11_25)
        .await;
    assert_discover_result(&probe, 1);

    harness.initialize().await;
    let tools = harness.list_tools(3).await;
    assert!(
        tools
            .pointer("/result/tools")
            .and_then(Value::as_array)
            .is_some_and(|tools| !tools.is_empty()),
        "session serves tools after discover-first probe: {tools}"
    );
}

/// A discover-first client can list tools without ever sending
/// `initialize`: the SEP-2575 stateless route serves metadata-bearing
/// requests end to end, not just the probe. This preserves the
/// no-initialize discover -> tools/list route the Changelog claims.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discover_then_list_tools_without_initialize() {
    let runtime = TestRuntime::create();
    let _relay = FakeRelay::start(
        runtime.relay_socket.clone(),
        std::sync::Arc::new(|_| {
            panic!("no relay traffic expected during discovery")
        }),
    );
    let mut harness = McpHarness::spawn_raw(&runtime).await;

    let probe = harness
        .discover(1, rmcp::model::ProtocolVersion::V_2026_07_28)
        .await;
    assert_discover_result(&probe, 1);
    assert!(
        probe["result"]["supportedVersions"].as_array().is_some_and(
            |versions| versions.iter().any(|version| version == "2026-07-28")
        ),
        "2026-07-28 route advertises 2026-07-28: {probe}"
    );
    let tools = harness
        .list_tools_with_context(2, rmcp::model::ProtocolVersion::V_2026_07_28)
        .await;
    let listed = tools.pointer("/result/tools").and_then(Value::as_array);
    assert!(
        listed.is_some_and(|tools| tools.len() == 11),
        "stateless route lists all 11 tools without initialize: {tools}"
    );
}

/// The initialize-first path is regression-free: discover after the
/// handshake answers identically.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn initialize_first_then_discover_answers() {
    let runtime = TestRuntime::create();
    let _relay = FakeRelay::start(
        runtime.relay_socket.clone(),
        std::sync::Arc::new(|_| {
            panic!("no relay traffic expected during discovery")
        }),
    );
    let mut harness = McpHarness::spawn(&runtime).await;

    let response = harness
        .discover(2, rmcp::model::ProtocolVersion::V_2025_11_25)
        .await;
    assert_discover_result(&response, 2);
}
