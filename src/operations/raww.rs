//! Canonical `raww` operation: validated, principal-authorized raw
//! input delivery through the public relay dispatch spine.
//!
//! This moves the MCP `raww` handler body here: the same validation
//! order, the same inscription emission, and the same outcome
//! interpretation — minus association, which stays adapter-side.
//!
//! Available only under `experimental-public-send`, like the dispatch
//! boundary it calls.

use std::sync::Arc;

use serde_json::json;

use crate::relay::{
    DispatchWiring, RawwOperation, RelayResponse, RelayRuntime,
    VerifiedPrincipal, dispatch_raww,
};

use super::common::{emit_inscription_async, operation_bundle_for};
use super::error::OperationError;
use super::inputs::{BundleScope, RawwInput};
use super::outputs::RawwOutput;

/// Canonical `raww` operation: validated, principal-authorized raw
/// input delivery through the public relay dispatch spine.
///
/// Construct once per owning runtime from its sealed dispatch
/// wiring; invoke per verified principal and typed input. The struct
/// holds shared handles to runtime-owned relay machinery, not a
/// server: it cannot act without a per-invocation principal, and it
/// performs no authorization of its own beyond input validation —
/// relay remains the decision point.
#[derive(Clone)]
#[cfg(feature = "experimental-public-send")]
pub struct RawwTool {
    runtime: Arc<RelayRuntime>,
    wiring: DispatchWiring,
}

#[cfg(feature = "experimental-public-send")]
impl std::fmt::Debug for RawwTool {
    // Handles are never observable without acquiring them; formatting
    // under a held lock could deadlock a thread partway through an
    // inspect. Surface the structural placeholder only.
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.debug_struct("RawwTool").finish_non_exhaustive()
    }
}

#[cfg(feature = "experimental-public-send")]
impl RawwTool {
    /// Binds the operation to one owning runtime through previously
    /// installed domain wiring (serve clone, Backend once-per-runtime
    /// constructor, or the mirrored test path). No catalog or peer
    /// manager is accepted here: the pair arrives sealed inside the
    /// wiring, and mismatch with the runtime fails closed at
    /// dispatch via the brand check.
    pub fn new(runtime: Arc<RelayRuntime>, wiring: DispatchWiring) -> Self {
        Self { runtime, wiring }
    }

    /// Writes raw text directly to one target session's input —
    /// bypassing normal chat/message semantics — authorized by
    /// relay-verified principal context.
    ///
    /// Validation runs in handler order (target shape only; text
    /// emptiness is not validated, matching the MCP contract) before
    /// anything touches the relay. The relay request carries no
    /// caller correlation id; the caller-visible `request_id` is the
    /// input's echo, matching the MCP contract. Relay-authored
    /// denials enter the canonical error unchanged; an unexpected
    /// response variant is an internal failure. Delivery is
    /// asynchronous: the immediate outcome is a queued receipt, and
    /// the terminal outcome arrives out-of-band. Adapter
    /// socket-transport failures cannot arise: dispatch stays
    /// in-process and never touches the adapter's
    /// `RelayStreamSession`; outbound peer forwarding can still
    /// surface relay-authored peer socket/handshake errors, which
    /// enter the canonical error unchanged.
    pub async fn invoke(
        &self,
        principal: &VerifiedPrincipal,
        input: RawwInput,
    ) -> Result<RawwOutput, OperationError> {
        validate_raww(&input)?;
        emit_inscription_async(
            "mcp.tool.raww.request",
            json!({
                "namespace": principal.home_namespace(),
                "request_id": input.request_id,
                "target_session": input.target,
                "text_length": input.text.len(),
                "no_enter": input.no_enter,
            }),
        )
        .await;
        // Raww has no explicit bundle parameter (like its MCP
        // counterpart, which always binds the associated bundle):
        // bare targets fuse against the principal home, qualified
        // targets pass through. Relay-wide homes pass no bundle so
        // dispatch applies its unqualified-target rejection.
        let operation_bundle = operation_bundle_for(
            "raww",
            principal.home_namespace(),
            &BundleScope::Home,
        )?;
        let operation = RawwOperation {
            target_session: input.target.clone(),
            text: input.text.clone(),
            no_enter: input.no_enter,
            operation_bundle,
        };
        // The synchronous dispatch runs on the blocking pool so the
        // executor stays free; dropping the invoke future detaches
        // the waiter without recalling a dispatched raww.
        let runtime = Arc::clone(&self.runtime);
        let wiring = self.wiring.clone();
        let principal = principal.clone();
        let home_namespace = principal.home_namespace().to_string();
        let response = tokio::task::spawn_blocking(move || {
            dispatch_raww(&runtime, &principal, &wiring, operation)
        })
        .await
        .map_err(|source| {
            OperationError::new(
                "internal_unexpected_failure",
                "raww dispatch task failed to join",
                Some(json!({ "cause": source.to_string() })),
            )
        })?;
        match response {
            RelayResponse::Raww {
                schema_version,
                status,
                target_session,
                transport,
                request_id: _,
                message_id,
            } => {
                emit_inscription_async(
                    "mcp.tool.raww.success",
                    json!({
                        "namespace": home_namespace,
                        "status": status,
                        "target_session": target_session,
                        "transport": transport,
                    }),
                )
                .await;
                Ok(RawwOutput {
                    schema_version,
                    status,
                    target_session,
                    transport,
                    request_id: input.request_id,
                    message_id,
                })
            },
            RelayResponse::Error { error } => {
                emit_inscription_async(
                    "mcp.tool.raww.relay_error",
                    json!({
                        "code": error.code.clone(),
                        "message": error.message.clone(),
                        "details": error.details.clone(),
                    }),
                )
                .await;
                Err(OperationError::from_relay(&error))
            },
            other => {
                emit_inscription_async(
                    "mcp.tool.raww.unexpected_response",
                    json!({ "response": other }),
                )
                .await;
                Err(OperationError::new(
                    "internal_unexpected_failure",
                    "relay returned unexpected response variant",
                    Some(json!({ "response": other })),
                ))
            },
        }
    }
}

/// Handler-order validation on the typed input, with the exact code
/// and message the MCP handler produces today. Text emptiness has no
/// typed-input rejection — the contract leaves it unvalidated — and
/// unknown-field rejection stays at the JSON boundary in the adapter.
fn validate_raww(input: &RawwInput) -> Result<(), OperationError> {
    if input.target.trim().is_empty() {
        return Err(OperationError::new(
            "validation_unknown_target",
            "target_session must be non-empty",
            None,
        ));
    }
    Ok(())
}
