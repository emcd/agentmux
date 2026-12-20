//! Agent-effect boundary behind the adapter wire engine.
//!
//! The wire engine (`Adapter`) speaks the frozen contract; the effect
//! boundary performs it. Scripted fixtures drive the reference adapter
//! through one implementation of this trait; live transports (tmux
//! panes, pty children) drive real adapters through others. The trait
//! carries plain types only — no product imports cross here, so the
//! no-back-edge lint holding `src/adapter/` is unaffected by however
//! many backends land beside it.
//!
//! Two rules live here because every backend honors them identically:
//!
//! - The terminator decides the evidence category. A successful unit
//!   write reports `Submitted` only when the unit ends in a line
//!   terminator; master/pane acceptance without one leaves receipt
//!   unproven in every mode, so the unit reports `SubmissionUnknown`.
//!   An empty unit has no terminator and reports unknown too.
//! - Single-target scope is enforced by the supervisor; the adapter
//!   answers look polls for any other target synthetic-stale
//!   immediately, never fresh and never held.

use super::choice::ChoiceResolution;
use super::submit::{OutcomeLiteral, WriteEvidence};

/// One submit member's effect input: identity plus decoded bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmitMember {
    pub message_id: String,
    pub content_type: String,
    pub payload: Vec<u8>,
}

/// One choice option in a backend-raised choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceOptionSpec {
    pub option_id: String,
    pub name: String,
    pub species: String,
}

/// A backend-raised choice request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceRequestSpec {
    pub title: String,
    pub species: String,
    pub details: String,
    pub deciders: Vec<String>,
    pub options: Vec<ChoiceOptionSpec>,
}

/// What one submit attempt does at the effect boundary: the turn's
/// terminal ack, plus an optional choice that must resolve before the
/// turn completes. A backend that never raises choices always returns
/// `choice: None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmitTurn {
    pub ack: OutcomeLiteral,
    pub choice: Option<ChoiceRequestSpec>,
}

/// One live snapshot entry, already text (base64 at render).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveEntry {
    pub kind: String,
    pub seq: u64,
    pub text: String,
    pub truncated: bool,
    /// Opaque kind-specific structured data rendered as `entry_meta`
    /// on the wire; live terminal backends carry none.
    pub entry_meta: Option<serde_json::Value>,
}

/// A look poll's outcome at the effect boundary: live entries, not
/// yet available (prime-wait may hold), or unavailable with a
/// stale reason (answered synthetic-stale immediately, never held).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnapshotPoll {
    Available(Vec<LiveEntry>),
    NotYet,
    Unavailable { reason: &'static str },
}

/// The agent-effect boundary. Methods take `&self`: backends hold
/// their mutable state behind interior mutability (mutexes, channels),
/// so snapshot and submit paths share one borrow shape.
pub trait EffectBoundary {
    /// Performs one submit unit (all members, in order) and reports
    /// the turn it opens: the terminal ack plus an optional choice
    /// that must resolve before the turn completes.
    fn submit(
        &self,
        correlation: &str,
        members: &[SubmitMember],
    ) -> SubmitTurn;

    /// Polls the current snapshot for `target_session`. `anchor_ms`
    /// is the first-poll time for the stable look handle, `now_ms`
    /// the present clock reading; scripted delays key off both,
    /// live transports off child liveness.
    fn poll_snapshot(
        &self,
        target: &str,
        anchor_ms: u64,
        now_ms: u64,
    ) -> SnapshotPoll;

    /// Delivers one resolved choice outcome to the backend, after
    /// the engine has recorded it (record-before-respond): a backend
    /// whose choice came from a live peer — an ACP agent's parked
    /// permission request above all — answers that peer here, so the
    /// peer observes the outcome only after the record exists.
    /// Backends that never raise choices leave the default no-op.
    /// Fence and teardown cancellations do not call this: they
    /// coincide with backend teardown, which kills the peer.
    fn choice_resolved(&self, resolution: &ChoiceResolution) {
        let _ = resolution;
    }

    /// Whether a Submitted ack alone may originate the per-turn
    /// persist marker. Backends whose turns complete after the ack
    /// (live ACP: permission holds the ack, completion follows the
    /// answer) return false and queue completed correlations via
    /// [`Self::take_completed_turns`] instead; only genuine
    /// completions then mark. Refused and unknown outcomes never
    /// mark under either shape.
    fn persist_on_ack(&self, _correlation: &str) -> bool {
        true
    }

    /// Drains correlations of turns the backend has observed
    /// complete since the last drain; the engine originates one
    /// persist marker per correlation returned. Default: none
    /// (ack-driven persistence only).
    fn take_completed_turns(&self) -> Vec<String> {
        Vec::new()
    }

    /// Drains correlations whose attempts definitively cannot
    /// complete (protocol error, disconnect, no-runtime): the
    /// engine retires their deferred-persist bookkeeping on this
    /// explicit evidence alone — never by inference from a later
    /// submit's ack, which proves nothing about an earlier turn
    /// whose completion report may merely be delayed. Default:
    /// none (ack-driven backends hold no deferred state).
    fn take_dead_turns(&self) -> Vec<String> {
        Vec::new()
    }
}

/// Maps a unit write's outcome to attempt evidence under the
/// terminator rule: `write_ok` false means bytes may have partially
/// landed (unknown, never no-effect); true with a trailing newline
/// proves submission; true without one leaves receipt unproven.
#[must_use]
pub fn terminal_write_evidence(write_ok: bool, bytes: &[u8]) -> WriteEvidence {
    if !write_ok {
        return WriteEvidence::FailedUnknown;
    }
    if bytes.last() == Some(&b'\n') {
        WriteEvidence::SubmittedOutbox
    } else {
        WriteEvidence::FailedUnknown
    }
}

#[cfg(test)]
mod tests {
    use super::super::submit::WriteEvidence;
    use super::terminal_write_evidence;

    #[test]
    fn terminated_write_is_submitted() {
        assert_eq!(
            terminal_write_evidence(true, b"hello\n"),
            WriteEvidence::SubmittedOutbox
        );
    }

    #[test]
    fn unterminated_write_is_unknown() {
        assert_eq!(
            terminal_write_evidence(true, b"hello"),
            WriteEvidence::FailedUnknown
        );
    }

    #[test]
    fn empty_write_is_unknown() {
        assert_eq!(
            terminal_write_evidence(true, b""),
            WriteEvidence::FailedUnknown
        );
    }

    #[test]
    fn failed_write_is_unknown_not_no_effect() {
        assert_eq!(
            terminal_write_evidence(false, b"hello\n"),
            WriteEvidence::FailedUnknown
        );
        assert_eq!(
            terminal_write_evidence(false, b"hello"),
            WriteEvidence::FailedUnknown
        );
    }
}
