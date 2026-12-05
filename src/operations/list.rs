//! Canonical `list` (principals) operation: validated,
//! principal-authorized session-principal enumeration through the
//! public relay dispatch spine.
//!
//! This moves the MCP `list principals` local body here: the same
//! validation order, the same inscription emission, and the same
//! outcome interpretation — minus association, which stays
//! adapter-side.
//!
//! Available only under `experimental-public-send`, like the dispatch
//! boundary it calls.

use std::sync::Arc;

use serde_json::json;

use crate::relay::{
    DispatchWiring, ListOperation, RelayResponse, RelayRuntime,
    VerifiedPrincipal, dispatch_list, preflight_list_dispatch,
};

use super::common::{emit_inscription_async, operation_bundle_for};
use super::error::OperationError;
use super::inputs::{BundleScope, ListPrincipalsInput};
use super::outputs::ListPrincipalsOutput;

/// Canonical `list` operation: validated, principal-authorized
/// session-principal enumeration through the public relay dispatch
/// spine.
///
/// Construct once per owning runtime from its sealed dispatch
/// wiring; invoke per verified principal and typed input. The struct
/// holds shared handles to runtime-owned relay machinery, not a
/// server: it cannot act without a per-invocation principal, and it
/// performs no authorization of its own beyond input validation —
/// relay remains the decision point.
///
/// Scope selects the enumeration: `Home` resolves into the
/// principal-home bundle, `Named` enumerates it (`GLOBAL` reads the
/// relay-wide registry in either position), and `All` fans out over
/// every configured bundle in identifier order. Every local scope
/// closes with the registry view through the reviewed relay gate,
/// like the adapter assembly: a caller without the registry grant
/// is denied with the gate's explicit refusal rather than served a
/// partial listing. Foreign-relay discovery stays adapter-side: any
/// set `relay` selector is rejected here because no public dispatch
/// path expresses it.
#[derive(Clone)]
#[cfg(feature = "experimental-public-send")]
pub struct ListTool {
    runtime: Arc<RelayRuntime>,
    wiring: DispatchWiring,
}

#[cfg(feature = "experimental-public-send")]
impl std::fmt::Debug for ListTool {
    // Handles are never observable without acquiring them; formatting
    // under a held lock could deadlock a thread partway through an
    // inspect. Surface the structural placeholder only.
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.debug_struct("ListTool").finish_non_exhaustive()
    }
}

#[cfg(feature = "experimental-public-send")]
impl ListTool {
    /// Binds the operation to one owning runtime through previously
    /// installed domain wiring (serve clone, Backend once-per-runtime
    /// constructor, or the mirrored test path). No catalog or peer
    /// manager is accepted here: the pair arrives sealed inside the
    /// wiring, and mismatch with the runtime fails closed at
    /// dispatch via the brand check.
    pub fn new(runtime: Arc<RelayRuntime>, wiring: DispatchWiring) -> Self {
        Self { runtime, wiring }
    }

    /// Enumerates session principals for the selected scope,
    /// authorized by relay-verified principal context.
    ///
    /// Validation runs first (foreign-relay rejection) before
    /// anything touches the relay. The synchronous dispatches run on
    /// the blocking pool so the executor stays free; dropping the
    /// invoke future detaches the waiter without recalling a
    /// dispatched list. The `All` fan-out establishes relay-owned
    /// brand/context/ingress preflight before reading bundle
    /// configuration, so a broken membership read can never mask an
    /// invalid context or a relay ingress. Named selectors are trimmed to their effective form,
    /// matching the adapter boundary, and the same effective
    /// selector feeds dispatch, de-duplication, and inscriptions. Relay-authored denials
    /// enter the canonical error unchanged; an unexpected response
    /// variant is an internal failure. No peer forwarding exists on
    /// this path: the relay selector is rejected up front and
    /// dispatch stays in-process, never touching the adapter's
    /// `RelayStreamSession`.
    pub async fn invoke(
        &self,
        principal: &VerifiedPrincipal,
        input: ListPrincipalsInput,
    ) -> Result<ListPrincipalsOutput, OperationError> {
        validate_list(&input)?;
        let namespace = normalize_scope(&input.namespace);
        let requested = requested_namespace(&namespace);
        emit_inscription_async(
            "mcp.tool.list.request",
            json!({
                "requester_session": principal.principal_id(),
                "command": "principals",
                "namespace": requested,
            }),
        )
        .await;
        // The synchronous dispatches run on the blocking pool so the
        // executor stays free; dropping the invoke future detaches
        // the waiter without recalling a dispatched list.
        let runtime = Arc::clone(&self.runtime);
        let wiring = self.wiring.clone();
        let principal = principal.clone();
        let home_namespace = principal.home_namespace().to_string();
        let success_namespace = requested_namespace(&namespace);
        let responses = tokio::task::spawn_blocking(move || {
            dispatch_scoped_list(
                &runtime,
                &principal,
                &wiring,
                &home_namespace,
                &namespace,
            )
        })
        .await
        .map_err(|source| {
            OperationError::new(
                "internal_unexpected_failure",
                "list dispatch task failed to join",
                Some(json!({ "cause": source.to_string() })),
            )
        })??;
        let mut bundles = Vec::with_capacity(responses.len());
        let mut schema_version = String::new();
        for response in responses {
            match response {
                RelayResponse::List {
                    schema_version: version,
                    bundle,
                } => {
                    if schema_version.is_empty() {
                        schema_version = version;
                    }
                    bundles.push(bundle);
                },
                RelayResponse::Error { error } => {
                    emit_inscription_async(
                        "mcp.tool.list.relay_error",
                        json!({
                            "code": error.code.clone(),
                            "message": error.message.clone(),
                            "details": error.details.clone(),
                        }),
                    )
                    .await;
                    return Err(OperationError::from_relay(&error));
                },
                other => {
                    emit_inscription_async(
                        "mcp.tool.list.unexpected_response",
                        json!({ "response": other }),
                    )
                    .await;
                    return Err(OperationError::new(
                        "internal_unexpected_failure",
                        "relay returned unexpected response variant",
                        Some(json!({ "response": other })),
                    ));
                },
            }
        }
        emit_inscription_async(
            "mcp.tool.list.success",
            json!({
                "namespace": success_namespace,
                "bundle_count": bundles.len(),
            }),
        )
        .await;
        Ok(ListPrincipalsOutput {
            schema_version,
            bundles,
            relay: None,
        })
    }
}

/// Handler-order validation on the typed input. Any set relay
/// selector names foreign-relay discovery, which has no public
/// dispatch path and stays adapter-side; it is rejected here rather
/// than silently degraded to a local enumeration. Blank values are
/// refused exactly like concrete aliases: the mapping layer
/// normalizes them away, so a direct caller presenting one is
/// asserting a foreign path either way.
fn validate_list(input: &ListPrincipalsInput) -> Result<(), OperationError> {
    if let Some(relay) = input.relay.as_deref() {
        return Err(OperationError::new(
            "validation_invalid_arguments",
            "list foreign-relay discovery is not supported by the canonical operation: omit relay",
            Some(json!({ "relay": relay })),
        ));
    }
    Ok(())
}

/// Trims a named selector to its effective form, matching the
/// adapter boundary (which trims at parse) and the dispatch layer
/// (which trims at resolve). The same effective selector feeds
/// dispatch, registry de-duplication, and inscriptions, so a padded
/// `" GLOBAL "` reads the registry exactly once and inscribes as
/// `"GLOBAL"`.
fn normalize_scope(scope: &BundleScope) -> BundleScope {
    match scope {
        BundleScope::Named(name) => {
            BundleScope::Named(name.trim().to_string())
        },
        BundleScope::Home => BundleScope::Home,
        BundleScope::All => BundleScope::All,
    }
}

/// Renders the requested selector for inscription fields, matching
/// the adapter's `namespace` semantics: absent for the home default,
/// the concrete name, or `"*"` for the fan-out.
fn requested_namespace(scope: &BundleScope) -> Option<String> {
    match scope {
        BundleScope::Home => None,
        BundleScope::All => Some("*".to_string()),
        BundleScope::Named(name) => Some(name.clone()),
    }
}

/// The relay-wide registry as an explicit dispatch operation: the
/// fan-out and single-scope closures below share it, and the
/// registry gate inside dispatch applies every time.
#[cfg(feature = "experimental-public-send")]
fn registry_operation() -> ListOperation {
    ListOperation {
        enumerate_bundle: Some("GLOBAL".to_string()),
        operation_bundle: None,
    }
}

/// Runs the scoped enumeration through the sealed dispatch: one
/// bundle response plus the registry closure for `Home`/`Named`,
/// one response per configured bundle plus the registry for `All`.
/// The first relay-authored error aborts the sequence, mirroring
/// the adapter assembly's propagation; the caller interprets each
/// response with outcome inscriptions.
///
/// The `All` fan-out runs relay-owned brand/context/ingress preflight
/// before reading bundle configuration, so a broken membership read
/// can never mask an invalid context or a relay ingress; every enumeration then
/// samples in identifier order with the registry gated and
/// dispatched last.
#[cfg(feature = "experimental-public-send")]
fn dispatch_scoped_list(
    runtime: &Arc<RelayRuntime>,
    principal: &VerifiedPrincipal,
    wiring: &DispatchWiring,
    home_namespace: &str,
    namespace: &BundleScope,
) -> Result<Vec<RelayResponse>, OperationError> {
    match namespace {
        BundleScope::Home => {
            let operation_bundle =
                operation_bundle_for("list", home_namespace, namespace)?;
            let operation = ListOperation {
                enumerate_bundle: None,
                operation_bundle,
            };
            let response =
                dispatch_list(runtime, principal, wiring, operation);
            if matches!(response, RelayResponse::Error { .. }) {
                return Ok(vec![response]);
            }
            let registry = dispatch_list(
                runtime,
                principal,
                wiring,
                registry_operation(),
            );
            Ok(vec![response, registry])
        },
        BundleScope::Named(name) => {
            let operation = ListOperation {
                enumerate_bundle: Some(name.clone()),
                operation_bundle: None,
            };
            let response =
                dispatch_list(runtime, principal, wiring, operation);
            if matches!(response, RelayResponse::Error { .. }) {
                return Ok(vec![response]);
            }
            if name == "GLOBAL" {
                // The primary enumeration already read the registry;
                // the closure would duplicate the gated read.
                return Ok(vec![response]);
            }
            let registry = dispatch_list(
                runtime,
                principal,
                wiring,
                registry_operation(),
            );
            Ok(vec![response, registry])
        },
        BundleScope::All => {
            // Relay-owned preflight first: brand, context, and
            // ingress errors precede the configuration load, and
            // every enumeration below samples after it, in
            // identifier order with the registry gated and
            // dispatched last. Each dispatch retains its full
            // checks.
            if let Err(error) =
                preflight_list_dispatch(runtime, principal, wiring)
            {
                return Ok(vec![RelayResponse::Error { error }]);
            }
            let memberships = load_membership_names(runtime)?;
            let mut responses =
                Vec::with_capacity(memberships.len().saturating_add(1));
            for name in &memberships {
                let operation = ListOperation {
                    enumerate_bundle: Some(name.clone()),
                    operation_bundle: None,
                };
                let response =
                    dispatch_list(runtime, principal, wiring, operation);
                let halted = matches!(response, RelayResponse::Error { .. });
                responses.push(response);
                if halted {
                    return Ok(responses);
                }
            }
            let registry = dispatch_list(
                runtime,
                principal,
                wiring,
                registry_operation(),
            );
            responses.push(registry);
            Ok(responses)
        },
    }
}

/// Reads the configured bundle membership names for the `All`
/// fan-out. Runs after relay-owned preflight by construction: every
/// caller dispatches first and loads second.
#[cfg(feature = "experimental-public-send")]
fn load_membership_names(
    runtime: &Arc<RelayRuntime>,
) -> Result<Vec<String>, OperationError> {
    let memberships = crate::configuration::load_bundle_group_memberships(
        runtime.configuration_roots(),
    )
    .map_err(|source| {
        OperationError::new(
            "validation_invalid_arguments",
            "failed to load bundle group memberships",
            Some(json!({ "cause": source.to_string() })),
        )
    })?;
    Ok(memberships
        .into_iter()
        .map(|membership| membership.bundle_name)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The inscription namespace is the requested selector, never the
    /// caller home: absent for the home default, the concrete name,
    /// or `"*"` for the fan-out. Cross-bundle `Named` discriminates
    /// home from selector; the mapping is crate-private by design
    /// and invisible in the public outcome, so this single-table
    /// test is the sanctioned seam.
    #[test]
    fn inscription_namespace_is_requested_selector() {
        assert_eq!(requested_namespace(&BundleScope::Home), None);
        assert_eq!(
            requested_namespace(&BundleScope::All),
            Some("*".to_string())
        );
        assert_eq!(
            requested_namespace(&BundleScope::Named("other".to_string())),
            Some("other".to_string())
        );
        assert_eq!(
            requested_namespace(&BundleScope::Named("GLOBAL".to_string())),
            Some("GLOBAL".to_string())
        );
        // Normalization feeds the mapping above: padded selectors
        // trim to their effective form before dispatch,
        // de-duplication, and inscription.
        assert_eq!(
            normalize_scope(&BundleScope::Named(" GLOBAL ".to_string())),
            BundleScope::Named("GLOBAL".to_string())
        );
        assert_eq!(
            normalize_scope(&BundleScope::Named("other".to_string())),
            BundleScope::Named("other".to_string())
        );
        assert_eq!(normalize_scope(&BundleScope::Home), BundleScope::Home);
        assert_eq!(normalize_scope(&BundleScope::All), BundleScope::All);
    }
}
