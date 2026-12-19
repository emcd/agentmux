//! The adapter-channel seam: how a wire-backed transport reaches
//! its supervised adapter instance without importing relay types.
//!
//! The relay implements [`AdapterChannel`] over its bound
//! generation (submit/look operations, fence delegation, choice
//! handler registration); the wire transport holds an opaque
//! `Arc<dyn AdapterChannel>` exactly the way other transports
//! hold `MailboxConsumer` and `Chooser` handles. Channel types
//! are this layer's own vocabulary — the relay-side implementation
//! maps wire shapes onto them, so `src/transports` never names a
//! supervisor type.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::TransportError;

/// One rendered submit member for the adapter channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelSubmitMember {
    pub message_id: String,
    pub content_type: String,
    pub payload: Vec<u8>,
}

/// Terminal submit outcome literals, transport-layer spelling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChannelSubmitOutcome {
    Submitted,
    RefusedBusy,
    TransportUnavailable,
    SubmissionUnknown { evidence_basis: Option<String> },
}

/// One validated look entry off the wire.
#[derive(Clone, Debug, PartialEq)]
pub struct ChannelLookEntry {
    pub kind: String,
    pub seq: u64,
    pub text_base64: String,
    pub truncated: bool,
    pub entry_meta: Option<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelLookFreshness {
    Fresh,
    Stale,
    Initializing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelLookSource {
    Live,
    Cache,
    Synthetic,
    None,
}

/// A validated look snapshot off the wire.
#[derive(Clone, Debug, PartialEq)]
pub struct ChannelLookSnapshot {
    pub entries: Vec<ChannelLookEntry>,
    pub entries_total: u64,
    pub returned_entries_count: u64,
    pub freshness: ChannelLookFreshness,
    pub source: ChannelLookSource,
    pub stale: bool,
    pub discontinuity: bool,
    pub stale_reason_code: Option<String>,
    pub snapshot_age_ms: Option<u64>,
}

/// One adapter-originated choice request, correlation-native.
#[derive(Clone, Debug, PartialEq)]
pub struct ChannelChoiceRequest {
    pub correlation_id: String,
    pub message_id: String,
    pub target_session: String,
    pub decider_sessions: Vec<String>,
    pub title: String,
    pub species: String,
    pub details: Value,
    pub options: Vec<ChannelChoiceOption>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelChoiceOption {
    pub option_id: String,
    pub name: String,
    pub species: String,
}

/// The operator decision for one channel choice request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChannelChoiceOutcome {
    Chosen {
        option_id: String,
        decided_by: String,
    },
    Cancelled {
        decided_by: Option<String>,
        reason_code: String,
        reason: Option<String>,
    },
}

/// Blocking operator-choice resolver registered by the wire
/// transport at startup; invoked off the pipe-read path.
pub type ChannelChoiceHandler =
    Arc<dyn Fn(ChannelChoiceRequest) -> ChannelChoiceOutcome + Send + Sync>;

/// The supervised adapter instance as the wire transport sees it.
pub trait AdapterChannel: Send + Sync {
    /// Submits one declared unit. `deadline: None` lets the
    /// supervisor apply the negotiated ack watchdog.
    fn submit(
        &self,
        members: &[ChannelSubmitMember],
        correlation_id: &str,
        deadline: Option<Instant>,
    ) -> Result<ChannelSubmitOutcome, TransportError>;

    /// Polls one look snapshot through the bound generation.
    fn look(
        &self,
        correlation_id: &str,
        lines: Option<u32>,
        offset: Option<u64>,
        prime_timeout_ms: u64,
        deadline: Instant,
    ) -> Result<ChannelLookSnapshot, TransportError>;

    /// Cooperative fence mark for this generation.
    fn fence_generation(&self);

    /// Forced termination of the generation's effect set.
    fn terminate_generation(&self);

    /// Whether the generation's cessation has been observed
    /// (the full custody predicate, group-empty included).
    fn generation_ceased(&self) -> bool;

    /// Whether the child has exited and its pipe reached EOF —
    /// the transport-fence observation. Deliberately weaker
    /// than [`AdapterChannel::generation_ceased`]: the retained
    /// zombie keeps the process group non-empty on the trait
    /// route, so group-empty proof belongs to the owner's
    /// retire/teardown (which reaps), while this answers only
    /// "can no longer write". Replacement admission still gates
    /// on the owner's retire verdict, never on this alone.
    fn generation_exited(&self) -> bool;

    /// Whether this generation has been marked fenced.
    fn fenced(&self) -> bool;

    /// Whether the instance is present and its pipe is live.
    fn reachable(&self) -> bool;

    /// Content types declared at bind, sorted.
    fn content_types(&self) -> Vec<String>;

    /// Outer grace added to an adapter-side prime-wait when the
    /// relay-side look deadline is computed (the largest
    /// negotiated ack deadline).
    fn look_window(&self) -> Duration;

    /// Registers the operator-choice handler; choices raised
    /// before registration are queued by the supervisor core.
    fn set_choice_handler(&self, handler: ChannelChoiceHandler);
}
