//! Direct public-consumer tests for the canonical `list`
//! (principals) operation.
//!
//! This file imports only the public runtime and operations APIs
//! (`agentmux::relay`, `agentmux::operations`): no MCP server, no stdio
//! transport, no rmcp router, no agent harness, no MCP association.
//! Compiled only under `experimental-public-send`, matching the gated
//! surface exercised.

use std::sync::Arc;

use agentmux::operations::{
    BundleScope, ListPrincipalsInput, ListPrincipalsOutput, ListTool,
};
use agentmux::relay::{DispatchWiring, rotate_principal_credential};

use super::support::{
    OperationFixture, authorize_global_operator, operation_fixture_with_list,
    verified_context,
};

fn list_tool(fixture: &OperationFixture) -> ListTool {
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirrored wiring installs");
    ListTool::new(Arc::clone(&fixture.runtime), wiring)
}

fn list_input(namespace: BundleScope) -> ListPrincipalsInput {
    ListPrincipalsInput {
        namespace,
        relay: None,
    }
}

fn bundle_ids(output: &ListPrincipalsOutput) -> Vec<&str> {
    output
        .bundles
        .iter()
        .map(|bundle| bundle.id.as_str())
        .collect()
}

fn principal_ids<'a>(
    output: &'a ListPrincipalsOutput,
    bundle: &str,
) -> Vec<&'a str> {
    let mut ids: Vec<&'a str> = output
        .bundles
        .iter()
        .find(|listed| listed.id == bundle)
        .map(|listed| {
            listed
                .principals
                .iter()
                .map(|principal| principal.id.as_str())
                .collect()
        })
        .unwrap_or_default();
    ids.sort_unstable();
    ids
}

/// A direct call enumerates the requester's home bundle by default
/// and closes with the registry view through its gate: no selector
/// names the home, and the configured members are listed with no
/// relay echo on the local path.
#[tokio::test]
async fn direct_list_returns_home_bundle_plus_registry() {
    let fixture = operation_fixture_with_list("all", "shell", "all");
    let tool = list_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    let output = tool
        .invoke(&context, list_input(BundleScope::Home))
        .await
        .expect("direct list succeeds");
    assert_eq!(bundle_ids(&output), vec!["party", "GLOBAL"]);
    assert_eq!(
        principal_ids(&output, "party"),
        vec!["alpha@party", "bravo@party"]
    );
    assert_eq!(output.relay, None);
    assert!(!output.schema_version.is_empty());
}

/// A home-scoped caller reads its home bundle but is denied the
/// registry closure: the gate's explicit refusal surfaces instead
/// of a partial listing.
#[tokio::test]
async fn direct_list_home_scope_denied_at_registry_closure() {
    let fixture = operation_fixture_with_list("all", "shell", "home");
    let tool = list_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    let error = tool
        .invoke(&context, list_input(BundleScope::Home))
        .await
        .expect_err("registry closure must be denied");
    assert_eq!(error.code, "authorization_forbidden");
    assert_eq!(
        error
            .details
            .as_ref()
            .and_then(|details| details.pointer("/namespace")),
        Some(&serde_json::json!("GLOBAL")),
        "refusal names the registry gate: {error:?}"
    );
}

/// An explicit bundle enumerates cross-bundle when the requester's
/// list control reaches the `all` tier; the home dispatch bundle
/// supplies the authorization, not the peer.
#[tokio::test]
async fn direct_list_named_bundle_enumerates_cross_bundle() {
    let fixture = operation_fixture_with_list("all", "shell", "all");
    let tool = list_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    let output = tool
        .invoke(
            &context,
            list_input(BundleScope::Named("other".to_string())),
        )
        .await
        .expect("direct list succeeds");
    assert_eq!(bundle_ids(&output), vec!["other", "GLOBAL"]);
    assert_eq!(principal_ids(&output, "other"), vec!["carol@other"]);
}

/// `All` fans out over every configured bundle in identifier order
/// with the relay-wide registry appended last, mirroring the
/// adapter assembly order.
#[tokio::test]
async fn direct_list_all_fans_out_bundles_plus_registry() {
    let fixture = operation_fixture_with_list("all", "shell", "all");
    let tool = list_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    let output = tool
        .invoke(&context, list_input(BundleScope::All))
        .await
        .expect("direct list succeeds");
    assert_eq!(bundle_ids(&output), vec!["other", "party", "GLOBAL"]);
}

/// Naming `GLOBAL` reads the relay-wide registry instead of a bundle
/// catalog entry when the requester's list control reaches `all`.
#[tokio::test]
async fn direct_list_named_global_reads_registry() {
    let fixture = operation_fixture_with_list("all", "shell", "all");
    let tool = list_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    let output = tool
        .invoke(
            &context,
            list_input(BundleScope::Named("GLOBAL".to_string())),
        )
        .await
        .expect("direct list succeeds");
    assert_eq!(bundle_ids(&output), vec!["GLOBAL"]);
}

/// A home-scoped caller is denied a peer bundle: a valid credential
/// is not a grant.
#[tokio::test]
async fn direct_list_denies_cross_bundle_for_home_scope() {
    let fixture = operation_fixture_with_list("all", "shell", "home");
    let tool = list_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    let error = tool
        .invoke(
            &context,
            list_input(BundleScope::Named("other".to_string())),
        )
        .await
        .expect_err("cross-bundle list must be denied");
    assert_eq!(error.code, "authorization_forbidden");
    assert!(
        error.details.is_some(),
        "denial details pass through: {error:?}"
    );
}

/// A padded registry selector reads the registry exactly once:
/// normalization trims to the effective form before dispatch and
/// de-duplication, so no second gated read is appended.
#[tokio::test]
async fn direct_list_padded_global_reads_registry_once() {
    let fixture = operation_fixture_with_list("all", "shell", "all");
    let tool = list_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    let output = tool
        .invoke(
            &context,
            list_input(BundleScope::Named(" GLOBAL ".to_string())),
        )
        .await
        .expect("direct list succeeds");
    assert_eq!(bundle_ids(&output), vec!["GLOBAL"]);
}
/// A home-scoped caller is denied the relay-wide registry through
/// the explicit selector, and identically through no selector at
/// all: dispatch applies its own gate in both positions.
#[tokio::test]
async fn direct_list_denies_global_for_home_scope() {
    let fixture = operation_fixture_with_list("all", "shell", "home");
    let tool = list_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    let error = tool
        .invoke(
            &context,
            list_input(BundleScope::Named("GLOBAL".to_string())),
        )
        .await
        .expect_err("global list must be denied");
    assert_eq!(error.code, "authorization_forbidden");
}

/// A positive control with the same authorized relay-wide context:
/// the registry and the fan-out enumerate under an `all` operator
/// grant.
#[tokio::test]
async fn direct_list_global_operator_enumerates_registry_and_fanout() {
    let fixture = operation_fixture_with_list("all", "shell", "home");
    authorize_global_operator_with_list(&fixture, "op@GLOBAL");
    let tool = list_tool(&fixture);
    let context = verified_context(&fixture.runtime, "op@GLOBAL");
    let registry = tool
        .invoke(
            &context,
            list_input(BundleScope::Named("GLOBAL".to_string())),
        )
        .await
        .expect("authorized global list succeeds");
    assert_eq!(bundle_ids(&registry), vec!["GLOBAL"]);
    let fanout = tool
        .invoke(&context, list_input(BundleScope::All))
        .await
        .expect("authorized global fan-out succeeds");
    assert_eq!(bundle_ids(&fanout), vec!["other", "party", "GLOBAL"]);
}

/// A bare home selector under a relay-wide home names no bundle:
/// no GLOBAL default is constructed, so the dispatch layer's
/// missing-namespace rejection governs.
#[tokio::test]
async fn direct_list_bare_home_global_is_refused() {
    let fixture = operation_fixture_with_list("all", "shell", "home");
    authorize_global_operator(&fixture, "op@GLOBAL");
    let tool = list_tool(&fixture);
    let context = verified_context(&fixture.runtime, "op@GLOBAL");
    let error = tool
        .invoke(&context, list_input(BundleScope::Home))
        .await
        .expect_err("global-home bare list must fail");
    assert_eq!(error.code, "validation_missing_routing_namespace");
}

/// Without a policy binding even a verified relay-wide context has
/// no resolved controls: provisioning is not authorization.
#[tokio::test]
async fn direct_list_unbound_global_has_no_controls() {
    let fixture = operation_fixture_with_list("all", "shell", "home");
    let tool = list_tool(&fixture);
    let context = verified_context(&fixture.runtime, "op@GLOBAL");
    let error = tool
        .invoke(
            &context,
            list_input(BundleScope::Named("other".to_string())),
        )
        .await
        .expect_err("unbound global must fail");
    assert_eq!(error.code, "validation_unknown_sender");
}

/// A set relay selector of any shape names foreign-relay
/// discovery, which has no public dispatch path: every `Some`
/// value — concrete alias, empty, or whitespace — is rejected
/// before anything touches the relay rather than silently
/// degraded to a local enumeration.
#[tokio::test]
async fn direct_list_rejects_relay_selector() {
    let fixture = operation_fixture_with_list("all", "shell", "all");
    let tool = list_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    for relay in ["peer", "", "   "] {
        let error = tool
            .invoke(
                &context,
                ListPrincipalsInput {
                    namespace: BundleScope::Named("other".to_string()),
                    relay: Some(relay.to_string()),
                },
            )
            .await
            .expect_err("relay selector must fail");
        assert_eq!(
            error.code, "validation_invalid_arguments",
            "wrong code for {relay:?}: {error:?}"
        );
        assert!(
            error.message.contains("omit relay"),
            "actionable refusal, not a silent default: {error:?}"
        );
    }
}

/// Bundle-identifier shape rejections live relay-side: a blank or
/// session-qualified selector passes operation validation and the
/// dispatch layer's exact codes govern.
#[tokio::test]
async fn direct_list_passes_through_enumerate_shape_rejections() {
    let fixture = operation_fixture_with_list("all", "shell", "all");
    let tool = list_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    let cases = vec![
        (
            BundleScope::Named(String::new()),
            "validation_invalid_params",
        ),
        (
            BundleScope::Named("   ".to_string()),
            "validation_invalid_params",
        ),
        (
            BundleScope::Named("alpha@party".to_string()),
            "validation_invalid_params",
        ),
    ];
    for (namespace, code) in cases {
        let error = tool
            .invoke(&context, list_input(namespace))
            .await
            .expect_err("shape violation must fail");
        assert_eq!(error.code, code, "wrong code: {error:?}");
    }
}

/// A demonstrably failing membership load surfaces for a fresh
/// context: with one bundle file malformed, the `All` fan-out
/// reports the configuration failure after relay-owned preflight
/// passes.
#[tokio::test]
async fn direct_list_all_surfaces_membership_load_failure() {
    let fixture = operation_fixture_with_list("all", "shell", "all");
    let tool = list_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    break_bundle_configuration(&fixture);
    let error = tool
        .invoke(&context, list_input(BundleScope::All))
        .await
        .expect_err("malformed membership must fail");
    assert_eq!(error.code, "validation_invalid_arguments");
    assert!(
        error.message.contains("membership"),
        "configuration failure, not a context error: {error:?}"
    );
}

/// The `All` fan-out establishes relay-owned preflight before
/// reading bundle configuration: a stale context fails closed even
/// when the membership load would also fail, so a broken
/// configuration read can never mask an invalid context.
#[tokio::test]
async fn direct_list_all_prefers_context_error_over_config_error() {
    let fixture = operation_fixture_with_list("all", "shell", "all");
    let tool = list_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    rotate_principal_credential(
        &fixture.runtime,
        "alpha@party",
        agentmux::relay::CredentialDestination::Response,
    )
    .expect("rotate mid-flight");
    break_bundle_configuration(&fixture);
    let error = tool
        .invoke(&context, list_input(BundleScope::All))
        .await
        .expect_err("stale context must fail first");
    assert_eq!(error.code, "validation_stale_verified_context");
}

/// A verified relay-ingress context is refused before the `All`
/// membership load: the preflight carries the relay-ingress gate in
/// dispatch order, so no configuration diagnostic (paths included)
/// leaks to a socket-transport caller.
#[tokio::test]
async fn direct_list_all_relay_ingress_refused_before_config_load() {
    use agentmux::relay::{
        CredentialSource, IdentityDescriptor, ProvisionParams,
        provision_principal, verify_identity,
    };

    let fixture = operation_fixture_with_list("all", "shell", "all");
    let tool = list_tool(&fixture);
    let psk = provision_principal(
        &fixture.runtime,
        ProvisionParams::new("peer@RELAY".to_string()),
    )
    .expect("provision relay peer")
    .psk
    .expect("one-time raw PSK");
    let context = verify_identity(
        &fixture.runtime,
        &IdentityDescriptor::new(
            "peer@RELAY".to_string(),
            CredentialSource::DirectPsk(psk),
        ),
    )
    .expect("verify relay identity");
    break_bundle_configuration(&fixture);
    let error = tool
        .invoke(&context, list_input(BundleScope::All))
        .await
        .expect_err("relay ingress must fail first");
    assert_eq!(error.code, "validation_invalid_arguments");
    assert!(
        error.message.contains("relay-ingress dispatch"),
        "ingress refusal, not a configuration diagnostic: {error:?}"
    );
}

/// Malforms one bundle definition file so the membership load
/// fails deterministically (a missing file would be skipped, not
/// an error). Called after wiring construction and verification so
/// only the fan-out's configuration read observes the breakage.
fn break_bundle_configuration(fixture: &OperationFixture) {
    std::fs::write(
        fixture
            ._temporary
            .path()
            .join("conf")
            .join("bundles")
            .join("other.toml"),
        "{{{ not toml",
    )
    .expect("break bundle configuration");
}

/// A rotated credential denies a previously minted context: binding
/// epoch revalidation runs on the operation path, not just the
/// socket path.
#[tokio::test]
async fn direct_list_rejects_stale_context_after_rotation() {
    let fixture = operation_fixture_with_list("all", "shell", "home");
    let tool = list_tool(&fixture);
    let context = verified_context(&fixture.runtime, "alpha@party");
    rotate_principal_credential(
        &fixture.runtime,
        "alpha@party",
        agentmux::relay::CredentialDestination::Response,
    )
    .expect("rotate mid-flight");
    let error = tool
        .invoke(&context, list_input(BundleScope::Home))
        .await
        .expect_err("rotated context must fail");
    assert_eq!(error.code, "validation_stale_verified_context");
}

/// A context minted by another runtime instance is foreign here.
#[tokio::test]
async fn direct_list_rejects_foreign_instance_context() {
    let first = operation_fixture_with_list("all", "shell", "home");
    let second = operation_fixture_with_list("all", "shell", "home");
    let tool = list_tool(&second);
    let context = verified_context(&first.runtime, "alpha@party");
    let error = tool
        .invoke(&context, list_input(BundleScope::Home))
        .await
        .expect_err("foreign context must fail");
    assert_eq!(error.code, "validation_foreign_relay_instance");
}

/// The unassociated-server failure never enters the canonical
/// operation error set: it is raised by MCP association before
/// delegation, which a direct call has no path to.
#[tokio::test]
async fn direct_list_never_reports_unassociated_server() {
    let open = operation_fixture_with_list("all", "shell", "all");
    let open_tool = list_tool(&open);
    let open_context = verified_context(&open.runtime, "alpha@party");
    let strict = operation_fixture_with_list("all", "shell", "home");
    let strict_tool = list_tool(&strict);
    let strict_context = verified_context(&strict.runtime, "alpha@party");
    let mut codes = Vec::new();
    codes.push(
        open_tool
            .invoke(
                &open_context,
                ListPrincipalsInput {
                    namespace: BundleScope::Named("other".to_string()),
                    relay: Some("peer".to_string()),
                },
            )
            .await
            .expect_err("relay selector must fail")
            .code,
    );
    for namespace in [
        BundleScope::Named(String::new()),
        BundleScope::Named("alpha@party".to_string()),
    ] {
        codes.push(
            open_tool
                .invoke(&open_context, list_input(namespace))
                .await
                .expect_err("shape violation must fail")
                .code,
        );
    }
    codes.push(
        strict_tool
            .invoke(
                &strict_context,
                list_input(BundleScope::Named("other".to_string())),
            )
            .await
            .expect_err("denial must fail")
            .code,
    );
    assert!(
        !codes
            .iter()
            .any(|code| code == "validation_unassociated_server"),
        "adapter-only failure leaked into operations: {codes:?}"
    );
}

/// The operation-rendered list payload follows the documented MCP
/// contract assembly: `relay` present only on the foreign path.
/// Goldens below are transcribed from the documented contract
/// (operation-side half of the 4.2 parity check; the
/// handler-delegation half lands with section 3.1).
#[test]
fn list_output_renders_documented_contract() {
    use agentmux::relay::{
        ListedBundle, ListedBundleState, ListedSession, ListedSessionTransport,
    };
    let output = ListPrincipalsOutput {
        schema_version: "1".to_string(),
        bundles: vec![ListedBundle {
            id: "party".to_string(),
            hosted: true,
            state: ListedBundleState::Up,
            startup_health: None,
            state_reason_code: None,
            state_reason: None,
            startup_failure_count: 0,
            recent_startup_failures: Vec::new(),
            principals: vec![ListedSession {
                id: "bravo@party".to_string(),
                name: Some("Bravo".to_string()),
                transport: ListedSessionTransport::Tmux,
                ready: false,
            }],
            principals_partial: None,
        }],
        relay: None,
    };
    let rendered = render_list_contract(&output);
    let expected = serde_json::json!({
        "schema_version": "1",
        "bundles": [{
            "id": "party",
            "hosted": true,
            "state": "up",
            "startup_failure_count": 0,
            "recent_startup_failures": [],
            "principals": [{
                "id": "bravo@party",
                "name": "Bravo",
                "transport": "tmux",
                "ready": false,
            }],
        }],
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
fn list_surface_names_no_protocol_types() {
    for name in [
        std::any::type_name::<ListPrincipalsInput>(),
        std::any::type_name::<ListPrincipalsOutput>(),
        std::any::type_name::<ListTool>(),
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
fn render_list_contract(output: &ListPrincipalsOutput) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert(
        "schema_version".to_string(),
        serde_json::Value::String(output.schema_version.clone()),
    );
    map.insert(
        "bundles".to_string(),
        serde_json::to_value(&output.bundles).expect("bundles serialize"),
    );
    if let Some(relay) = &output.relay {
        map.insert(
            "relay".to_string(),
            serde_json::Value::String(relay.clone()),
        );
    }
    serde_json::Value::Object(map)
}

/// The shared operator binding with a `list` grant added: bundle
/// enumeration and the registry need `all` under a relay-wide
/// context. Local to this suite so the shared helper stays unchanged.
fn authorize_global_operator_with_list(
    fixture: &OperationFixture,
    operator_id: &str,
) {
    authorize_global_operator(fixture, operator_id);
    let configuration_root = fixture._temporary.path().join("conf");
    let policies_path = configuration_root.join("policies.toml");
    let policies =
        std::fs::read_to_string(&policies_path).expect("read policies");
    let patched = policies.replace(
        "list = \"home\"\nlook = \"all\"",
        "list = \"all\"\nlook = \"all\"",
    );
    std::fs::write(&policies_path, patched).expect("write list policies");
}
