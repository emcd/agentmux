//! Stream-registry eviction helpers extracted from `stream/mod.rs`.
//!
//! Three `pub(crate)` entry points (`evict_streams_for_bundle`,
//! `notify_trusted_hosts_of_revocation`, `revoke_streams_for_identity`)
//! share the single private `evict_streams` selector-based core. The cluster
//! holds no internal state; it pulls registry snapshots under lock, drains
//! each target's writer, and signals the per-connection teardown.
//!
//! `EvictionScope` decides whether a matched entry is fully removed (used
//! on bundle unload/reload, when the configuration itself is gone) or only
//! detached from its dynamic stream state (used on credential revocation,
//! where the static bundle-runtime shell must persist for a reconnect).

use crate::relay::RelayResponse;
use crate::relay::delivery::DeliveryContext;
use crate::relay::identity::scope_permits;
use std::sync::Arc;

use super::{
    OutgoingFrame, RegistrationSource, RegistryEntry, RelayStreamEvent,
    SharedStreamWriter, StreamRevokeSignal, TransientWaiter, is_relay_wide,
    write_stream_frame_to_writer,
};

/// Whether to remove a matched entry entirely during eviction, or only detach
/// its dynamic stream state and keep any static bundle-runtime shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EvictionScope {
    /// Remove only purely dynamic (`Stream`-source) entries; keep bundle-runtime
    /// shells so the configured session can reconnect. Used by credential
    /// revocation.
    DropStreamSourceOnly,
    /// Remove every matched entry, static or dynamic. Used by bundle
    /// unload/reload, where the configuration itself is gone.
    DropEntry,
}

/// Tears down every live stream entry the `selector` matches, writing `response`
/// to each before signalling its read loop to close, then applies `removal` to
/// decide whether the entry is removed or only detached.
///
/// This is the single session-eviction mechanism shared by credential
/// revocation (matched by verified `authenticated_identity`) and bundle
/// unload/reload (matched by namespace). The dynamic stream state is detached
/// before the teardown signal fires so a reconnect is not wedged into an
/// identity-claim conflict against the dying connection. The connection's writer
/// task drains its queue (flushing the `response` frame) before exiting, so the
/// client observes the typed error frame ahead of EOF. Writers and teardown
/// signals are collected under the registry lock and acted on after it is
/// released. Returns the number of connections torn down.
fn evict_streams<F>(
    delivery: &Arc<DeliveryContext>,
    selector: F,
    response: &RelayResponse,
    removal: EvictionScope,
) -> usize
where
    F: Fn(&RegistryEntry) -> bool,
{
    let registry = delivery.stream_registry();
    let targets = {
        let Ok(mut entries) = registry.entries.lock() else {
            return 0;
        };
        let mut targets = Vec::new();
        let mut to_remove = Vec::new();
        for (key, entry) in entries.iter_mut() {
            if !selector(entry) {
                continue;
            }
            if let (Some(writer), Some(revoke)) =
                (entry.writer.clone(), entry.revoke.clone())
            {
                entry.clear_dynamic_state();
                targets.push((writer, revoke));
            }
            let remove = match removal {
                EvictionScope::DropEntry => true,
                EvictionScope::DropStreamSourceOnly => {
                    entry.source == RegistrationSource::Stream
                },
            };
            if remove {
                to_remove.push(key.clone());
            }
        }
        for key in to_remove {
            entries.remove(&key);
        }
        targets
    };
    let count = targets.len();
    for (writer, revoke) in targets {
        let _ = write_stream_frame_to_writer(
            &writer,
            OutgoingFrame::Response {
                request_id: None,
                response,
            },
        );
        revoke.notify_one();
    }
    count
}

/// Tears down every live stream whose verified `authenticated_identity` matches
/// `principal_id`. Used by `change psk` to revoke a rotated credential and by
/// `drop peer` to revoke a deleted one: a connection holding a credential the
/// store no longer honors is force-disconnected.
/// Socket-trust connections carry no `authenticated_identity` and are never
/// matched: they hold no credential to revoke. A bundle-runtime entry keeps its
/// static shell and a relay-wide entry is removed, in both cases.
///
/// The retained shell is configuration, not permission to return. After a
/// rotation the principal still exists, so it reconnects by presenting the new
/// credential. After a drop the record is gone, so nothing authenticates into
/// that shell: the removed credential fails Hello as unrecognized, and the shell
/// stays only because the bundle still declares the member. Returns the number
/// torn down.
pub(crate) fn revoke_streams_for_identity(
    delivery: &Arc<DeliveryContext>,
    principal_id: &str,
    response: &RelayResponse,
) -> usize {
    evict_streams(
        delivery,
        |entry| entry.authenticated_identity.as_deref() == Some(principal_id),
        response,
        EvictionScope::DropStreamSourceOnly,
    )
}

/// Tears down every live stream for `principal_id` except `exempt_stream_id`.
/// Self-rotation keeps its own claim so the response reaches it; any other
/// claiming holder is still revoked. A transient requester matches nothing,
/// so the coexisting holder is revoked. `None` exempts nothing.
pub(crate) fn revoke_streams_for_identity_except(
    delivery: &Arc<DeliveryContext>,
    principal_id: &str,
    response: &RelayResponse,
    exempt_stream_id: Option<&str>,
) -> usize {
    evict_streams(
        delivery,
        |entry| {
            entry.authenticated_identity.as_deref() == Some(principal_id)
                && !exempt_stream_id.is_some_and(|exempt| {
                    entry.stream_id.as_deref() == Some(exempt)
                })
        },
        response,
        EvictionScope::DropStreamSourceOnly,
    )
}

/// Evicts every registry entry in `namespace`. Used by the bundle file watcher
/// when a bundle is unloaded (file removed) or reloaded (file modified): each
/// connected session receives the supplied typed error frame
/// (`runtime_bundle_unloaded` / `runtime_bundle_reloaded`) ahead of EOF, and
/// both static and dynamic entries for the namespace are removed so a reload
/// recreates them from the current configuration. Relay-wide principals
/// (`@GLOBAL`/`@EXTERNAL`/`@RELAY`) live in their own reserved namespaces and are
/// never matched. Bundle-scoped transient waiters for the namespace are torn
/// down with the same frame: they hold no registry entry, but their Hello-time
/// binding is stale after the reload all the same. Returns the number of
/// connections torn down, claiming and transient combined.
pub(crate) fn evict_streams_for_bundle(
    delivery: &Arc<DeliveryContext>,
    namespace: &str,
    response: &RelayResponse,
) -> usize {
    evict_streams(
        delivery,
        |entry| entry.namespace == namespace,
        response,
        EvictionScope::DropEntry,
    ) + evict_transient_waiters_for_bundle(delivery, namespace, response)
}

/// Tears down every tracked transient waiter bound to `namespace`, delivering
/// the same typed frame claiming connections receive. Returns the number
/// torn down.
fn evict_transient_waiters_for_bundle(
    delivery: &Arc<DeliveryContext>,
    namespace: &str,
    response: &RelayResponse,
) -> usize {
    let targets = {
        let registry = delivery.stream_registry();
        let Ok(mut waiters) = registry.transient_waiters.lock() else {
            return 0;
        };
        let mut targets = Vec::new();
        waiters.retain(|_, waiter: &mut TransientWaiter| {
            if waiter.namespace == namespace {
                targets.push((waiter.writer.clone(), waiter.revoke.clone()));
                false
            } else {
                true
            }
        });
        targets
    };
    let count = targets.len();
    for (writer, revoke) in targets {
        let _ = write_stream_frame_to_writer(
            &writer,
            OutgoingFrame::Response {
                request_id: None,
                response,
            },
        );
        revoke.notify_one();
    }
    count
}

/// Tracks a bundle-scoped transient connection for bundle lifecycle eviction.
/// The waiter carries the writer and teardown signal the registry entry would
/// have held, so an unload/reload reaches the connection with the same typed
/// frame. Relay-wide transients carry no bundle binding and are never tracked.
/// Overwrites any prior waiter for the same stream id.
pub(crate) fn track_transient_waiter(
    delivery: &Arc<DeliveryContext>,
    stream_id: &str,
    namespace: &str,
    writer: &SharedStreamWriter,
    revoke: &StreamRevokeSignal,
) {
    let registry = delivery.stream_registry();
    if let Ok(mut waiters) = registry.transient_waiters.lock() {
        waiters.insert(
            stream_id.to_string(),
            TransientWaiter {
                namespace: namespace.to_string(),
                writer: writer.clone(),
                revoke: revoke.clone(),
            },
        );
    }
}

/// Drops a transient waiter, e.g. when its connection tears down normally. A
/// missing entry is not an error: eviction may have removed it first.
pub(crate) fn untrack_transient_waiter(
    delivery: &Arc<DeliveryContext>,
    stream_id: &str,
) {
    let registry = delivery.stream_registry();
    if let Ok(mut waiters) = registry.transient_waiters.lock() {
        waiters.remove(stream_id);
    }
}

/// Fans an `identity.revoked` event out to every live trusted-host (application
/// principal) connection whose registered scope covers `revoked_principal_id`.
///
/// The revoked principal's own session is torn down separately by
/// [`revoke_streams_for_identity`]; this is the notification to *watching*
/// hosts so they can drop any cached view of the revoked identity. Only entries
/// carrying a scope are considered, and `scope` is set only for application
/// principals, so non-host connections are skipped (a `None` scope is
/// fail-closed in [`scope_permits`]). The per-recipient event is cloned with
/// `target_session` rewritten to the recipient host's principal id, matching the
/// relay-wide event convention used by the snapshot. Writers are collected under
/// the registry lock and written after it is released. Returns the number of
/// hosts notified.
pub(crate) fn notify_trusted_hosts_of_revocation(
    delivery: &Arc<DeliveryContext>,
    revoked_principal_id: &str,
    template: &RelayStreamEvent,
) -> usize {
    let registry = delivery.stream_registry();
    let targets = {
        let Ok(entries) = registry.entries.lock() else {
            return 0;
        };
        let mut targets = Vec::new();
        for entry in entries.values() {
            let Some(writer) = entry.writer.clone() else {
                continue;
            };
            if !scope_permits(entry.scope.as_deref(), revoked_principal_id) {
                continue;
            };
            if !is_relay_wide(entry.principal_class) {
                continue;
            };
            targets.push((writer, entry.principal_id.clone()));
        }
        targets
    };
    let count = targets.len();
    for (writer, host_principal_id) in targets {
        let mut event = template.clone();
        event.target_session = host_principal_id;
        let _ = write_stream_frame_to_writer(
            &writer,
            OutgoingFrame::Event { event: &event },
        );
    }
    count
}
