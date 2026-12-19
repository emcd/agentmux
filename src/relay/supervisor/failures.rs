//! Typed launch and wire failures in the transport failure shape.
//!
//! Every failure the supervisor originates — locally for launch faults
//! where no child wire exists yet, or for binding/marshal faults on the
//! wire — uses [`TransportError`] with a relay-namespaced code, a human
//! reason, and optional details. Launch failures distinguish permanent
//! causes (missing binary, denied exec: retry cannot help) from
//! transient ones (everything else: retry may help), mirroring the
//! ordered-lifecycle rule that permanent bootstrap failures carry a
//! no-retry code.

use serde_json::{Value, json};

use crate::transports::TransportError;

/// A relay-authored failure code: `relay.*` namespace, never collided
/// with adapter-authored codes by construction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransportFailure {
    pub code: String,
    pub reason: String,
    pub details: Option<Value>,
}

impl TransportFailure {
    fn named(
        code: &str,
        reason: impl Into<String>,
        details: Option<Value>,
    ) -> Self {
        Self {
            code: code.to_string(),
            reason: reason.into(),
            details,
        }
    }

    pub fn launch_permanent(
        reason: impl Into<String>,
        details: Option<Value>,
    ) -> Self {
        Self::named("relay.launch_permanent", reason, details)
    }

    pub fn launch_transient(
        reason: impl Into<String>,
        details: Option<Value>,
    ) -> Self {
        Self::named("relay.launch_transient", reason, details)
    }

    pub fn version_skew(
        reason: impl Into<String>,
        details: Option<Value>,
    ) -> Self {
        Self::named("relay.version_skew", reason, details)
    }

    pub fn latency_declaration(
        reason: impl Into<String>,
        details: Option<Value>,
    ) -> Self {
        Self::named("relay.validation_latency_declaration", reason, details)
    }

    pub fn negotiation(
        reason: impl Into<String>,
        details: Option<Value>,
    ) -> Self {
        Self::named("relay.negotiation", reason, details)
    }

    /// An adapter-originated contract refusal: the adapter's own
    /// namespaced code rides verbatim (adapter codes never collide
    /// with `relay.*` by construction of the wire vocabulary).
    pub(crate) fn from_adapter_code(
        code: String,
        reason: String,
        details: Option<Value>,
    ) -> Self {
        Self::named(&code, reason, details)
    }

    pub fn binding(reason: impl Into<String>, details: Option<Value>) -> Self {
        Self::named("relay.binding", reason, details)
    }

    pub fn framing(reason: impl Into<String>, details: Option<Value>) -> Self {
        Self::named("relay.framing", reason, details)
    }

    pub fn membership(
        reason: impl Into<String>,
        details: Option<Value>,
    ) -> Self {
        Self::named("relay.membership", reason, details)
    }

    pub fn backpressure(bound: &str, reason: impl Into<String>) -> Self {
        Self::named(
            "relay.backpressure",
            reason,
            Some(json!({ "bound": bound })),
        )
    }

    pub fn scope(reason: impl Into<String>, details: Option<Value>) -> Self {
        Self::named("relay.scope", reason, details)
    }

    pub fn superseded_generation(
        reason: impl Into<String>,
        details: Option<Value>,
    ) -> Self {
        Self::named("relay.superseded_generation", reason, details)
    }

    pub fn persistence_retention_full(
        reason: impl Into<String>,
        details: Option<Value>,
    ) -> Self {
        Self::named("relay.persistence_retention_full", reason, details)
    }

    pub fn shutdown(reason: impl Into<String>) -> Self {
        Self::named("relay.shutdown", reason, None)
    }

    /// Whether the supervisor may retry the operation that produced
    /// this failure. Permanent launch faults and version skew never
    /// clear on retry; everything else may.
    pub fn is_permanent(&self) -> bool {
        matches!(
            self.code.as_str(),
            "relay.launch_permanent" | "relay.version_skew"
        )
    }
}

impl From<TransportFailure> for TransportError {
    fn from(failure: TransportFailure) -> Self {
        Self {
            code: failure.code,
            reason: failure.reason,
            details: failure.details,
        }
    }
}

/// Classifies a spawn `io::Error` as permanent (missing binary,
/// denied exec — retry cannot help) or transient (everything else).
/// Mirrors the ACP bootstrap rule so both supervised children answer
/// the same way.
pub fn classify_spawn_error(error: &std::io::Error) -> TransportFailure {
    use std::io::ErrorKind::{NotFound, PermissionDenied};
    let detail = json!({ "os": error.to_string() });
    match error.kind() {
        NotFound => TransportFailure::launch_permanent(
            "adapter executable not found",
            Some(detail),
        ),
        PermissionDenied => TransportFailure::launch_permanent(
            "adapter executable denied exec",
            Some(detail),
        ),
        _ => TransportFailure::launch_transient(
            "adapter spawn failed transiently",
            Some(detail),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permanent_launch_is_no_retry() {
        let failure = TransportFailure::launch_permanent("gone", None);
        assert!(failure.is_permanent());
        assert_eq!(failure.code, "relay.launch_permanent");
    }

    #[test]
    fn transient_launch_may_retry() {
        let failure = TransportFailure::launch_transient("busy", None);
        assert!(!failure.is_permanent());
    }

    #[test]
    fn version_skew_is_no_retry() {
        let failure = TransportFailure::version_skew("major 9", None);
        assert!(failure.is_permanent());
    }

    #[test]
    fn backpressure_names_the_bound() {
        let failure =
            TransportFailure::backpressure("submits", "at cap".to_string());
        assert_eq!(failure.code, "relay.backpressure");
        assert_eq!(
            failure.details,
            Some(json!({ "bound": "submits" })),
            "exhausted bound travels in details",
        );
    }

    #[test]
    fn missing_binary_classifies_permanent() {
        let error = std::io::Error::new(std::io::ErrorKind::NotFound, "nope");
        let failure = classify_spawn_error(&error);
        assert_eq!(failure.code, "relay.launch_permanent");
        assert!(failure.is_permanent());
    }

    #[test]
    fn denied_exec_classifies_permanent() {
        let error =
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, "nope");
        assert!(classify_spawn_error(&error).is_permanent());
    }

    #[test]
    fn busy_loop_classifies_transient() {
        let error =
            std::io::Error::new(std::io::ErrorKind::ResourceBusy, "txt busy");
        let failure = classify_spawn_error(&error);
        assert_eq!(failure.code, "relay.launch_transient");
        assert!(!failure.is_permanent());
    }

    #[test]
    fn failure_converts_to_transport_error_shape() {
        let error: TransportError =
            TransportFailure::scope("wrong target", None).into();
        assert_eq!(error.code, "relay.scope");
        assert_eq!(error.reason, "wrong target");
    }
}
