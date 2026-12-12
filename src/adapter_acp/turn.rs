//! One framed `session/prompt` write per submit, with the
//! submission-evidence trichotomy drawn from write evidence.
//!
//! The framed write is the delivery boundary: [`SubmitReply::Submitted`]
//! resolves immediately after the write succeeds, before replay-buffer
//! locks or dispatch callbacks run. The turn's later completion,
//! permission requests, or connection close are target-health
//! observability — never a second delivery outcome. The single-flight
//! gate refuses concurrent turns with [`SubmitReply::RefusedBusy`]
//! (first-class no-effect, adapter single-flight, nothing queued).
//! Serialization failure is provable no-effect
//! ([`SubmitReply::TransportUnavailable`], nothing written); a write or
//! flush error without proof that zero bytes left is
//! [`SubmitReply::SubmissionUnknown`] carrying its evidence basis. One
//! framed write carries exactly the declared members, so one reply
//! answers for all of them.

use std::collections::HashMap;

use crate::protocol::replay::{PendingToolCall, ReplayEntry, UserSource};

use super::agent::{AgentPipe, PromptSendError, PromptTicket};
use super::replay_buf::{append_replay_entries, append_text_lines};

/// Single-flight gate for turns: one framed write in flight at most.
/// A second submit while one is outstanding refuses; it never queues.
#[derive(Debug, Default)]
pub struct TurnGate {
    held: bool,
}

impl TurnGate {
    /// Creates an idle gate.
    #[must_use]
    pub fn new() -> Self {
        Self { held: false }
    }

    /// Opens a turn, refusing while one is held.
    pub fn begin(&mut self) -> bool {
        if self.held {
            return false;
        }
        self.held = true;
        true
    }

    /// Releases the gate; idempotent.
    pub fn release(&mut self) {
        self.held = false;
    }
}

/// What one `adapter.submit` proved, in wire literals. The prompt-path
/// `User` entry is appended only on `Submitted`: evidence first, then
/// buffer locks — the locks must never interpose between the write
/// and the evidence that proves it happened.
#[derive(Debug, PartialEq, Eq)]
pub enum SubmitReply {
    Submitted,
    RefusedBusy,
    TransportUnavailable { basis: String },
    SubmissionUnknown { basis: String },
}

/// A dispatched turn: the prompt ticket whose completion the observer
/// polls in slices, keeping fence and cancel traffic flowing. Members
/// are already resolved; observation settles readiness only.
pub struct DispatchedTurn {
    pub ticket: PromptTicket,
}

/// Submits one prompt as an ACP turn: gate, framed write, evidence,
/// then the prompt-path buffer append. The completion arrives later
/// on the returned ticket; observation belongs to the run loop, never
/// to this call.
pub fn submit_turn(
    gate: &mut TurnGate,
    pipe: &mut AgentPipe,
    session_id: &str,
    prompt: &str,
    buffer: &mut Vec<ReplayEntry>,
    pending_calls: &mut HashMap<String, PendingToolCall>,
) -> (SubmitReply, Option<DispatchedTurn>) {
    if !gate.begin() {
        return (SubmitReply::RefusedBusy, None);
    }
    let ticket = match pipe.send_prompt(session_id, prompt) {
        Ok(ticket) => ticket,
        Err(PromptSendError::Busy) => {
            gate.release();
            return (SubmitReply::RefusedBusy, None);
        },
        Err(PromptSendError::Serialize(reason)) => {
            gate.release();
            return (
                SubmitReply::TransportUnavailable { basis: reason },
                None,
            );
        },
        Err(PromptSendError::Transport(reason)) => {
            gate.release();
            return (SubmitReply::SubmissionUnknown { basis: reason }, None);
        },
    };
    let mut user_lines: Vec<String> = Vec::new();
    append_text_lines(prompt, &mut user_lines);
    if !user_lines.is_empty() {
        append_replay_entries(
            buffer,
            pending_calls,
            vec![ReplayEntry::User {
                lines: user_lines,
                source: UserSource::PromptPath,
            }],
        );
    }
    (SubmitReply::Submitted, Some(DispatchedTurn { ticket }))
}
