//! Public relay dispatch handlers: typed operations over verified principal
//! context, routing through the same authorize-and-route spine as the
//! socket transport. Sends additionally admit and publish through the
//! admission ledger; look reads a snapshot and does not admit.
//!
//! Each handler validates its context through [`check_context`], fuses
//! bare targets against the explicit operation bundle and the principal
//! home, and delegates to the internal routed handlers. Relay ingress
//! stays on the socket transport until the adapter cutover; the
//! registration-minted branch lands with its own generation-bound
//! validation.

use uuid::Uuid;

#[cfg(feature = "experimental-public-send")]
use super::catalog::BundleCatalog;
#[cfg(feature = "experimental-public-send")]
use super::configuration::PeerConfiguration;
use super::identity::{PrincipalType, bare_session_id, classify_principal_id};
use super::peer_connection::PeerConnectionManager;
use super::runtime::{RelayRuntime, VerifiedPrincipal, check_context};
#[cfg(feature = "experimental-public-send")]
use super::runtime_domains::{domain_live_pair, register_domain_pair};

/// Typed send operation for public dispatch: targets, message, broadcast
/// flag, and the explicit operation-bundle parameter driving bare-target
/// fusion and broadcast scope. The sender is the verified context itself,
/// never a wire field; relay ingress stays on the socket path.
#[derive(Clone, Debug)]
#[cfg(feature = "experimental-public-send")]
pub struct SendOperation {
    /// Raw targets as named by the caller; bare names fuse against the
    /// operation bundle, then the principal home.
    pub targets: Vec<String>,
    /// The message payload.
    pub message: String,
    /// Fan-out to the operation-bundle scope instead of named targets.
    /// Requires the operation-bundle parameter for every principal kind.
    pub broadcast: bool,
    /// Explicit default namespace for bare targets and broadcast scope.
    pub operation_bundle: Option<String>,
}

/// Typed look operation for public dispatch: a single target session,
/// an optional snapshot window, and the explicit operation-bundle
/// parameter driving bare-target fusion. The requester is the verified
/// context itself, never a wire field; relay ingress stays on the
/// socket path.
#[derive(Clone, Debug)]
#[cfg(feature = "experimental-public-send")]
pub struct LookOperation {
    /// Raw target session as named by the caller; a bare name fuses
    /// against the operation bundle, then the principal home.
    pub target_session: String,
    /// Snapshot window size (contract range 1..=1000); the spine
    /// applies the transport default when absent.
    pub lines: Option<usize>,
    /// Entries to skip from the newest end before the tail-N window.
    pub offset: Option<usize>,
    /// Explicit default namespace for a bare target session.
    pub operation_bundle: Option<String>,
}

/// Typed raww operation for public dispatch: a single target session,
/// raw text, and the explicit operation-bundle parameter driving
/// bare-target fusion. The requester is the verified context itself,
/// never a wire field; relay ingress stays on the socket path.
#[derive(Clone, Debug)]
#[cfg(feature = "experimental-public-send")]
pub struct RawwOperation {
    /// Raw target session as named by the caller; a bare name fuses
    /// against the operation bundle, then the principal home.
    pub target_session: String,
    /// Raw text written to the target's input.
    pub text: String,
    /// Suppress the trailing Enter after dispatch.
    pub no_enter: bool,
    /// Explicit default namespace for a bare target session.
    pub operation_bundle: Option<String>,
}

/// Which bundle a public list enumerates: the relay-wide registry or
/// one configured bundle by name.
#[derive(Clone, Debug)]
#[cfg(feature = "experimental-public-send")]
enum ListEnumerate {
    Global,
    Bundle(String),
}

/// Typed list operation for public dispatch: which bundle to enumerate
/// and the explicit operation-bundle parameter selecting the default
/// bundle. The requester is the verified context itself, never a wire
/// field; relay ingress stays on the socket path.
///
/// Bundle identifiers are already fully qualified (they cannot carry a
/// namespace suffix), so the operation bundle does not fuse names the
/// way it does for session targets: it selects the default bundle to
/// enumerate when `enumerate_bundle` is absent. `"GLOBAL"` selects the
/// relay-wide registry in either position.
#[derive(Clone, Debug)]
#[cfg(feature = "experimental-public-send")]
pub struct ListOperation {
    /// Bundle to enumerate; absent means the operation bundle, then the
    /// requester's home bundle.
    pub enumerate_bundle: Option<String>,
    /// Default bundle to enumerate when `enumerate_bundle` is absent.
    pub operation_bundle: Option<String>,
}

/// The domain-bound dispatch pair for public operations: the shared catalog and
/// peer manager a runtime's dispatch resolves through, stapled to the
/// owning delivery state.
///
/// Fields are private and there are exactly two constructors, both of
/// which source the pair instead of accepting one: [`DispatchWiring::live`]
/// reads the domain registry (populated by the host prepare path), and
/// [`DispatchWiring::mirrored`] builds from the runtime's own roots and
/// installs on first use. No constructor takes a caller-supplied pair, so
/// a foreign catalog can never be wrapped: the only question dispatch
/// asks is whether this wiring's delivery is the dispatching runtime's
/// own, decided by [`Arc::ptr_eq`] in [`dispatch_send`].
///
/// Read-only views ([`DispatchWiring::catalog`], [`DispatchWiring::peers`])
/// expose the bound pair; they confer no authority to rebind it. Available
/// only under the `experimental-public-send` cutover feature, like the
/// dispatch entry that consumes it.
#[derive(Clone, Debug)]
#[cfg(feature = "experimental-public-send")]
pub struct DispatchWiring {
    delivery: std::sync::Arc<super::DeliveryContext>,
    catalog: BundleCatalog,
    peers: std::sync::Arc<PeerConnectionManager>,
}

#[cfg(feature = "experimental-public-send")]
impl DispatchWiring {
    /// Reads the domain's installed live pair for `runtime`. Fails closed
    /// with `validation_wiring_unregistered` when nothing was ever
    /// installed, and with `validation_wiring_initializing` while a
    /// tentative install is still unpublished: initialization ownership
    /// never grants operative send authority, so readers retry after the
    /// winner commits or aborts. Serve construction alone never installs,
    /// so a foreign pair handed to a second serve constructor can never
    /// leak in here.
    pub fn live(runtime: &RelayRuntime) -> Result<Self, super::RelayError> {
        if super::runtime_domains::domain_pair_pending(runtime.state_root()) {
            return Err(super::relay_error(
                "validation_wiring_initializing",
                "domain pair initialization in progress; retry after it commits or aborts",
                None,
            ));
        }
        let (delivery, catalog, peers) =
            domain_live_pair(runtime.state_root()).ok_or_else(|| {
                super::relay_error(
                    "validation_wiring_unregistered",
                    "no live dispatch pair installed for this runtime",
                    None,
                )
            })?;
        Ok(Self {
            delivery,
            catalog,
            peers,
        })
    }

    /// Builds the dispatch pair from the runtime's own configuration roots
    /// and installs it as the domain's live pair on first use; a later call
    /// on the same domain adopts the registered pair and discards its fresh
    /// build, so two mirrored constructions can never produce divergent
    /// wirings for one domain. The install is published immediately: the
    /// mirrored constructor's install is its commitment. A tentative host
    /// install in progress fails fast with `validation_wiring_initializing`
    /// instead of adopting the unpublished pair. Membership comes from the
    /// configured bundle groups (session-less bundles are not members); a
    /// bundle whose membership disables autostart — or a host started with
    /// autostart disabled — enters the catalog as held rather than running.
    pub fn mirrored(
        runtime: &RelayRuntime,
        peers: &[PeerConfiguration],
        autostart: bool,
    ) -> Result<Self, super::RelayError> {
        // Adopt-first: an installed domain pair is returned as-is, so a
        // second construction with equivalent-but-distinct objects can
        // never conflict with or fork the registered wiring. A tentative
        // (unpublished) pair is never adopted: initialization ownership
        // grants no send authority, so the caller retries after the
        // winner commits or aborts. Only an empty slot proceeds to build
        // and install below.
        if super::runtime_domains::domain_pair_pending(runtime.state_root()) {
            return Err(super::relay_error(
                "validation_wiring_initializing",
                "domain pair initialization in progress; retry after it commits or aborts",
                None,
            ));
        }
        if let Some((delivery, catalog, peers)) =
            domain_live_pair(runtime.state_root())
        {
            return Ok(Self {
                delivery,
                catalog,
                peers,
            });
        }
        use super::errors::map_config;
        use crate::configuration::load_bundle_group_memberships;
        use crate::runtime::paths::BundleRuntimePaths;

        let memberships =
            load_bundle_group_memberships(runtime.configuration_roots())
                .map_err(map_config)?;
        let mut hosted = Vec::with_capacity(memberships.len());
        for membership in &memberships {
            let paths = BundleRuntimePaths::resolve(
                runtime.state_root(),
                membership.bundle_name.as_str(),
            )
            .map_err(|source| {
                super::relay_error(
                    "validation_invalid_arguments",
                    "configured bundle name is not resolvable",
                    Some(serde_json::json!({
                        "bundle_name": membership.bundle_name,
                        "cause": format!("{source:?}"),
                    })),
                )
            })?;
            hosted.push((
                paths,
                if autostart && membership.autostart {
                    super::catalog::HostingIntent::Run
                } else {
                    super::catalog::HostingIntent::Hold
                },
            ));
        }
        let catalog = BundleCatalog::from_entries(hosted);
        let peers = PeerConnectionManager::from_configuration(
            runtime.state_root(),
            peers,
        );
        let peers = std::sync::Arc::new(peers);
        // A racing twin may install between the adopt check above and
        // this registration, or a host prepare may hold the slot
        // tentative: on any registration failure, fall back to adopting
        // whatever is live only if it verifiably belongs to this same
        // live domain; otherwise the original error stands. A tentative
        // host install yields no live pair, so its initializing error
        // propagates for the caller to retry after commit or abort. This
        // keeps single issuance (first install wins, later calls adopt)
        // without swallowing not-owned or stale-domain failures.
        if let Err(error) = register_domain_pair(
            runtime.delivery_context(),
            runtime.state_root(),
            catalog,
            std::sync::Arc::clone(&peers),
            runtime.configuration_roots().layers(),
        ) {
            // Adopt-on-conflict with a brand check: a racing twin's
            // install is adopted only if it belongs to this same live
            // domain; anything else propagates the original error.
            let adopted = domain_live_pair(runtime.state_root()).and_then(
                |(delivery, catalog, peers)| {
                    std::sync::Arc::ptr_eq(
                        &delivery,
                        runtime.delivery_context(),
                    )
                    .then_some((delivery, catalog, peers))
                },
            );
            if let Some((delivery, catalog, peers)) = adopted {
                return Ok(Self {
                    delivery,
                    catalog,
                    peers,
                });
            }
            return Err(error);
        }
        // Read back the registered identity so the wiring carries exactly
        // what installation published, verified against this runtime
        // below. A domain change racing installation fails closed here
        // instead of handing back another generation's pair.
        let (delivery, catalog, peers) =
            domain_live_pair(runtime.state_root()).ok_or_else(|| {
                super::relay_error(
                    "internal_unexpected_failure",
                    "dispatch pair registration did not persist",
                    None,
                )
            })?;
        if !std::sync::Arc::ptr_eq(&delivery, runtime.delivery_context()) {
            return Err(super::relay_error(
                "internal_unexpected_failure",
                "dispatch pair registration did not persist",
                None,
            ));
        }
        Ok(Self {
            delivery,
            catalog,
            peers,
        })
    }

    /// The bound shared catalog (read-only view of the registered pair).
    #[must_use]
    pub fn catalog(&self) -> &BundleCatalog {
        &self.catalog
    }

    /// The bound shared peer manager (read-only view of the registered pair).
    #[must_use]
    pub fn peers(&self) -> &std::sync::Arc<PeerConnectionManager> {
        &self.peers
    }
}

/// Dispatches a send through the public handler contract for the
/// credential-backed branch: validates the verified context, fuses bare
/// targets, and routes through the same authorize and admit spine as the
/// socket path. Relay-ingress principals and registration-minted contexts
/// are refused here; ingress stays on the socket transport until the
/// adapter cutover, and the registration branch lands with its own
/// generation-bound validation.
///
/// # Errors
///
/// Returns the [`check_context`] errors for foreign, stale, expired, or
/// post-shutdown contexts, the fusion rejections for unresolvable or
/// parameter-less broadcast targets, and the routing, authorization, and
/// admission errors of the send spine.
/// Public send dispatch: verifies the caller's context, fuses bare targets
/// against the explicit operation bundle, and routes through the shared
/// authorize-and-admit spine. Available only under the
/// `experimental-public-send` cutover feature; without it this symbol does
/// not exist and no embedding host can reach the path.
#[cfg(feature = "experimental-public-send")]
pub fn dispatch_send(
    runtime: &RelayRuntime,
    context: &VerifiedPrincipal,
    wiring: &DispatchWiring,
    operation: SendOperation,
) -> super::RelayResponse {
    // Brand check first: the wiring's delivery must be this runtime's own.
    // A wiring built for another domain — or a stale one from before a
    // domain regeneration — is refused before any context check, routing,
    // or admission work. There is deliberately no fallback pair.
    if !std::sync::Arc::ptr_eq(runtime.delivery_context(), &wiring.delivery) {
        return super::RelayResponse::Error {
            error: crate::relay::relay_error(
                "validation_wiring_runtime_mismatch",
                "dispatch wiring was not built for this runtime",
                None,
            ),
        };
    }
    if let Err(error) = check_context(runtime, context) {
        return super::RelayResponse::Error { error };
    }
    if classify_principal_id(context.principal_id())
        == Some(PrincipalType::Relay)
    {
        return super::RelayResponse::Error {
            error: crate::relay::relay_error(
                "validation_invalid_arguments",
                "relay-ingress dispatch stays on the socket transport",
                None,
            ),
        };
    }
    let home_namespace = context.home_namespace().to_string();
    let fused = match super::routing::qualify_targets_for_dispatch(
        &operation.targets,
        operation.broadcast,
        operation.operation_bundle.as_deref(),
        home_namespace.as_str(),
    ) {
        Ok(targets) => targets,
        Err(error) => return super::RelayResponse::Error { error },
    };
    // Broadcast with a parameter equal to the requester home flows through
    // the existing expansion verbatim; a foreign scope expands here to
    // explicit member targets so authorization still runs in the home
    // namespace under the cross-bundle tier rules.
    let (targets, broadcast) = match operation.operation_bundle.as_deref() {
        Some(scope)
            if operation.broadcast && scope != home_namespace.as_str() =>
        {
            match super::routing::expand_broadcast_scope(
                runtime.configuration_roots(),
                scope,
                context.principal_id(),
                home_namespace.as_str(),
            ) {
                Ok(targets) => (targets, false),
                Err(error) => return super::RelayResponse::Error { error },
            }
        },
        _ => (fused, operation.broadcast),
    };
    let request = super::RelayRequest::Send {
        request_id: Some(Uuid::new_v4().to_string()),
        requester_session: context.principal_id().to_string(),
        message: operation.message,
        targets,
        broadcast,
        on_behalf_of: None,
    };
    let principal = super::context::RequestPrincipal::from_verified(context);
    match super::handlers::handle_send_routed(
        runtime.delivery_context(),
        home_namespace.as_str(),
        request,
        runtime.configuration_roots(),
        &wiring.catalog,
        Some(&principal),
        Some(wiring.peers.as_ref()),
        None,
        runtime.state_root(),
    ) {
        Ok(value) => value,
        Err(error) => super::RelayResponse::Error { error },
    }
}

/// Public look dispatch: verifies the caller's context, fuses the bare
/// target session against the explicit operation bundle, and routes
/// through the shared authorize-and-route spine (look reads a snapshot;
/// it does not admit). Available only under
/// the `experimental-public-send` cutover feature; without it this
/// symbol does not exist and no embedding host can reach the path.
#[cfg(feature = "experimental-public-send")]
pub fn dispatch_look(
    runtime: &RelayRuntime,
    context: &VerifiedPrincipal,
    wiring: &DispatchWiring,
    operation: LookOperation,
) -> super::RelayResponse {
    // Brand check first: the wiring's delivery must be this runtime's own.
    // A wiring built for another domain — or a stale one from before a
    // domain regeneration — is refused before any context check, routing,
    // or admission work. There is deliberately no fallback pair.
    if !std::sync::Arc::ptr_eq(runtime.delivery_context(), &wiring.delivery) {
        return super::RelayResponse::Error {
            error: crate::relay::relay_error(
                "validation_wiring_runtime_mismatch",
                "dispatch wiring was not built for this runtime",
                None,
            ),
        };
    }
    if let Err(error) = check_context(runtime, context) {
        return super::RelayResponse::Error { error };
    }
    if classify_principal_id(context.principal_id())
        == Some(PrincipalType::Relay)
    {
        return super::RelayResponse::Error {
            error: crate::relay::relay_error(
                "validation_invalid_arguments",
                "relay-ingress dispatch stays on the socket transport",
                None,
            ),
        };
    }
    let home_namespace = context.home_namespace().to_string();
    let fused = match super::routing::qualify_targets_for_dispatch(
        std::slice::from_ref(&operation.target_session),
        false,
        operation.operation_bundle.as_deref(),
        home_namespace.as_str(),
    ) {
        Ok(targets) => targets,
        Err(error) => return super::RelayResponse::Error { error },
    };
    let Some(target_session) = fused.into_iter().next() else {
        return super::RelayResponse::Error {
            error: crate::relay::relay_error(
                "internal_unexpected_failure",
                "look target fusion produced no target",
                None,
            ),
        };
    };
    let request = super::RelayRequest::Look {
        requester_session: context.principal_id().to_string(),
        target_session,
        lines: operation.lines,
        offset: operation.offset,
    };
    let principal = super::context::RequestPrincipal::from_verified(context);
    match super::handlers::handle_look_routed(
        runtime.delivery_context(),
        home_namespace.as_str(),
        request,
        runtime.configuration_roots(),
        &wiring.catalog,
        Some(&principal),
    ) {
        Ok(value) => value,
        Err(error) => super::RelayResponse::Error { error },
    }
}

/// Public raww dispatch: verifies the caller's context, fuses the bare
/// target session against the explicit operation bundle, and routes
/// through the shared authorize-and-route spine into the async delivery
/// queue. Available only under the `experimental-public-send` cutover
/// feature; without it this symbol does not exist and no embedding host
/// can reach the path.
#[cfg(feature = "experimental-public-send")]
pub fn dispatch_raww(
    runtime: &RelayRuntime,
    context: &VerifiedPrincipal,
    wiring: &DispatchWiring,
    operation: RawwOperation,
) -> super::RelayResponse {
    // Brand check first: the wiring's delivery must be this runtime's own.
    // A wiring built for another domain — or a stale one from before a
    // domain regeneration — is refused before any context check, routing,
    // or admission work. There is deliberately no fallback pair.
    if !std::sync::Arc::ptr_eq(runtime.delivery_context(), &wiring.delivery) {
        return super::RelayResponse::Error {
            error: crate::relay::relay_error(
                "validation_wiring_runtime_mismatch",
                "dispatch wiring was not built for this runtime",
                None,
            ),
        };
    }
    if let Err(error) = check_context(runtime, context) {
        return super::RelayResponse::Error { error };
    }
    if classify_principal_id(context.principal_id())
        == Some(PrincipalType::Relay)
    {
        return super::RelayResponse::Error {
            error: crate::relay::relay_error(
                "validation_invalid_arguments",
                "relay-ingress dispatch stays on the socket transport",
                None,
            ),
        };
    }
    let home_namespace = context.home_namespace().to_string();
    // Raww's blank-target rejection runs before fusion with the socket
    // spine's exact error and details: a whitespace-only target would
    // otherwise fuse into "@bundle" and surface a routing error instead.
    // Authority gates (brand, context, ingress) already ran above.
    if operation.target_session.trim().is_empty() {
        return super::RelayResponse::Error {
            error: crate::relay::relay_error(
                "validation_invalid_params",
                "target_session must be non-empty",
                Some(serde_json::json!({
                    "field": "target_session",
                })),
            ),
        };
    }
    let fused = match super::routing::qualify_targets_for_dispatch(
        std::slice::from_ref(&operation.target_session),
        false,
        operation.operation_bundle.as_deref(),
        home_namespace.as_str(),
    ) {
        Ok(targets) => targets,
        Err(error) => return super::RelayResponse::Error { error },
    };
    let Some(target_session) = fused.into_iter().next() else {
        return super::RelayResponse::Error {
            error: crate::relay::relay_error(
                "internal_unexpected_failure",
                "raww target fusion produced no target",
                None,
            ),
        };
    };
    let request = super::RelayRequest::Raww {
        request_id: None,
        requester_session: context.principal_id().to_string(),
        target_session,
        text: operation.text,
        no_enter: operation.no_enter,
        on_behalf_of: None,
    };
    let principal = super::context::RequestPrincipal::from_verified(context);
    match super::handlers::handle_raww_routed(
        runtime.delivery_context(),
        home_namespace.as_str(),
        request,
        runtime.configuration_roots(),
        &wiring.catalog,
        Some(&principal),
        Some(wiring.peers.as_ref()),
        None,
    ) {
        Ok(value) => value,
        Err(error) => super::RelayResponse::Error { error },
    }
}

/// Relay-owned brand/context/ingress preflight shared by the
/// public list dispatch and pre-dispatch operation work.
///
/// Runs the same three gates the list dispatch opens with, in the
/// same order: the wiring brand check (this runtime's own delivery
/// pair), then [`check_context`], then the relay-ingress refusal
/// (relay principals stay on the socket transport). No routing,
/// authorization, or admission work runs here. Each dispatch retains
/// its full checks; this preflight only establishes precedence for
/// operation work that must precede dispatch (the `list` fan-out
/// loads bundle configuration after this preflight, so a broken
/// membership read can never mask an invalid context or a relay
/// ingress).
///
/// Crate-internal: reachable from `crate::operations` without a new
/// public API.
#[cfg(feature = "experimental-public-send")]
pub(crate) fn preflight_list_dispatch(
    runtime: &RelayRuntime,
    context: &VerifiedPrincipal,
    wiring: &DispatchWiring,
) -> Result<(), super::RelayError> {
    // Brand check first: the wiring's delivery must be this runtime's
    // own. A wiring built for another domain — or a stale one from
    // before a domain regeneration — is refused before any context
    // check, routing, or admission work. There is deliberately no
    // fallback pair.
    if !std::sync::Arc::ptr_eq(runtime.delivery_context(), &wiring.delivery) {
        return Err(crate::relay::relay_error(
            "validation_wiring_runtime_mismatch",
            "dispatch wiring was not built for this runtime",
            None,
        ));
    }
    check_context(runtime, context)?;
    if classify_principal_id(context.principal_id())
        == Some(PrincipalType::Relay)
    {
        return Err(crate::relay::relay_error(
            "validation_invalid_arguments",
            "relay-ingress dispatch stays on the socket transport",
            None,
        ));
    }
    Ok(())
}

/// Public list dispatch: verifies the caller's context, resolves which
/// bundle to enumerate, and routes through the shared authorize spine.
/// Available only under the `experimental-public-send` cutover feature;
/// without it this symbol does not exist and no embedding host can
/// reach the path.
///
/// The dispatch bundle is the requester's home bundle — or, for a
/// relay-wide requester with no home bundle, the enumerated bundle,
/// where its controls resolve — mirroring the socket framing adapter.
/// Enumerating `GLOBAL` reads the relay-wide registry instead of a
/// bundle catalog entry.
#[cfg(feature = "experimental-public-send")]
pub fn dispatch_list(
    runtime: &RelayRuntime,
    context: &VerifiedPrincipal,
    wiring: &DispatchWiring,
    operation: ListOperation,
) -> super::RelayResponse {
    use super::constants::GLOBAL_NAMESPACE;
    use super::errors::map_config;

    if let Err(error) = preflight_list_dispatch(runtime, context, wiring) {
        return super::RelayResponse::Error { error };
    }
    let home_namespace = context.home_namespace().to_string();
    // Resolve the enumerate selector before any bundle work. Bundle
    // identifiers are already fully qualified; the operation bundle
    // selects the default bundle when no explicit target is given.
    let enumerate = match resolve_list_enumerate(
        operation.enumerate_bundle.as_deref(),
        operation.operation_bundle.as_deref(),
        home_namespace.as_str(),
    ) {
        Ok(enumerate) => enumerate,
        Err(error) => return super::RelayResponse::Error { error },
    };
    if matches!(enumerate, ListEnumerate::Global) {
        // The public GLOBAL branch is gated: relay-wide registry
        // visibility requires the requester's list control to reach
        // the `all` tier in their home policy (bundle members) or
        // their operator policy (relay-wide principals). A valid
        // credential alone grants nothing, and no target bundle's
        // policy is ever borrowed. This closes the zero-auth global
        // list bypass the socket path retains.
        let list_reaches_all =
            match super::authorization::requester_list_reaches_all(
                runtime.configuration_roots(),
                context.principal_id(),
            ) {
                Ok(reaches) => reaches,
                Err(error) => return super::RelayResponse::Error { error },
            };
        if !list_reaches_all {
            return super::RelayResponse::Error {
                error: crate::relay::relay_error(
                    "authorization_forbidden",
                    "request denied by authorization policy",
                    Some(serde_json::json!({
                        "capability": "list.read",
                        "requester_session": context.principal_id(),
                        "namespace": "GLOBAL",
                        "reason": "policy scope does not permit relay-wide list access (requires all)",
                    })),
                ),
            };
        }
        return super::handlers::handle_global_list(
            runtime.delivery_context(),
        );
    }
    let ListEnumerate::Bundle(enumerate_name) = enumerate else {
        return super::RelayResponse::Error {
            error: crate::relay::relay_error(
                "internal_unexpected_failure",
                "list enumerate resolution produced no bundle",
                None,
            ),
        };
    };
    // The dispatch bundle is the requester's home bundle; a relay-wide
    // requester has none, so its controls resolve in the enumerated
    // bundle — the same split the socket framing adapter applies.
    let dispatch_name = if home_namespace == GLOBAL_NAMESPACE {
        enumerate_name.clone()
    } else {
        home_namespace.clone()
    };
    let dispatch_paths = match wiring.catalog.lookup(dispatch_name.as_str()) {
        Some(paths) => paths,
        None => {
            return super::RelayResponse::Error {
                error: crate::relay::relay_error(
                    "validation_unknown_bundle",
                    "request target bundle is not configured on this relay",
                    Some(serde_json::json!({
                        "bundle_name": dispatch_name,
                    })),
                ),
            };
        },
    };
    let enumerate_paths = match wiring.catalog.lookup(enumerate_name.as_str())
    {
        Some(paths) => paths,
        None => {
            return super::RelayResponse::Error {
                error: crate::relay::relay_error(
                    "validation_unknown_bundle",
                    "request target bundle is not configured on this relay",
                    Some(serde_json::json!({
                        "bundle_name": enumerate_name,
                    })),
                ),
            };
        },
    };
    let configuration_roots = runtime.configuration_roots();
    let dispatch_bundle =
        match crate::configuration::load_bundle_configuration(
            configuration_roots,
            dispatch_paths.bundle_name.as_str(),
        )
        .map_err(map_config)
        {
            Ok(bundle) => bundle,
            Err(error) => return super::RelayResponse::Error { error },
        };
    let dispatch_authorization =
        match super::authorization::load_authorization_context(
            configuration_roots,
            Some(&dispatch_bundle),
        ) {
            Ok(authorization) => authorization,
            Err(error) => return super::RelayResponse::Error { error },
        };
    let enumerate_bundle =
        match crate::configuration::load_bundle_configuration(
            configuration_roots,
            enumerate_paths.bundle_name.as_str(),
        )
        .map_err(map_config)
        {
            Ok(bundle) => bundle,
            Err(error) => return super::RelayResponse::Error { error },
        };
    // The spine resolves the sender in the dispatch bundle from the
    // bare session id, qualifying it there; the verified principal id
    // is already namespaced, so strip the home suffix first. Relay-wide
    // requesters keep their canonical "@GLOBAL" qualification, matching
    // the users.toml-declared UI session ids the socket path resolves.
    // The direct handler argument carries that id, exactly as the
    // socket framing adapter delivers it (handle_list_routed takes its
    // pieces directly rather than a request enum).
    let requester_session =
        bare_session_id(context.principal_id(), home_namespace.as_str());
    match super::handlers::handle_list_routed(
        runtime.delivery_context(),
        &dispatch_bundle,
        &dispatch_authorization,
        &enumerate_bundle,
        enumerate_paths.runtime_directory.as_path(),
        Some(requester_session),
    ) {
        Ok(value) => value,
        Err(error) => super::RelayResponse::Error { error },
    }
}

/// Resolves a public list enumerate selector to the relay-wide registry
/// or one configured bundle. Blank selectors are refused with the
/// field-naming error; `GLOBAL` selects the registry in either
/// position; anything carrying a namespace or relay separator is not a
/// bundle identifier and is refused; reserved namespaces stay
/// unselectable.
#[cfg(feature = "experimental-public-send")]
fn resolve_list_enumerate(
    enumerate_bundle: Option<&str>,
    operation_bundle: Option<&str>,
    home_namespace: &str,
) -> Result<ListEnumerate, super::RelayError> {
    use super::constants::GLOBAL_NAMESPACE;

    let selected = match enumerate_bundle {
        Some(name) => Some(name),
        None => operation_bundle,
    };
    let Some(name) = selected else {
        if home_namespace == GLOBAL_NAMESPACE {
            return Err(crate::relay::relay_error(
                "validation_missing_routing_namespace",
                "stream request from a relay-wide principal requires an explicit routing namespace",
                None,
            ));
        }
        return Ok(ListEnumerate::Bundle(home_namespace.to_string()));
    };
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(crate::relay::relay_error(
            "validation_invalid_params",
            "enumerate_bundle must be non-empty",
            Some(serde_json::json!({
                "field": "enumerate_bundle",
            })),
        ));
    }
    if trimmed == GLOBAL_NAMESPACE {
        return Ok(ListEnumerate::Global);
    }
    if trimmed.contains('@') || trimmed.contains('!') {
        return Err(crate::relay::relay_error(
            "validation_invalid_params",
            "enumerate_bundle names a bundle, not a session target",
            Some(serde_json::json!({
                "field": "enumerate_bundle",
            })),
        ));
    }
    if trimmed == "EXTERNAL" || trimmed == "RELAY" {
        return Err(crate::relay::relay_error(
            "validation_unsupported_namespace",
            "namespace is reserved for relay-internal routing and cannot be selected by a client",
            Some(serde_json::json!({
                "namespace": trimmed,
            })),
        ));
    }
    Ok(ListEnumerate::Bundle(trimmed.to_string()))
}

#[cfg(all(test, feature = "experimental-public-send"))]
mod tests {
    use std::sync::{Arc, Barrier};

    use tempfile::TempDir;

    use super::DispatchWiring;
    use crate::relay::DeliveryConfiguration;
    use crate::relay::RelayRuntime;
    use crate::relay::catalog::HostingIntent;
    use crate::runtime::paths::BundleRuntimePaths;

    fn minimal_runtime() -> (TempDir, RelayRuntime) {
        let temporary = TempDir::new().expect("temporary directory");
        let configuration_root = temporary.path().join("conf");
        let state_root = temporary.path().join("state");
        std::fs::create_dir_all(&configuration_root)
            .expect("configuration directory");
        let runtime = RelayRuntime::init(
            configuration_root,
            state_root,
            DeliveryConfiguration::default(),
        )
        .expect("runtime claims the domain");
        (temporary, runtime)
    }

    /// The configuration binding is checked before occupancy: installing
    /// foreign layers on a bound delivery with an EMPTY slot is refused
    /// with a mismatch error rather than accepted as a first declaration.
    /// This pins the check-before-occupancy order at the choke point the
    /// registry funnels every install through.
    #[test]
    fn tentative_install_with_foreign_layers_is_refused_before_occupancy() {
        use std::sync::Arc as StdArc;

        use crate::relay::catalog::BundleCatalog;
        use crate::relay::peer_connection::PeerConnectionManager;

        let (_temporary, runtime) = minimal_runtime();
        let foreign = TempDir::new().expect("temporary directory");
        let foreign_layer = foreign.path().join("conf");
        let error = runtime
            .delivery_context()
            .install_tentative_live_pair(
                BundleCatalog::default(),
                StdArc::new(PeerConnectionManager::from_configuration(
                    runtime.state_root(),
                    &[],
                )),
                std::slice::from_ref(&foreign_layer),
            )
            .expect_err("foreign layers must not install on a bound owner");
        assert_eq!(
            error.code, "validation_wiring_config_mismatch",
            "the refusal names the configuration binding: {error:?}"
        );
        assert!(
            super::domain_live_pair(runtime.state_root()).is_none(),
            "a refused install publishes nothing"
        );
    }

    /// Concurrent mirrored calls share one catalog identity: every
    /// returned wiring's catalog is the same shared map (not an equal
    /// copy), every peer manager is the same `Arc`, and an in-place
    /// mutation through one wiring is visible through all the others.
    /// A barrier aligns thread starts so the calls overlap in practice;
    /// this is concurrent identity/convergence coverage rather than a
    /// deterministic install-race proof (threads may still serialize
    /// before the empty-slot check).
    #[test]
    fn concurrent_mirrored_wirings_share_catalog_identity() {
        let (_temporary, runtime) = minimal_runtime();
        let runtime = Arc::new(runtime);
        let barrier = Arc::new(Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let runtime = Arc::clone(&runtime);
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                DispatchWiring::mirrored(&runtime, &[], true)
            }));
        }
        let mut wirings = Vec::new();
        for handle in handles {
            wirings.push(
                handle
                    .join()
                    .expect("mirrored thread joins")
                    .expect("concurrent mirrored install converges"),
            );
        }
        for pair in wirings.windows(2) {
            assert!(
                pair[0].catalog().same_identity_as(pair[1].catalog()),
                "concurrent wirings share one catalog map"
            );
            assert!(
                Arc::ptr_eq(pair[0].peers(), pair[1].peers()),
                "concurrent wirings share one peer manager"
            );
        }
        let probe = BundleRuntimePaths::resolve(runtime.state_root(), "probe")
            .expect("probe bundle paths");
        wirings[0].catalog().insert(probe, HostingIntent::Run);
        for wiring in &wirings[1..] {
            assert!(
                wiring.catalog().loaded_bundle_names().contains("probe"),
                "in-place mutation is visible through every wiring"
            );
        }
    }
}
