//! In-process list dispatch through the public handler contract.
//!
//! Mirrors the `dispatch_look`/`dispatch_raww` suite shape: enumerate
//! resolution, validation rejections, and wiring/brand enforcement over
//! the same spine the socket transport executes.

use agentmux::relay::{
    DispatchWiring, ListOperation, RelayResponse, dispatch_list,
};

use super::dispatch_fixtures::{
    provisioned_psk, send_fixture, verified_context,
};

fn list_bundle_id(response: RelayResponse) -> String {
    let RelayResponse::List { bundle, .. } = response else {
        panic!("expected a list response, got {response:?}");
    };
    bundle.id
}

fn list_error_code(response: RelayResponse) -> String {
    let RelayResponse::Error { error } = response else {
        panic!("expected a list error, got {response:?}");
    };
    error.code
}

fn list_op(enumerate: Option<&str>, bundle: Option<&str>) -> ListOperation {
    ListOperation {
        enumerate_bundle: enumerate.map(str::to_string),
        operation_bundle: bundle.map(str::to_string),
    }
}

/// Rewrites the fixture policy with `list = "all"`: the shared
/// fixture default (`home`) denies cross-bundle listing, so tests
/// that enumerate peer bundles opt into the wider scope explicitly.
fn write_all_list_policies(fixture: &super::dispatch_fixtures::SendFixture) {
    std::fs::write(
        fixture._temporary.path().join("conf").join("policies.toml"),
        r#"
format-version = 1
default = "default"

[[policies]]
id = "default"

[policies.controls]
list = "all"
look = "self"
send = "home"
raww = "none"
"#,
    )
    .expect("write all-list policies file");
}

/// No selector means the requester's home bundle.
#[test]
fn home_bundle_enumerates_by_default() {
    let fixture = send_fixture("home");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_list(
        &fixture.runtime,
        &context,
        &wiring,
        list_op(None, None),
    );
    assert_eq!(
        list_bundle_id(response),
        "party",
        "absent selector lists the home bundle"
    );
}

/// An explicit bundle enumerates cross-bundle: the requester's list
/// control (here widened to `all`, since the fixture default `home`
/// scope denies cross-bundle listing) resolves in the home dispatch
/// bundle, not the peer.
#[test]
fn explicit_bundle_enumerates_cross_bundle() {
    let fixture = send_fixture("home");
    write_all_list_policies(&fixture);
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_list(
        &fixture.runtime,
        &context,
        &wiring,
        list_op(Some("other"), None),
    );
    assert_eq!(
        list_bundle_id(response),
        "other",
        "explicit bundles enumerate peer bundles"
    );
}

/// The operation bundle selects the default bundle to enumerate.
#[test]
fn operation_bundle_selects_default_enumerate() {
    let fixture = send_fixture("home");
    write_all_list_policies(&fixture);
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_list(
        &fixture.runtime,
        &context,
        &wiring,
        list_op(None, Some("other")),
    );
    assert_eq!(
        list_bundle_id(response),
        "other",
        "operation bundle is the default enumerate scope"
    );
}

/// An explicit enumerate bundle wins over a conflicting operation
/// bundle: the parameter is only the default scope.
#[test]
fn explicit_enumerate_wins_over_conflicting_operation_bundle() {
    let fixture = send_fixture("home");
    write_all_list_policies(&fixture);
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_list(
        &fixture.runtime,
        &context,
        &wiring,
        list_op(Some("other"), Some("party")),
    );
    assert_eq!(
        list_bundle_id(response),
        "other",
        "explicit enumerate beats the operation bundle"
    );
}

/// The fixture default `home` scope denies cross-bundle listing with
/// the spine's structured denial, pinning that the positive tests
/// above exercise a granted scope rather than an unchecked path.
#[test]
fn default_home_scope_denies_cross_bundle_list() {
    let fixture = send_fixture("home");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_list(
        &fixture.runtime,
        &context,
        &wiring,
        list_op(Some("other"), None),
    );
    let RelayResponse::Error { error } = response else {
        panic!("home-scoped cross-bundle list must fail, got {response:?}");
    };
    assert_eq!(error.code, "authorization_forbidden");
    let details = error.details.as_ref().expect("denial details");
    assert_eq!(
        details.get("capability").and_then(|v| v.as_str()),
        Some("list.read"),
        "denial names the list capability: {error:?}"
    );
    assert_eq!(
        details.get("namespace").and_then(|v| v.as_str()),
        Some("party"),
        "denial names the dispatch namespace: {error:?}"
    );
}

/// A home-scoped caller is denied the relay-wide registry: a valid
/// credential is not a grant, and no target bundle's policy is
/// borrowed.
#[test]
fn home_scoped_caller_is_denied_global_registry() {
    let fixture = send_fixture("home");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_list(
        &fixture.runtime,
        &context,
        &wiring,
        list_op(Some("GLOBAL"), None),
    );
    let RelayResponse::Error { error } = response else {
        panic!("home-scoped GLOBAL list must be refused, got {response:?}");
    };
    assert_eq!(error.code, "authorization_forbidden");
    let details = error.details.as_ref().expect("denial details");
    assert_eq!(
        details.get("capability").and_then(|v| v.as_str()),
        Some("list.read"),
        "denial names the list capability: {error:?}"
    );
    assert_eq!(
        details.get("namespace").and_then(|v| v.as_str()),
        Some("GLOBAL"),
        "denial names the relay-wide namespace: {error:?}"
    );
}

/// The operation-bundle slot shares the same gate: GLOBAL selected
/// there is refused identically, proving both selector slots funnel
/// through one authorization check.
#[test]
fn global_via_operation_bundle_is_denied_for_home_scope() {
    let fixture = send_fixture("home");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_list(
        &fixture.runtime,
        &context,
        &wiring,
        list_op(None, Some("GLOBAL")),
    );
    assert_eq!(
        list_error_code(response),
        "authorization_forbidden",
        "both selector slots share the GLOBAL gate"
    );
}

/// A relay-wide credential stays denied even when the default
/// preset is permissive: with `list = "all"` on default but no
/// operator binding for the GLOBAL principal, a fallback-to-preset
/// regression would wrongly allow this. The conservative default
/// governs unbound credentials instead.
#[test]
fn unbound_global_credential_denied_despite_permissive_default() {
    let fixture = send_fixture("home");
    let conf = fixture._temporary.path().join("conf");
    std::fs::write(
        conf.join("policies.toml"),
        r#"
format-version = 1
default = "default"

[[policies]]
id = "default"

[policies.controls]
list = "all"
look = "self"
send = "home"
raww = "none"
"#,
    )
    .expect("write permissive-default policies file");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "op@GLOBAL");
    let context = verified_context(&fixture.runtime, "op@GLOBAL", &psk);
    let response = dispatch_list(
        &fixture.runtime,
        &context,
        &wiring,
        list_op(Some("GLOBAL"), None),
    );
    assert_eq!(
        list_error_code(response),
        "authorization_forbidden",
        "permissive defaults must not leak to unbound credentials"
    );
}

/// A relay-wide credential without any local binding is denied: with
/// no users.toml declaration the conservative default governs, and it
/// does not reach the `all` tier.
#[test]
fn unbound_relay_wide_credential_is_denied_global_registry() {
    let fixture = send_fixture("home");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "op@GLOBAL");
    let context = verified_context(&fixture.runtime, "op@GLOBAL", &psk);
    let response = dispatch_list(
        &fixture.runtime,
        &context,
        &wiring,
        list_op(Some("GLOBAL"), None),
    );
    assert_eq!(
        list_error_code(response),
        "authorization_forbidden",
        "unbound credentials cannot read the registry"
    );
}

/// An authorized caller reads the relay-wide registry: with `list`
/// reaching `all` in the requester's home policy, the declared UI
/// principal registered offline appears as a not-ready entry.
#[test]
fn authorized_caller_reads_declared_registry_entry() {
    use agentmux::relay::register_configured_relay_wide_principals;

    let fixture = send_fixture("home");
    let conf = fixture._temporary.path().join("conf");
    std::fs::write(
        conf.join("policies.toml"),
        r#"
format-version = 1
default = "default"

[[policies]]
id = "default"

[policies.controls]
list = "all"
look = "self"
send = "home"
"#,
    )
    .expect("write all-list policies file");
    std::fs::write(
        conf.join("users.toml"),
        r#"
default-session = "op@GLOBAL"

[[sessions]]
id = "op@GLOBAL"
policy = "default"

[sessions.ui]
"#,
    )
    .expect("write users configuration");
    register_configured_relay_wide_principals(
        fixture.runtime.delivery_context(),
        fixture.runtime.configuration_roots(),
    )
    .expect("register declared relay-wide principals");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_list(
        &fixture.runtime,
        &context,
        &wiring,
        list_op(Some("GLOBAL"), None),
    );
    let RelayResponse::List { bundle, .. } = response else {
        panic!("authorized GLOBAL list must succeed, got {response:?}");
    };
    assert_eq!(bundle.id, "GLOBAL");
    let entry = bundle
        .principals
        .iter()
        .find(|principal| principal.id == "op@GLOBAL")
        .expect("declared entry is listed");
    assert!(!entry.ready, "offline declared entries list as not ready");
}

/// A relay-wide principal declared as a UI session lists a bundle:
/// `bare_session_id` preserves the canonical `@GLOBAL`
/// qualification, matching the users.toml-declared UI session ids the
/// socket path resolves.
#[test]
fn relay_wide_ui_session_lists_bundle() {
    let fixture = send_fixture("home");
    let conf = fixture._temporary.path().join("conf");
    std::fs::write(
        conf.join("policies.toml"),
        r#"
format-version = 1
default = "default"

[[policies]]
id = "default"

[policies.controls]
list = "home"
look = "self"
send = "home"
raww = "none"

[[policies]]
id = "operator"

[policies.controls]
list = "all"
look = "all"
send = "all"
raww = "all"
"#,
    )
    .expect("write policies with operator preset");
    std::fs::write(
        conf.join("users.toml"),
        r#"
default-session = "op@GLOBAL"

[[sessions]]
id = "op@GLOBAL"
policy = "operator"

[sessions.ui]
"#,
    )
    .expect("write users configuration");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "op@GLOBAL");
    let context = verified_context(&fixture.runtime, "op@GLOBAL", &psk);
    let response = dispatch_list(
        &fixture.runtime,
        &context,
        &wiring,
        list_op(Some("party"), None),
    );
    assert_eq!(
        list_bundle_id(response),
        "party",
        "declared UI sessions list bundles"
    );
}

/// A relay-wide requester without a selector is refused rather than
/// defaulted.
#[test]
fn relay_wide_requester_without_selector_is_rejected() {
    let fixture = send_fixture("home");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "op@GLOBAL");
    let context = verified_context(&fixture.runtime, "op@GLOBAL", &psk);
    let response = dispatch_list(
        &fixture.runtime,
        &context,
        &wiring,
        list_op(None, None),
    );
    assert_eq!(
        list_error_code(response),
        "validation_missing_routing_namespace",
        "relay-wide requests need an explicit routing namespace"
    );
}

/// Blank selectors are refused with the field-naming error.
#[test]
fn blank_enumerate_bundle_is_rejected() {
    let fixture = send_fixture("home");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_list(
        &fixture.runtime,
        &context,
        &wiring,
        list_op(Some("   "), None),
    );
    let RelayResponse::Error { error } = response else {
        panic!("blank selector must be refused, got {response:?}");
    };
    assert_eq!(error.code, "validation_invalid_params");
    assert_eq!(
        error.details.as_ref().and_then(|details| details
            .get("field")
            .and_then(|field| field.as_str())),
        Some("enumerate_bundle"),
        "refusal names the field: {error:?}"
    );
}

/// Session-scoped values are not bundle identifiers.
#[test]
fn session_scoped_enumerate_is_rejected() {
    let fixture = send_fixture("home");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_list(
        &fixture.runtime,
        &context,
        &wiring,
        list_op(Some("bravo@party"), None),
    );
    assert_eq!(
        list_error_code(response),
        "validation_invalid_params",
        "enumerate names a bundle, not a session target"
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
    let response = dispatch_list(
        &fixture.runtime,
        &context,
        &wiring,
        list_op(Some("nope"), None),
    );
    assert_eq!(
        list_error_code(response),
        "validation_unknown_bundle",
        "unconfigured bundles fail closed"
    );
}

/// Reserved namespaces stay unselectable.
#[test]
fn reserved_namespace_is_rejected() {
    let fixture = send_fixture("home");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_list(
        &fixture.runtime,
        &context,
        &wiring,
        list_op(Some("RELAY"), None),
    );
    assert_eq!(
        list_error_code(response),
        "validation_unsupported_namespace",
        "reserved namespaces stay unselectable"
    );
}

/// A wiring built for another runtime is refused before any list work.
#[test]
fn cross_runtime_wiring_is_refused() {
    let fixture = send_fixture("home");
    let other = send_fixture("home");
    let other_wiring = DispatchWiring::mirrored(&other.runtime, &[], true)
        .expect("mirror other domain wiring");
    let psk = provisioned_psk(&fixture.runtime, "alpha@party");
    let context = verified_context(&fixture.runtime, "alpha@party", &psk);
    let response = dispatch_list(
        &fixture.runtime,
        &context,
        &other_wiring,
        list_op(None, None),
    );
    assert_eq!(
        list_error_code(response),
        "validation_wiring_runtime_mismatch",
        "foreign wirings fail closed"
    );
}

/// A foreign verified context is rejected before any list work, even
/// with the dispatching runtime's own wiring on an otherwise passing
/// target.
#[test]
fn foreign_context_is_rejected_before_list() {
    let fixture = send_fixture("home");
    let other = send_fixture("home");
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirror domain wiring");
    let other_psk = provisioned_psk(&other.runtime, "alpha@party");
    let foreign = verified_context(&other.runtime, "alpha@party", &other_psk);
    let response = dispatch_list(
        &fixture.runtime,
        &foreign,
        &wiring,
        list_op(None, None),
    );
    assert_eq!(
        list_error_code(response),
        "validation_foreign_relay_instance",
        "foreign contexts fail before list dispatch"
    );
}
