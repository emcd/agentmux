//! The Hello frame: verifying an identity, claiming the registry entry for
//! it (unless the client asked for transient, non-claiming delivery), and
//! recording what the rest of the connection is authorized to do.
//!
//! Everything a later request frame reads about who is connected is established
//! here, in [`ConnectionBinding`]. A Hello that cannot be verified, cannot claim
//! its identity, or cannot be given its post-registration snapshots ends the
//! connection rather than leaving it half-bound.

use std::io;

use serde_json::json;

use crate::configuration::SessionType;

use super::super::stream::{
    HelloFrame, OutgoingFrame, RegisterStreamOutcome, StreamRevokeSignal,
    build_transient_registration, register_stream, track_transient_waiter,
    untrack_transient_waiter, write_stream_frame_to_writer,
};
use super::super::{
    IdentityIntrospectRights, RelayResponse, SCHEMA_VERSION, handlers,
    relay_error,
};
use super::helpers::{
    check_transient_bundle_lifecycle, emit_registration_choices_snapshots,
    identity_claim_conflict_error, resolve_hello_binding,
};
use super::serve::{
    ConnectionBinding, FrameContext, FrameOutcome, RegistrationGuard,
};
use crate::relay::identity::{PrincipalType, classify_principal_id};
use crate::relay::test_hooks::{
    TransientHelloParkPoint, park_transient_hello_if_armed,
};
use crate::runtime::paths::BundleRuntimePaths;

/// Connection-level binding established from a verified Hello identity.
pub(super) struct HelloBinding {
    pub(super) session_type: SessionType,
    /// Canonical `principal_id` of the connecting principal; the registry key.
    pub(super) principal_id: String,
    /// Bound bundle for session principals; `None` for relay-wide principals,
    /// whose requests must carry an explicit target bundle.
    pub(super) bound_bundle: Option<BundleRuntimePaths>,
    /// Lifecycle epoch of the bound bundle read atomically with the lookup
    /// above; `None` for relay-wide principals. A bundle-scoped transient
    /// re-checks it before its first dispatch so a watcher unload/reload
    /// between Hello and dispatch cannot serve a dead generation.
    pub(super) bound_bundle_epoch: Option<u64>,
    /// True when a store-backed credential verified the identity; false for
    /// accepted socket-trust connections. Distinguishes authenticated senders
    /// from socket-trust ones for sender-attribution responses.
    pub(super) store_backed: bool,
    /// Hex SHA-256 of the presented credential for store-backed connections;
    /// `None` for socket-trust. Binds live ingress authorization to the exact
    /// credential this connection presented.
    pub(super) credential_hash: Option<String>,
    /// Introspection rights for an application principal; `None` for every
    /// other principal type. Recorded on the connection context so request
    /// dispatch can gate `IdentityIntrospect`.
    pub(super) introspect_rights: Option<IdentityIntrospectRights>,
}

/// Verifies a Hello, registers the stream under the resolved identity, and
/// records the resulting binding for every frame that follows.
pub(super) async fn handle_hello(
    hello: HelloFrame,
    frame: &FrameContext<'_>,
    guard: &mut RegistrationGuard,
    binding_state: &mut ConnectionBinding,
    revoke: &StreamRevokeSignal,
) -> Result<FrameOutcome, io::Error> {
    let writer = frame.writer;
    let bundle_catalog = &frame.context.bundle_catalog;
    let binding = match resolve_hello_binding(
        frame.configuration_roots,
        frame.state_root,
        bundle_catalog,
        frame.context.require_session_credentials,
        &hello,
    ) {
        Ok(binding) => binding,
        Err(error) => {
            write_stream_frame_to_writer(
                writer,
                OutgoingFrame::Response {
                    request_id: None,
                    response: &RelayResponse::Error { error },
                },
            )?;
            return Ok(FrameOutcome::Stop);
        },
    };
    // Verified `principal_id` of a store-backed connection; `None`
    // for socket-trust. Recorded on the registry entry so a
    // `change psk` rotation can find and revoke this connection.
    let connection_identity =
        binding.store_backed.then(|| hello.principal_id.clone());
    // Introspection scope of an application principal, recorded on
    // the registry entry so revocation fan-out can filter watching
    // hosts by scope; `None` for every other principal type.
    let connection_scope = binding
        .introspect_rights
        .as_ref()
        .and_then(|rights| rights.scope.clone());
    // A transient one-shot never contends for the live claim: it gets
    // an unregistered handle carrying the same verified attribution
    // instead of registering. Only session and relay-wide user
    // principals may go transient — the CLI one-shot shapes. Relay and
    // application principals always claim: peer-ingress scope tracking,
    // revocation fan-out, and introspect-rights carriage all depend on
    // the registry entry, and a transient channel for them would widen
    // the bypass beyond the asserted use.
    // Lock the connection's mode at the first hello: only a claiming
    // re-hello (no transient flag on a non-transient connection) is
    // accepted, preserving the legacy reconnect path unchanged below.
    // Any other repeat hello is refused for carrying or following a
    // transient flag — into transient, out of a transient
    // registration, or transient again, even for a principal that
    // would be ineligible and effectively claiming. Refusal leaves
    // the original registration untouched for normal drop-guard
    // cleanup, so a repeated flag can neither strand a live claim nor
    // smuggle a dispatch path past the transient limits.
    if let Some(existing) = guard.current() {
        let mode_change = existing.is_transient() || hello.transient;
        if mode_change {
            let error = relay_error(
                "validation_duplicate_hello",
                "connection already completed hello; open a new connection to change identity mode",
                Some(json!({
                    "principal_id": hello.principal_id,
                })),
            );
            write_stream_frame_to_writer(
                writer,
                OutgoingFrame::Response {
                    request_id: None,
                    response: &RelayResponse::Error { error },
                },
            )?;
            return Ok(FrameOutcome::Stop);
        }
    }
    let transient = transient_eligible(&hello.principal_id, hello.transient);
    if transient {
        let transient =
            build_transient_registration(hello.principal_id.as_str())?;
        // Deterministic ordering seam (tests only): when a park is armed
        // for this bundle, pause here - after the binding resolved, before
        // the waiter is published - so the test can complete the relevant
        // transition and prove the old binding cannot dispatch. Pure
        // rendezvous: the hook initiates nothing. Unarmed Hellos cost one
        // mutex probe.
        if let Some(namespace) = transient.namespace() {
            park_transient_hello_if_armed(
                frame.state_root.as_ref(),
                namespace,
                TransientHelloParkPoint::BeforeTrack,
            );
        }
        // Bundle-scoped transients hold no registry entry, so the
        // claim-based bundle eviction below would never match them - but
        // their Hello-time binding is stale after an unload/reload all the
        // same. Track the waiter so the watcher reaches them with the same
        // typed frame. Relay-wide transients carry no bundle binding and
        // resolve their target fresh per request, so they are not tracked.
        if let Some(namespace) = transient.namespace() {
            track_transient_waiter(
                frame.context.delivery_context(),
                transient.stream_id.as_str(),
                namespace,
                writer,
                revoke,
            );
        }
        // Re-check the lifecycle generation after publication: a transition
        // that completed while this Hello was in flight leaves a waiter the
        // sweep already missed, so refuse the old binding before ACK with
        // the typed transition disposition instead of parking an
        // undispatched claim. Track-then-check keeps every waiter visible to
        // a later sweep: a sweep landing between the two evicts the waiter
        // with its own typed frame, and this check refuses as well.
        if let Some(bound) = binding.bound_bundle.as_ref()
            && let Some(error) = check_transient_bundle_lifecycle(
                &frame.context.bundle_catalog,
                bound,
                binding.bound_bundle_epoch,
            )
        {
            untrack_transient_waiter(
                frame.context.delivery_context(),
                transient.stream_id.as_str(),
            );
            let error_response = RelayResponse::Error { error };
            write_stream_frame_to_writer(
                writer,
                OutgoingFrame::Response {
                    request_id: None,
                    response: &error_response,
                },
            )?;
            return Ok(FrameOutcome::Stop);
        }
        guard.set(frame.context.delivery_context(), transient);
    } else {
        match register_stream(
            frame.context.delivery_context(),
            binding.principal_id.as_str(),
            binding.session_type,
            writer.clone(),
            connection_identity.clone(),
            revoke.clone(),
            connection_scope,
        )? {
            RegisterStreamOutcome::Registered(value) => {
                guard.set(frame.context.delivery_context(), value);
            },
            RegisterStreamOutcome::IdentityClaimConflict {
                existing_connection_id,
            } => {
                let error = identity_claim_conflict_error(
                    &hello,
                    existing_connection_id,
                );
                write_stream_frame_to_writer(
                    writer,
                    OutgoingFrame::Response {
                        request_id: None,
                        response: &RelayResponse::Error { error },
                    },
                )?;
                return Ok(FrameOutcome::Stop);
            },
        }
    }
    write_stream_frame_to_writer(
        writer,
        OutgoingFrame::HelloAck {
            schema_version: SCHEMA_VERSION,
            principal_id: hello.principal_id.as_str(),
        },
    )?;
    // Registration-only replay: the snapshots below are routed by principal
    // through the registry to the *registered* connection, not to this
    // connection's writer. A transient Hello must not trigger them: with a
    // coexisting holder they would act on another stream's subscription,
    // sending an unsolicited reconnect snapshot plus pending replay even if
    // the transient never submits a request.
    if !transient
        && binding.session_type == SessionType::Ui
        && let Err(error) = emit_registration_choices_snapshots(
            frame.context.delivery_context(),
            frame.configuration_roots,
            bundle_catalog,
            &binding,
        )
    {
        write_stream_frame_to_writer(
            writer,
            OutgoingFrame::Response {
                request_id: None,
                response: &RelayResponse::Error { error },
            },
        )?;
        return Ok(FrameOutcome::Stop);
    }
    binding_state.authenticated_identity = connection_identity;
    // The identity the connection was admitted under, credential-backed or not.
    // Cross-relay forwarding attributes the origin from this, so a relay
    // accepting socket-trust still tells a peer who a message is from.
    binding_state.admitted_identity = Some(hello.principal_id.clone());
    binding_state.credential_hash = binding.credential_hash;
    binding_state.introspect_rights = binding.introspect_rights;
    binding_state.bound_bundle = binding.bound_bundle;
    binding_state.bound_bundle_epoch = binding.bound_bundle_epoch;
    // A trusted-host (application principal) receives an
    // `identity.snapshot` of the active principals within its scope
    // immediately after Hello, so it can seed its view without an
    // initial introspect round-trip. Other principal types carry no
    // introspect rights and get no snapshot.
    if let Some(rights) = binding_state.introspect_rights.as_ref() {
        match handlers::build_identity_snapshot_event(
            frame.state_root,
            hello.principal_id.as_str(),
            rights,
        ) {
            Ok(event) => write_stream_frame_to_writer(
                writer,
                OutgoingFrame::Event { event: &event },
            )?,
            Err(error) => {
                write_stream_frame_to_writer(
                    writer,
                    OutgoingFrame::Response {
                        request_id: None,
                        response: &RelayResponse::Error { error },
                    },
                )?;
                return Ok(FrameOutcome::Stop);
            },
        }
    }
    Ok(FrameOutcome::Next)
}

/// Whether a Hello may take the transient (non-claiming) path: the
/// caller asked for it and the principal is a session or relay-wide
/// user — the CLI one-shot shapes. Relay principals (peer-ingress
/// scope tracking) and application principals (revocation fan-out,
/// introspect rights) always go through the claiming path, even when
/// they ask for transient.
fn transient_eligible(principal_id: &str, requested: bool) -> bool {
    requested
        && matches!(
            classify_principal_id(principal_id),
            Some(PrincipalType::Session) | Some(PrincipalType::User)
        )
}

#[cfg(test)]
mod transient_hello_tests {
    use super::transient_eligible;

    #[test]
    fn session_and_user_principals_may_go_transient() {
        assert!(transient_eligible("alpha@party", true));
        assert!(transient_eligible("user@GLOBAL", true));
    }

    #[test]
    fn relay_and_application_principals_always_claim() {
        assert!(!transient_eligible("peer@RELAY", true));
        assert!(!transient_eligible("agent@EXTERNAL", true));
    }

    #[test]
    fn no_request_means_no_transient() {
        assert!(!transient_eligible("alpha@party", false));
        assert!(!transient_eligible("user@GLOBAL", false));
        assert!(!transient_eligible("peer@RELAY", false));
    }
}
