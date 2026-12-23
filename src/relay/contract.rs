use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{configuration::SessionType, transports::StructuredEntry};
// Delivery/look vocabulary lives canonically in `crate::protocol`, the boundary
// both delivery call directions depend on. Re-export only the variants that relay
// contract wire types below embed, so external deserializers of those payloads
// resolve them from `crate::relay`: `SendOutcome` rides in `SendResult`;
// `LookFreshness`/`LookSnapshotSource` ride in `LookSnapshotPayload`.
// `DeliveryPayloadMode` is not embedded in a wire type but is re-exported as the
// convenience path for relay's own delivery dispatch, which branches on it across
// the worker/handler surface. Relay-internal code that merely consumes a delivery
// vocabulary type without embedding it (e.g. the `read_worker_readiness`
// stringify over `WorkerReadinessState`) imports it from `crate::transports`
// directly rather than through this re-export.
pub use crate::protocol::{
    DeliveryPayloadMode, LookFreshness, LookSnapshotSource, SendOutcome,
};

/// Declared session type for one listed bundle session.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ListedSessionTransport {
    Tmux,
    Acp,
    Pty,
    Adapter,
    Ui,
    Pubsub,
}

impl From<SessionType> for ListedSessionTransport {
    fn from(value: SessionType) -> Self {
        match value {
            SessionType::Tmux => Self::Tmux,
            SessionType::Acp => Self::Acp,
            SessionType::Pty => Self::Pty,
            SessionType::Adapter => Self::Adapter,
            SessionType::Ui => Self::Ui,
            SessionType::Pubsub => Self::Pubsub,
        }
    }
}

/// One configured session entry in list-sessions payloads.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ListedSession {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub transport: ListedSessionTransport,
    pub ready: bool,
    /// Explicit disposition when the member is not simply
    /// ready/not-ready — today only the deferred first-send
    /// election spelling. Absent for ordinary members; never
    /// inferred from a missing worker or a startup timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Adapter registration identity for supervised members
    /// (transport `adapter`), where the route authorizes the
    /// listing; absent for every in-process member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_registration: Option<String>,
}

/// Bundle live state in list-sessions payloads.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ListedBundleState {
    Up,
    Down,
}

/// Startup health marker for an `up` bundle in list-sessions payloads.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ListedBundleStartupHealth {
    Healthy,
    Degraded,
}

/// Snapshot payload variant for look responses.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "snapshot_format", rename_all = "snake_case")]
pub enum LookSnapshotPayload {
    Lines {
        snapshot_lines: Vec<String>,
    },
    StructuredEntriesV1 {
        snapshot_entries: Vec<StructuredEntry>,
        /// Total entries available in the replay buffer before tail/offset
        /// windowing. Lets callers detect truncation and bound backward walks.
        entries_total: usize,
        /// Count of entries actually returned in `snapshot_entries` after
        /// applying the tail-N window and `offset`.
        returned_entries_count: usize,
        freshness: LookFreshness,
        snapshot_source: LookSnapshotSource,
        #[serde(skip_serializing_if = "Option::is_none")]
        stale_reason_code: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        snapshot_age_ms: Option<u64>,
    },
}

/// One persisted startup-failure record surfaced in list-sessions payloads.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct StartupFailureRecord {
    pub session_id: String,
    pub transport: ListedSessionTransport,
    pub code: String,
    pub reason: String,
    pub timestamp: String,
    pub sequence: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

/// Lead phrase for a bundle in which nothing reached ready state.
pub const NO_READY_SESSION_LEAD: &str =
    "no configured session reached ready state";

/// Lead phrase for a bundle that came up with at least one session ready and at
/// least one session failing to start.
pub const PARTIAL_STARTUP_LEAD: &str = "bundle came up with failed sessions";

/// A folded operator-facing reason plus structured detail for a set of
/// per-session startup failures.
///
/// Every surface that reports per-session startup failures — the relay-host
/// autostart summary, the bundle-watcher load/reload path, and the `up`
/// transition — shares this fold rather than independently re-deriving (and
/// drifting on) the "why": [`reason`](Self::reason) names each failed session and
/// its cause inline, and [`details`](Self::details) carries the structured
/// per-session records under a `failed_sessions` key.
#[derive(Clone, Debug, PartialEq)]
pub struct FoldedStartupFailures {
    /// Human-readable summary naming each failed session and its cause.
    pub reason: String,
    /// Structured `{ "failed_sessions": [ ... ] }` detail object.
    pub details: Value,
}

/// Folds per-session startup failures into a shared operator-facing reason and
/// structured detail, or `None` when there are no recorded failures (for example a
/// bundle that configures no sessions) — the caller then keeps its plain "nothing
/// became ready" placeholder rather than inventing a per-session breakdown.
///
/// `lead` names the condition the caller observed ([`NO_READY_SESSION_LEAD`] or
/// [`PARTIAL_STARTUP_LEAD`]); a partial startup and a total one differ only in
/// that phrase, so the failure count, the joining, and the `failed_sessions`
/// detail shape stay owned here.
pub fn fold_startup_failures(
    lead: &str,
    failed_startups: &[StartupFailureRecord],
) -> Option<FoldedStartupFailures> {
    if failed_startups.is_empty() {
        return None;
    }
    let joined = failed_startups
        .iter()
        .map(|failure| format!("{}: {}", failure.session_id, failure.reason))
        .collect::<Vec<_>>()
        .join("; ");
    let failed_sessions = failed_startups
        .iter()
        .map(|failure| {
            json!({
                "session_id": failure.session_id,
                "transport": failure.transport,
                "code": failure.code,
                "reason": failure.reason,
                "details": failure.details,
            })
        })
        .collect::<Vec<_>>();
    Some(FoldedStartupFailures {
        reason: format!(
            "{lead} ({} failed) -- {joined}",
            failed_startups.len()
        ),
        details: json!({ "failed_sessions": failed_sessions }),
    })
}

/// Canonical listed bundle payload for session-listing responses.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct ListedBundle {
    pub id: String,
    pub hosted: bool,
    pub state: ListedBundleState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup_health: Option<ListedBundleStartupHealth>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_reason_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_reason: Option<String>,
    pub startup_failure_count: usize,
    pub recent_startup_failures: Vec<StartupFailureRecord>,
    pub principals: Vec<ListedSession>,
    /// Set to `Some(true)` only when a cross-relay principal-scoped ingress grant
    /// exposed a strict subset of the namespace's principals, so a caller can
    /// distinguish a scope-limited subset from a complete listing. A complete
    /// listing omits it (`None`, never `Some(false)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principals_partial: Option<bool>,
}

/// One configured outbound peer alias in a `list.relays` discovery response.
///
/// Only the local alias is exposed. Socket addresses, `connect-as` identities,
/// credential paths, and credentials are never discovery output.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ListedRelay {
    pub alias: String,
}

/// Per-target delivery result for one `send` request.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct SendResult {
    pub target_session: String,
    pub message_id: String,
    pub outcome: SendOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

/// Reconciliation results for one bundle reconciliation pass.
///
/// `created_sessions` and `pruned_sessions` record what the pass *changed*;
/// `ready_session_count` and `failed_startups` record what the bundle *is*
/// afterward, evaluated across every configured session rather than only the ones
/// this pass created. The two are independent: a bundle whose sessions were all
/// already running and ready changes nothing yet is fully ready, and a session
/// this pass created can still fail to become ready.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct ReconciliationReport {
    pub bootstrap_session: Option<String>,
    pub created_sessions: Vec<String>,
    pub pruned_sessions: Vec<String>,
    /// Supervised members whose worker this pass newly elected
    /// (adopting an already-serving worker is not listed): the
    /// `up` changed accounting carries these alongside creations,
    /// so a first `up` that starts an adapter reports hosted
    /// while a repeated `up` reports skipped.
    pub elected_sessions: Vec<String>,
    /// Configured sessions that are not ready after the pass, each carrying the
    /// cause — a creation failure, or a session that exists but is not ready.
    pub failed_startups: Vec<StartupFailureRecord>,
    /// Configured sessions that satisfy the readiness condition after the pass.
    pub ready_session_count: usize,
}

/// Managed-session cleanup results for a bundle runtime teardown.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct ShutdownReport {
    pub pruned_sessions: Vec<String>,
    pub killed_tmux_server: bool,
    /// Delivery workers this teardown asked to stop.
    ///
    /// What the teardown *did*, which is what says whether it changed anything.
    /// Deliberately not "workers observed to leave": a stop whose drain outlives
    /// the bounded wait still ended the bundle's hosting, and reporting nothing
    /// happened would be the same misreport as counting tmux effects alone.
    #[serde(default)]
    pub signalled_worker_count: usize,
    /// Delivery workers still registered when the bounded wait elapsed. Non-zero
    /// is a report that teardown was not observed to finish, not that it was not
    /// attempted: the stop was requested and each worker's drain is bounded by
    /// the generation fence.
    #[serde(default)]
    pub unstopped_worker_count: usize,
}

/// Per-bundle startup pass outcome for relay host autostart.
#[derive(Clone, Debug, PartialEq)]
pub struct BundleStartupReport {
    pub ready_session_count: usize,
    pub failed_startups: Vec<StartupFailureRecord>,
}

/// Non-fatal advisory attached to a successful response.
///
/// Distinct from [`RelayError`]: a diagnostic reports a suspicion about a
/// request the relay carried out anyway, so it never changes the outcome or the
/// exit status. It rides the response because the relay is a separate process
/// from both the CLI client and an MCP caller, neither of which observes relay
/// stderr.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct RelayDiagnostic {
    pub code: String,
    pub message: String,
}

/// Structured relay error object.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct RelayError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

impl RelayError {
    /// Renders an operator-facing message that folds the configuration
    /// diagnostic detail (`path` + `cause`) a config parse / unknown-field
    /// failure carries into the summary, so a CLI surface such as `agentmux up`
    /// names the offending file and the serde-reported field instead of a bare
    /// summary like "bundle configuration is invalid".
    ///
    /// Only errors whose `details` carry both string `path` and `cause` keys —
    /// the shape every configuration load failure emits — are augmented; any
    /// other error returns its plain `message`. The full structured `details`
    /// payload is left untouched for the inscription stream regardless.
    #[must_use]
    pub fn operator_message(&self) -> String {
        let Some(details) = self.details.as_ref() else {
            return self.message.clone();
        };
        if let (Some(path), Some(cause)) = (
            details.get("path").and_then(Value::as_str),
            details.get("cause").and_then(Value::as_str),
        ) {
            return format!("{} ({path}: {cause})", self.message);
        }
        if let (Some(context), Some(cause)) = (
            details.get("context").and_then(Value::as_str),
            details.get("cause").and_then(Value::as_str),
        ) {
            return format!("{} ({context}: {cause})", self.message);
        }
        if let Some(cause) = details.get("cause").and_then(Value::as_str) {
            if let Some(session) = details
                .get("session_name")
                .or_else(|| details.get("session_id"))
                .and_then(Value::as_str)
            {
                return format!(
                    "{} (session {session}: {cause})",
                    self.message
                );
            }
            if let Some(bundle) =
                details.get("bundle_name").and_then(Value::as_str)
            {
                return format!("{} (bundle {bundle}: {cause})", self.message);
            }
            return format!("{}: {cause}", self.message);
        }
        self.message.clone()
    }
}

/// Relay-pushed stream event payload. The addressee's bundle is carried in the
/// canonical `target_session` suffix (`session@bundle`).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct RelayStreamEvent {
    pub event_type: String,
    pub target_session: String,
    pub created_at: String,
    pub payload: Value,
}

/// Per-bundle transition result for `up`/`down`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct BundleTransitionEntry {
    pub bundle_name: String,
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Structured detail for the outcome; carries `failed_sessions` when the
    /// transition recorded per-session startup failures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

/// Where the relay delivers a minted or rotated PSK.
///
/// A single sink selector so the mutually-exclusive delivery modes cannot be
/// combined on the wire: exactly one of "return it", "write it to a
/// caller-named path", or "write it to the relay's canonical path" holds. The
/// two file sinks omit the raw PSK from the response and report `written_path`
/// instead.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CredentialDestination {
    /// Return the raw PSK in the response (default).
    #[default]
    Response,
    /// Write the PSK to a caller-named absolute `path` and omit it from the
    /// response. The relay refuses a symlinked target and will not create
    /// parent directories.
    Path { path: String },
    /// Write the PSK to the relay-owned canonical credential path the principal
    /// reads at Hello, and omit it from the response. Defined only for session
    /// principals; the relay rejects it for other principal types because their
    /// credential location is not relay-owned.
    Config,
}

/// Relay request protocol.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum RelayRequest {
    Up,
    Down,
    List {
        requester_session: Option<String>,
    },
    Send {
        request_id: Option<String>,
        requester_session: String,
        message: String,
        targets: Vec<String>,
        broadcast: bool,
        /// Origin principal this request is forwarded on behalf of. Set only by a
        /// cross-relay forward (the origin requester's `principal_id`); absent
        /// otherwise. Advisory and opaque — the receiving relay honors it only
        /// from a relay-principal (peer) requester and carries it, uninterpreted,
        /// into the delivered envelope; it is never an authorization input.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_behalf_of: Option<String>,
    },
    Look {
        requester_session: String,
        target_session: String,
        #[serde(default)]
        lines: Option<usize>,
        /// Entries to skip from the newest end before applying the tail-N
        /// window. Enables backward walking of the ACP replay buffer for older
        /// context. Ignored for tmux targets, which capture pane scrollback.
        #[serde(default)]
        offset: Option<usize>,
    },
    Raww {
        request_id: Option<String>,
        requester_session: String,
        target_session: String,
        text: String,
        #[serde(default)]
        no_enter: bool,
        /// Origin principal this request is forwarded on behalf of. Set only by a
        /// cross-relay forward; absent otherwise. Raw input has no delivered
        /// attribution envelope, so the receiving relay does not surface it — the
        /// field carries the origin on the wire for symmetry with `Send` and
        /// future raww attribution/observability.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_behalf_of: Option<String>,
    },
    ChoicesPick {
        choice_request_id: String,
        outcome: String,
        #[serde(default)]
        option_id: Option<String>,
    },
    ChoicesList,
    NewPeer {
        principal_id: String,
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        destination: CredentialDestination,
    },
    ChangePsk {
        principal_id: String,
        #[serde(default)]
        destination: CredentialDestination,
    },
    /// Install a peer credential into this relay's relay-owned peer slot.
    /// Carries the raw PSK issued by the opposite relay; the relay writes it
    /// to `peers/<alias>.psk` and never returns it. Requires
    /// `<alias>@RELAY` registered as a relay principal (the alias referent).
    InstallPeerCredential {
        alias: String,
        psk: String,
    },
    ChangeScope {
        principal_id: String,
        scope: String,
    },
    DropPeer {
        principal_id: String,
    },
    IdentityIntrospect {
        target_session: String,
    },
    /// Enumerate this relay's locally configured outbound peer aliases. Never
    /// forwarded and never dials a peer: it is origin-only routing-table
    /// discovery over the normalized `[[peers]]` configuration.
    ListRelays,
    /// Discover namespaces on this relay or, when `relay` names a configured
    /// outbound peer, on that peer. The requester is the authenticated Hello
    /// principal (never a spoofable wire field): the origin authorizes its `list`
    /// control, then forwards a request with `relay` cleared (a peer therefore
    /// never re-forwards); the receiving relay derives namespaces from its own
    /// bundle catalog and `GLOBAL` registry, filtered by the peer's ingress scope.
    DiscoverNamespaces {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relay: Option<String>,
    },
    /// Discover principals in one concrete `namespace` on the configured outbound
    /// peer named by `relay`. Local (no-relay) principal listing keeps using
    /// `List`; this variant is the cross-relay path only. The origin authorizes
    /// the authenticated requester then forwards with `relay` cleared; the
    /// receiving relay applies ingress-scope filtering over its own catalog.
    DiscoverPrincipals {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relay: Option<String>,
        namespace: String,
    },
}

/// Relay response protocol.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RelayResponse {
    BundleTransition {
        schema_version: String,
        action: String,
        bundles: Vec<BundleTransitionEntry>,
        changed_bundle_count: usize,
        degraded_bundle_count: usize,
        skipped_bundle_count: usize,
        failed_bundle_count: usize,
        changed_any: bool,
    },
    List {
        schema_version: String,
        bundle: ListedBundle,
    },
    Send {
        schema_version: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        requester_session: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        sender_display_name: Option<String>,
        /// Verified `principal_id` of the requester, present only when the
        /// requester's connection presented a store-backed credential; absent for
        /// socket-trust sessions.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        authenticated_identity: Option<String>,
        /// Advisory origin subject the requester was forwarded on behalf of.
        /// Echoed on a cross-relay ingress `Send` (the peer-supplied origin
        /// `principal_id`, honored only from a relay-principal requester); absent
        /// for a locally-originated send. Never an authorization input.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_behalf_of: Option<String>,
        results: Vec<SendResult>,
    },
    Look {
        schema_version: String,
        requester_session: String,
        target_session: String,
        captured_at: String,
        /// Verified `principal_id` of the requester, present only when the
        /// requester's connection presented a store-backed credential; absent
        /// for socket-trust sessions.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        authenticated_identity: Option<String>,
        /// Delegated principal the requester is acting on behalf of. Reserved
        /// for a future delegated-identity delta. Defined here so consumers can
        /// handle it without a breaking change when it is activated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_behalf_of: Option<String>,
        #[serde(flatten)]
        snapshot: LookSnapshotPayload,
    },
    Raww {
        schema_version: String,
        /// Always `queued`: raww delivery is asynchronous. The terminal
        /// delivery outcome is reported out-of-band via `delivery_outcome`
        /// stream events, not in this immediate response.
        status: String,
        target_session: String,
        transport: ListedSessionTransport,
        #[serde(skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
    },
    ChoicesPick {
        schema_version: String,
        status: String,
        choice_request_id: String,
        outcome: String,
        /// Relay-derived, association-bound actor that resolved the choice.
        /// Mirrors the `decided_by` field on the `choices.resolved` event.
        #[serde(skip_serializing_if = "Option::is_none")]
        decided_by: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason_code: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    ChoicesList {
        schema_version: String,
        pending_requests: Vec<PendingChoiceEntry>,
    },
    NewPeer {
        schema_version: String,
        principal_id: String,
        principal_type: String,
        /// Raw PSK; omitted when the credential was written to a file sink.
        #[serde(skip_serializing_if = "Option::is_none")]
        psk: Option<String>,
        /// Absolute path the PSK was written to; present only for the `path`
        /// and `config` credential destinations.
        #[serde(skip_serializing_if = "Option::is_none")]
        written_path: Option<String>,
        config_snippet: String,
        /// Advisories raised while registering. Carried in the payload because
        /// the relay is a separate process: its stderr reaches neither the CLI
        /// client nor an MCP caller. Omitted when the request raised none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        diagnostics: Vec<RelayDiagnostic>,
    },
    ChangePsk {
        schema_version: String,
        principal_id: String,
        /// Raw PSK; omitted when the credential was written to a file sink.
        #[serde(skip_serializing_if = "Option::is_none")]
        psk: Option<String>,
        /// Absolute path the PSK was written to; present only for the `path`
        /// and `config` credential destinations.
        #[serde(skip_serializing_if = "Option::is_none")]
        written_path: Option<String>,
    },
    InstallPeerCredential {
        schema_version: String,
        /// Local peer alias whose slot received the credential.
        alias: String,
        /// Absolute path the PSK was written to. The raw PSK never appears
        /// in this response.
        written_path: String,
    },
    ChangeScope {
        schema_version: String,
        principal_id: String,
        /// Canonical scope (`*`, comma-separated namespaces, or empty string
        /// for no rights).
        scope: String,
        /// Advisories raised while updating. Carried in the payload because
        /// the relay is a separate process: its stderr reaches neither the CLI
        /// client nor an MCP caller. Omitted when the request raised none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        diagnostics: Vec<RelayDiagnostic>,
    },
    DropPeer {
        schema_version: String,
        principal_id: String,
        principal_type: String,
        /// Relay-owned canonical credential file the operator may want to
        /// delete. Session principals only: a peer relay's credential lives
        /// under the *connecting* relay's state root, which this relay cannot
        /// observe, so reporting a locally-derived path would name a file that
        /// is not the operator's credential.
        #[serde(skip_serializing_if = "Option::is_none")]
        credential_path: Option<String>,
    },
    IdentityIntrospect {
        schema_version: String,
        /// Verified `principal_id` of the introspected session.
        principal_id: String,
        /// Expiry of the introspected principal's credential (ISO 8601).
        /// Present only when the principal has a bounded expiry; absent for
        /// principals that never expire, rather than a placeholder timestamp.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_at: Option<String>,
        /// Delegated principal the introspected session is acting on behalf of.
        /// Reserved: the setting mechanism lands in a later delta, so this is
        /// always absent for now. Defined here so consumers can handle it
        /// without a breaking change when it is activated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_behalf_of: Option<String>,
        /// True when the introspected session presented a store-backed
        /// credential; false for socket-trust sessions.
        verified: bool,
    },
    ListRelays {
        schema_version: String,
        relays: Vec<ListedRelay>,
    },
    DiscoverNamespaces {
        schema_version: String,
        namespaces: Vec<String>,
    },
    DiscoverPrincipals {
        schema_version: String,
        bundles: Vec<ListedBundle>,
    },
    Error {
        error: RelayError,
    },
}

/// One pending choice request entry returned by `RelayResponse::ChoicesList`.
///
/// Field set mirrors the `choices.requested` stream event payload.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct PendingChoiceEntry {
    pub message_id: String,
    pub choice_request_id: String,
    pub target_session: String,
    pub requested_kind: String,
    pub requested_details: Value,
    pub enqueued_at: String,
}
