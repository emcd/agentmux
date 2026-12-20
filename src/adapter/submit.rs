//! `adapter.submit` execution and ack trichotomy.
//!
//! Single-flight turn gate with `RefusedBusy` as positive no-effect
//! evidence naming adapter single-flight; terminal outcomes use the
//! contract literals (`Submitted` / `TransportUnavailable` /
//! `SubmissionUnknown`) with `evidence_basis` on unknown and no-effect
//! outcomes. The gate limits turns, never Look/control progress.

use serde_json::{Value, json};

use super::Adapter;
use super::backend::{SubmitMember, SubmitTurn};
use super::binding::{CallKind, Direction};
use super::choice::{ChoiceResolver, GateDecision};
use super::{InFlightSubmit, PendingChoice, PendingSubmit};

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    STANDARD.decode(text).ok()
}

/// Wire outcome literal for a submit terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutcomeLiteral {
    Submitted,
    RefusedBusy,
    TransportUnavailable,
    SubmissionUnknown,
}

impl OutcomeLiteral {
    /// Returns the exact contract literal string.
    #[must_use]
    pub fn as_wire(&self) -> &'static str {
        match self {
            Self::Submitted => "Submitted",
            Self::RefusedBusy => "RefusedBusy",
            Self::TransportUnavailable => "TransportUnavailable",
            Self::SubmissionUnknown => "SubmissionUnknown",
        }
    }
}

/// Agent-effect evidence for one submit attempt, as observed by the
/// adapter's fake agent boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteEvidence {
    /// Bytes demonstrably left the outbox toward the agent.
    SubmittedOutbox,
    /// Serialization failed with demonstrably unbuffered bytes.
    SerializationFailedUnbuffered,
    /// Active-prompt refusal with demonstrably unbuffered bytes.
    PromptRefusedUnbuffered,
    /// No runtime exists to accept the write.
    NoRuntime,
    /// Write failed without proof that zero bytes left.
    FailedUnknown,
}

/// Maps attempt evidence to the contract outcome literal plus the
/// `evidence_basis` the outcome must carry.
#[must_use]
pub fn outcome_for_attempt(
    evidence: WriteEvidence,
) -> (OutcomeLiteral, &'static str) {
    match evidence {
        WriteEvidence::SubmittedOutbox => {
            (OutcomeLiteral::Submitted, "transport_ack")
        },
        WriteEvidence::SerializationFailedUnbuffered
        | WriteEvidence::PromptRefusedUnbuffered
        | WriteEvidence::NoRuntime => (
            OutcomeLiteral::TransportUnavailable,
            "provable_non_submission",
        ),
        WriteEvidence::FailedUnknown => {
            (OutcomeLiteral::SubmissionUnknown, "unproven_write")
        },
    }
}

/// Single-flight turn gate: one turn in flight per adapter. A submit
/// arriving while a turn is held is refused as `RefusedBusy` — positive
/// no-effect evidence, never relay refusal and never queued.
#[derive(Debug, Default)]
pub struct TurnGate {
    held_by: Option<String>,
}

impl TurnGate {
    /// Creates an idle gate.
    #[must_use]
    pub fn new() -> Self {
        Self { held_by: None }
    }

    /// Opens a turn for `correlation_id`, refusing while one is held.
    ///
    /// # Errors
    ///
    /// Returns the holding correlation when a turn is already in flight.
    pub fn begin(&mut self, correlation_id: String) -> Result<(), String> {
        if let Some(holder) = self.held_by.clone() {
            return Err(holder);
        }
        self.held_by = Some(correlation_id);
        Ok(())
    }

    /// Closes the held turn, returning its correlation id.
    pub fn complete(&mut self) -> Option<String> {
        self.held_by.take()
    }

    /// Reports whether a turn is currently held.
    #[must_use]
    pub fn is_held(&self) -> bool {
        self.held_by.is_some()
    }
}

impl Adapter<'_> {
    pub(crate) fn handle_submit(&mut self, envelope: &Value) -> Option<i32> {
        let Some(params) = envelope.get("params") else {
            self.answer_invalid(envelope.get("id"));
            return None;
        };
        if !self.check_binding(params) {
            self.answer_binding_mismatch(
                envelope.get("id"),
                envelope.get("params"),
            );
            return None;
        }
        let (Some(wire), Some(correlation)) =
            (self.wire_id_of(envelope), self.correlation_of(params))
        else {
            self.answer_invalid(envelope.get("id"));
            return None;
        };
        if self
            .table
            .note_inbound(wire, CallKind::Submit, Some(correlation.clone()))
            .is_err()
        {
            self.answer_binding_mismatch(
                envelope.get("id"),
                envelope.get("params"),
            );
            return None;
        }
        let (message_id, members) = match self.validate_members(params) {
            Ok(validated) => validated,
            Err(reason) => {
                self.answer_structural(
                    envelope.get("id"),
                    &correlation,
                    &reason,
                );
                self.table.retire(Direction::Inbound, wire);
                return None;
            },
        };
        // Admitted: binding, wire, correlation, and every member
        // validated. Only now does the request prove a live peer.
        self.observe_liveness();
        let null_id = Value::Null;
        let id = envelope.get("id").unwrap_or(&null_id);
        if self.turn.begin(correlation.clone()).is_err() {
            self.answer_submit(
                envelope.get("id"),
                &correlation,
                OutcomeLiteral::RefusedBusy,
                "adapter_single_flight",
            );
            self.table.retire(Direction::Inbound, wire);
            return None;
        }
        // Effect off the dispatch loop on the live path:
        // admission and control stay runnable while the write
        // runs, so a concurrent second submit is validated and
        // refused busy HERE, at admission, before any of its
        // bytes exist — never queued behind a successful first
        // turn. The scripted reference path and replay keep the
        // synchronous call (see `async_submit`).
        if !self.async_submit {
            let turn = self.backend.submit(&correlation, &members);
            return self.process_submit_turn(
                id,
                wire,
                &correlation,
                &message_id,
                turn,
            );
        }
        let (tx, rx) = std::sync::mpsc::channel::<SubmitTurn>();
        let backend = std::sync::Arc::clone(&self.backend);
        let worker_correlation = correlation.clone();
        let spawned = std::thread::Builder::new()
            .name("adapter-submit".to_string())
            .spawn(move || {
                let turn = backend.submit(&worker_correlation, &members);
                let _ = tx.send(turn);
            });
        match spawned {
            Ok(handle) => {
                self.in_flight_submit = Some(InFlightSubmit {
                    id: id.clone(),
                    inbound_wire: wire,
                    correlation,
                    message_id,
                    rx,
                    handle,
                });
            },
            Err(_) => {
                // The effect was never attempted: provable
                // non-submission, and the gate frees.
                drop(rx);
                self.complete_submit(
                    id,
                    wire,
                    &correlation,
                    OutcomeLiteral::TransportUnavailable,
                );
            },
        }
        None
    }

    /// Processes one completed submit effect: terminal ack inline,
    /// or the requestChoice raise that holds the turn open until
    /// its reply resolves it. Shared by the synchronous replay
    /// call and the live worker drain, so both paths ack
    /// identically.
    pub(crate) fn process_submit_turn(
        &mut self,
        id: &Value,
        wire: u64,
        correlation: &str,
        message_id: &str,
        turn: SubmitTurn,
    ) -> Option<i32> {
        let correlation = correlation.to_string();
        let Some(choice) = turn.choice else {
            self.complete_submit(id, wire, &correlation, turn.ack);
            return None;
        };
        let request_id = match self.table.mint(CallKind::RequestChoice, None) {
            Ok(id) => id,
            Err(_) => {
                self.complete_submit(
                    id,
                    wire,
                    &correlation,
                    OutcomeLiteral::SubmissionUnknown,
                );
                return None;
            },
        };
        let choice_correlation = format!("ch-{request_id}");
        self.table.set_correlation(
            Direction::Outbound,
            request_id,
            choice_correlation.clone(),
        );
        match self.choice_gate.request(&mut *self.sink) {
            GateDecision::Admit => {},
            GateDecision::Shed { .. } => {
                self.table.retire(Direction::Outbound, request_id);
                self.complete_submit(
                    id,
                    wire,
                    &correlation,
                    OutcomeLiteral::SubmissionUnknown,
                );
                return None;
            },
        }
        let deciders = if choice.deciders.is_empty() {
            vec![self.config.target_session.clone()]
        } else {
            choice.deciders.clone()
        };
        let options: Vec<Value> = choice
            .options
            .iter()
            .map(|option| {
                json!({
                    "option_id": option.option_id,
                    "name": option.name,
                    "species": option.species,
                })
            })
            .collect();
        let binding = self.binding.as_ref().expect("binding established");
        let request = json!({
            "jsonrpc": "2.0",
            "id": request_id.to_string(),
            "method": "adapter.requestChoice",
            "params": {
                "protocol_major": self.selected_major,
                "protocol_minor": self.selected_minor,
                "runtime_instance": binding.runtime_instance,
                "adapter_generation": binding.adapter_generation,
                "correlation_id": choice_correlation,
                "message_id": message_id,
                "target_session": binding.target_session,
                "decider_sessions": deciders,
                "title": choice.title,
                "species": choice.species,
                "details": choice.details,
                "options": options,
            },
        });
        if self.write_value(&request).is_err() {
            self.table.retire(Direction::Outbound, request_id);
            self.complete_submit(
                id,
                wire,
                &correlation,
                OutcomeLiteral::SubmissionUnknown,
            );
            return None;
        }
        self.pending_submit = Some(PendingSubmit {
            correlation,
            inbound_wire: wire,
            ack: turn.ack,
            choice: Some(PendingChoice {
                wire_id: request_id,
                resolver: ChoiceResolver::new(),
            }),
        });
        None
    }

    /// Drains one completed submit effect, if any, before the next
    /// frame is admitted: ack wire order matches admission order,
    /// and the single-flight gate frees (or holds, on unknown)
    /// exactly when the outcome is processed. A worker that
    /// vanished without sending (panic before its send) completes
    /// as unknown — the conservative retention.
    pub(crate) fn drain_submit_completion(&mut self) {
        // A fence-retired worker drains silently: its attempt was
        // already answered unknown at the hint, so a late outcome
        // must never ack twice or reopen the held turn. Reap the
        // handle once the worker finishes.
        if let Some(retired) = self.retired_submit.take() {
            if retired.handle.is_finished() {
                let _ = retired.handle.join();
            } else {
                self.retired_submit = Some(retired);
            }
        }
        let Some(inflight) = self.in_flight_submit.take() else {
            return;
        };
        match inflight.rx.try_recv() {
            Ok(turn) => {
                let _ = inflight.handle.join();
                self.process_submit_turn(
                    &inflight.id,
                    inflight.inbound_wire,
                    &inflight.correlation,
                    &inflight.message_id,
                    turn,
                );
            },
            Err(std::sync::mpsc::TryRecvError::Empty)
                if !inflight.handle.is_finished() =>
            {
                self.in_flight_submit = Some(inflight);
            },
            Err(_) => {
                let _ = inflight.handle.join();
                match inflight.rx.try_recv() {
                    Ok(turn) => {
                        self.process_submit_turn(
                            &inflight.id,
                            inflight.inbound_wire,
                            &inflight.correlation,
                            &inflight.message_id,
                            turn,
                        );
                    },
                    Err(_) => {
                        self.complete_submit(
                            &inflight.id,
                            inflight.inbound_wire,
                            &inflight.correlation,
                            OutcomeLiteral::SubmissionUnknown,
                        );
                    },
                }
            },
        }
    }

    /// Bounded wait for a submit worker to finish, for exit-path
    /// terminalization only. Polls completion instead of joining
    /// unboundedly: a wedged effect must not wedge exit — after
    /// the bound the caller detaches (dropping the handle) and
    /// the outcome channel is closed on drop. Returns whether
    /// the worker finished within the bound.
    pub(crate) fn join_worker_bounded(
        handle: &std::thread::JoinHandle<()>,
        bound: std::time::Duration,
    ) -> bool {
        let deadline = std::time::Instant::now() + bound;
        while !handle.is_finished() {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        true
    }

    pub(crate) fn complete_submit(
        &mut self,
        id: &Value,
        inbound_wire: u64,
        correlation: &str,
        outcome: OutcomeLiteral,
    ) {
        let (literal, evidence) = match outcome {
            OutcomeLiteral::Submitted => {
                outcome_for_attempt(WriteEvidence::SubmittedOutbox)
            },
            OutcomeLiteral::TransportUnavailable => {
                outcome_for_attempt(WriteEvidence::NoRuntime)
            },
            OutcomeLiteral::SubmissionUnknown => {
                outcome_for_attempt(WriteEvidence::FailedUnknown)
            },
            OutcomeLiteral::RefusedBusy => {
                (OutcomeLiteral::RefusedBusy, "adapter_single_flight")
            },
        };
        let mut result = json!({
            "outcome": literal.as_wire(),
            "correlation_id": correlation,
        });
        if literal != OutcomeLiteral::Submitted {
            result["evidence_basis"] = Value::String(evidence.to_string());
        }
        // Terminal submit outcomes are ack traffic: the frozen
        // priority lane carries ack resolution exempt from data caps.
        let _ = self.write_control(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }));
        // An unknown outcome never releases the single-flight gate:
        // the attempt may still be live, and only observed cessation
        // frees its slot. Every other terminal outcome releases it.
        if outcome != OutcomeLiteral::SubmissionUnknown {
            self.turn.complete();
        }
        self.table.retire(Direction::Inbound, inbound_wire);
        // Turn markers never follow a busy refusal: a refused submit
        // claimed no turn, so marking one invents resume state for
        // an attempt that never ran. Every other terminal outcome
        // (submitted, unknown, provable non-submission) keeps the
        // marker — the adapter-owned resume record of the attempt.
        // Backends that complete after the ack (live ACP) defer to
        // their completion queue instead of marking at the write.
        if outcome != OutcomeLiteral::RefusedBusy
            && self.backend.persist_on_ack(correlation)
        {
            self.maybe_persist_turn(correlation);
        } else if outcome == OutcomeLiteral::Submitted
            && !self.backend.persist_on_ack(correlation)
        {
            // Deferred-persistence backend: the marker waits until
            // the backend reports this turn complete, and then
            // emits only behind this ack. Recording the ack here
            // (after its frame is enqueued above) is what makes
            // the later marker causal rather than merely ordered
            // by poll timing.
            self.acked_correlations.insert(correlation.to_string());
        }
    }

    pub(crate) fn answer_submit(
        &mut self,
        id: Option<&Value>,
        correlation: &str,
        outcome: OutcomeLiteral,
        evidence: &str,
    ) {
        // Submit refusals are ack traffic like terminal outcomes.
        let _ = self.write_control(&json!({
            "jsonrpc": "2.0",
            "id": id.cloned().unwrap_or(Value::Null),
            "result": {
                "outcome": outcome.as_wire(),
                "correlation_id": correlation,
                "evidence_basis": evidence,
            },
        }));
    }

    /// Validates EVERY submit member, not only the first: target and
    /// generation binding, known content type (never a default
    /// latency), and a present string payload that decodes as base64.
    /// A missing or non-string payload is refused, never defaulted to
    /// "". Returns the first member's message id plus every member's
    /// decoded effect input, in order; every member must carry one.
    pub(crate) fn validate_members(
        &self,
        params: &Value,
    ) -> Result<(String, Vec<SubmitMember>), String> {
        let members =
            params.get("members").and_then(Value::as_array).ok_or_else(
                || "submit members must be a non-empty array".to_string(),
            )?;
        if members.is_empty() {
            return Err("submit members must be a non-empty array".to_string());
        }
        let binding = self
            .binding
            .as_ref()
            .ok_or_else(|| "no captured binding for submit".to_string())?;
        let mut decoded = Vec::with_capacity(members.len());
        for (index, member) in members.iter().enumerate() {
            let position = format!("member {index}");
            let message_id = member
                .get("message_id")
                .and_then(Value::as_str)
                .filter(|message_id| !message_id.is_empty())
                .ok_or_else(|| format!("{position} needs a message id"))?;
            let target = member
                .get("target_session")
                .and_then(Value::as_str)
                .unwrap_or("");
            if target != binding.target_session {
                return Err(
                    "submit member names an unbound target".to_string()
                );
            }
            let generation =
                member.get("adapter_generation").and_then(Value::as_u64);
            if generation != Some(binding.adapter_generation) {
                return Err(
                    "submit member names a stale generation".to_string()
                );
            }
            let content_type = member
                .get("content_type")
                .and_then(Value::as_str)
                .unwrap_or("");
            if content_type.is_empty() {
                return Err("submit member needs a content type".to_string());
            }
            if !self
                .config
                .proposal
                .latency_declarations
                .contains_key(content_type)
            {
                return Err(format!("unknown content type {content_type:?}"));
            }
            let payload = match member
                .get("payload_b64")
                .and_then(Value::as_str)
            {
                Some(payload) => base64_decode(payload).ok_or_else(|| {
                    "submit member payload is not base64".to_string()
                })?,
                None => {
                    return Err(
                        "submit member payload is not base64".to_string()
                    );
                },
            };
            decoded.push(SubmitMember {
                message_id: message_id.to_string(),
                content_type: content_type.to_string(),
                payload,
            });
        }
        let message_id = decoded
            .first()
            .map(|member| member.message_id.clone())
            .ok_or_else(|| "submit member needs a message id".to_string())?;
        Ok((message_id, decoded))
    }
}
