//! BoundAdapter traffic operations: submit/look over the pipe,
//! traffic start, and choice-handler registration. Split from
//! `traffic.rs` (pending routing + reader thread) for size.

use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD as Base64};
use serde_json::{Value, json};

use super::inbound::dispatch_choice_frame;
use super::{
    ChoiceHandler, LOOK_KINDS, LookEntry, LookFreshness, LookSnapshot,
    LookSource, PersistHandler, ReaderBinding, SubmitMember, SubmitOutcome,
    TrafficFailure, spawn_reader_thread,
};
use crate::relay::supervisor::bind::HandshakeSelection;
use crate::relay::supervisor::bound::BoundAdapter;
use crate::relay::supervisor::pipe::write_frame_bounded;

impl BoundAdapter {
    /// Starts the traffic reader thread. Called once by the owner
    /// after the bind ping proves the peer; the hello exchange and
    /// ping keep their synchronous direct-read path before this.
    pub(crate) fn start_traffic(
        &self,
        selection: &HandshakeSelection,
        persist: Option<PersistHandler>,
    ) {
        if self.traffic.started() {
            return;
        }
        let reader = {
            let mut guard = self.inner.lock().expect("adapter poisoned");
            guard.reader.take()
        };
        let Some(reader) = reader else {
            return;
        };
        self.traffic.configure(selection);
        {
            let mut guard = self.inner.lock().expect("adapter poisoned");
            guard.traffic = Some(self.traffic.clone());
        }
        let binding = ReaderBinding {
            instance: self.owner.as_str().to_string(),
            target: self.target.clone(),
            generation: self.generation,
        };
        let handle = spawn_reader_thread(
            reader,
            self.traffic.clone(),
            self.writer.clone(),
            binding,
            persist,
        );
        *self.reader_thread.lock().expect("reader slot poisoned") =
            Some(handle);
    }

    /// Registers the operator-choice handler and dispatches any
    /// choices queued before registration.
    pub fn set_choice_handler(&self, handler: ChoiceHandler) {
        let queued = self.traffic.set_choice_handler(handler);
        for frame in &queued {
            dispatch_choice_frame(
                frame,
                &self.traffic,
                &self.writer,
                &self.target,
            );
        }
    }

    /// Drains latched lifecycle notifications in arrival order.
    pub fn drain_lifecycle(&self) -> Vec<Value> {
        self.traffic.drain_lifecycle()
    }

    fn ensure_traffic(&self) -> Result<(), TrafficFailure> {
        if self.traffic.started() {
            Ok(())
        } else {
            Err(TrafficFailure::NotStarted)
        }
    }

    fn write_op_frame(
        &self,
        frame: &Value,
        deadline: Instant,
    ) -> Result<(), TrafficFailure> {
        let cap = self.traffic.frame_cap();
        let text = frame.to_string();
        if text.len() as u64 > cap {
            return Err(TrafficFailure::Framing(format!(
                "outbound frame of {} bytes exceeds negotiated cap of {cap}",
                text.len()
            )));
        }
        let mut guard = self.writer.lock().expect("writer poisoned");
        let Some(stdin) = guard.as_mut() else {
            return Err(TrafficFailure::WriteFailed(
                "stdin already taken".to_string(),
            ));
        };
        write_frame_bounded(stdin, &text, deadline, cap)
            .map_err(|error| TrafficFailure::WriteFailed(error.to_string()))
    }

    /// Submits one declared unit through the bound generation.
    /// `deadline` is the ack watchdog bound; the default (`None`)
    /// is the largest negotiated ack deadline over the members'
    /// content types. Expiry and disconnect resolve
    /// `SubmissionUnknown` (bounded triggers), never a silent
    /// success.
    pub fn submit(
        &self,
        members: &[SubmitMember],
        correlation_id: &str,
        deadline: Option<Instant>,
    ) -> Result<SubmitOutcome, TrafficFailure> {
        let deadline = deadline.unwrap_or_else(|| {
            let window = members
                .iter()
                .map(|member| {
                    self.traffic.ack_deadline_for(&member.content_type)
                })
                .max()
                .unwrap_or(Duration::from_secs(30));
            Instant::now() + window
        });
        self.ensure_traffic()?;
        if members.is_empty() {
            return Err(TrafficFailure::Framing(
                "submit members must be non-empty".to_string(),
            ));
        }
        if self.traffic.disconnected() {
            return Ok(SubmitOutcome::TransportUnavailable);
        }
        let wire_id = self.traffic.mint_wire_id();
        self.traffic.register_outstanding(&wire_id);
        let (major, minor) = self.traffic.selected_versions();
        let rendered: Vec<Value> = members
            .iter()
            .map(|member| {
                json!({
                    "message_id": member.message_id,
                    "target_session": self.target,
                    "adapter_generation": self.generation,
                    "content_type": member.content_type,
                    "payload_b64": Base64.encode(&member.payload),
                })
            })
            .collect();
        let frame = json!({
            "jsonrpc": "2.0",
            "id": wire_id,
            "method": "adapter.submit",
            "params": {
                "protocol_major": major,
                "protocol_minor": minor,
                "runtime_instance": self.owner.as_str(),
                "target_session": self.target,
                "adapter_generation": self.generation,
                "correlation_id": correlation_id,
                "members": rendered,
            },
        });
        if let Err(error) = self.write_op_frame(&frame, deadline) {
            self.traffic.retire_outstanding(&wire_id);
            // A write that never fully left carries no submission
            // evidence either way; disconnect at write resolves
            // unknown (bytes may have partially left), anything
            // else is a local write failure.
            let _ = error;
            return Ok(if self.traffic.disconnected() {
                SubmitOutcome::SubmissionUnknown {
                    evidence_basis: Some(
                        "adapter disconnected during submit write".to_string(),
                    ),
                }
            } else {
                SubmitOutcome::TransportUnavailable
            });
        }
        let response = match self.traffic.wait_response(&wire_id, deadline) {
            Ok(frame) => frame,
            Err(TrafficFailure::Timeout) => {
                return Ok(SubmitOutcome::SubmissionUnknown {
                    evidence_basis: Some(
                        "ack deadline elapsed (watchdog)".to_string(),
                    ),
                });
            },
            Err(TrafficFailure::Disconnected) => {
                return Ok(SubmitOutcome::SubmissionUnknown {
                    evidence_basis: Some(
                        "adapter disconnected before ack".to_string(),
                    ),
                });
            },
            Err(error) => return Err(error),
        };
        parse_submit_response(&response, correlation_id)
    }

    /// Polls one look snapshot through the bound generation.
    pub fn look(
        &self,
        correlation_id: &str,
        lines: Option<u32>,
        offset: Option<u64>,
        prime_timeout_ms: u64,
        deadline: Instant,
    ) -> Result<LookSnapshot, TrafficFailure> {
        self.ensure_traffic()?;
        if self.traffic.disconnected() {
            return Err(TrafficFailure::Disconnected);
        }
        let wire_id = self.traffic.mint_wire_id();
        self.traffic.register_outstanding(&wire_id);
        let (major, minor) = self.traffic.selected_versions();
        let mut params = json!({
            "protocol_major": major,
            "protocol_minor": minor,
            "runtime_instance": self.owner.as_str(),
            "target_session": self.target,
            "adapter_generation": self.generation,
            "correlation_id": correlation_id,
            "look_handle_id": format!("look-{wire_id}"),
            "prime_timeout_ms": prime_timeout_ms,
        });
        if let Some(lines) = lines {
            params["lines"] = json!(lines);
        }
        if let Some(offset) = offset {
            params["offset"] = json!(offset);
        }
        let frame = json!({
            "jsonrpc": "2.0",
            "id": wire_id,
            "method": "relay.look",
            "params": params,
        });
        if let Err(error) = self.write_op_frame(&frame, deadline) {
            self.traffic.retire_outstanding(&wire_id);
            return Err(error);
        }
        let response = self.traffic.wait_response(&wire_id, deadline)?;
        parse_look_response(&response, correlation_id, self.generation)
    }
}

fn refusal_from_error_frame(frame: &Value) -> TrafficFailure {
    let data = frame.get("error").and_then(|error| error.get("data"));
    let code = data
        .and_then(|data| data.get("code"))
        .and_then(Value::as_str)
        .unwrap_or("adapter.error")
        .to_string();
    let reason = data
        .and_then(|data| data.get("reason"))
        .and_then(Value::as_str)
        .or_else(|| {
            frame
                .get("error")
                .and_then(|error| error.get("message"))
                .and_then(Value::as_str)
        })
        .unwrap_or("adapter refused the operation")
        .to_string();
    TrafficFailure::Refused { code, reason }
}

fn check_correlation(
    result: &Value,
    expected: &str,
) -> Result<(), TrafficFailure> {
    match result.get("correlation_id").and_then(Value::as_str) {
        Some(echo) if echo == expected => Ok(()),
        _ => Err(TrafficFailure::Framing(
            "response correlation_id does not echo the request".to_string(),
        )),
    }
}

pub(crate) fn parse_submit_response(
    frame: &Value,
    correlation_id: &str,
) -> Result<SubmitOutcome, TrafficFailure> {
    if frame.get("error").is_some() {
        return Err(refusal_from_error_frame(frame));
    }
    let result = frame.get("result").ok_or_else(|| {
        TrafficFailure::Framing("submit reply missing result".to_string())
    })?;
    check_correlation(result, correlation_id)?;
    let outcome =
        result
            .get("outcome")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                TrafficFailure::Framing(
                    "submit reply missing outcome".to_string(),
                )
            })?;
    let evidence_basis = result
        .get("evidence_basis")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    match outcome {
        "Submitted" => Ok(SubmitOutcome::Submitted),
        "RefusedBusy" => Ok(SubmitOutcome::RefusedBusy),
        "TransportUnavailable" => Ok(SubmitOutcome::TransportUnavailable),
        "SubmissionUnknown" => {
            if evidence_basis.is_none() {
                return Err(TrafficFailure::Framing(
                    "SubmissionUnknown reply missing evidence_basis"
                        .to_string(),
                ));
            }
            Ok(SubmitOutcome::SubmissionUnknown { evidence_basis })
        },
        other => Err(TrafficFailure::Framing(format!(
            "unknown submit outcome {other:?}"
        ))),
    }
}

pub(crate) fn parse_look_response(
    frame: &Value,
    correlation_id: &str,
    generation: u64,
) -> Result<LookSnapshot, TrafficFailure> {
    if frame.get("error").is_some() {
        return Err(refusal_from_error_frame(frame));
    }
    let framing = |reason: &str| TrafficFailure::Framing(reason.to_string());
    let result = frame
        .get("result")
        .ok_or_else(|| framing("look reply missing result"))?;
    check_correlation(result, correlation_id)?;
    let reply_generation = result
        .get("adapter_generation")
        .and_then(Value::as_u64)
        .ok_or_else(|| framing("look reply missing adapter_generation"))?;
    if reply_generation != generation {
        return Err(framing(
            "look reply generation does not match the bound generation",
        ));
    }
    let raw_entries = result
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| framing("look reply missing entries"))?;
    let mut entries = Vec::with_capacity(raw_entries.len());
    for raw in raw_entries {
        let kind = raw
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(|| framing("look entry missing kind"))?;
        if !LOOK_KINDS.contains(&kind) {
            return Err(TrafficFailure::Framing(format!(
                "unknown look entry kind {kind:?}"
            )));
        }
        entries.push(LookEntry {
            kind: kind.to_string(),
            seq: raw
                .get("seq")
                .and_then(Value::as_u64)
                .ok_or_else(|| framing("look entry missing seq"))?,
            text_base64: raw
                .get("text_b64")
                .and_then(Value::as_str)
                .ok_or_else(|| framing("look entry missing text_b64"))?
                .to_string(),
            truncated: raw
                .get("truncated")
                .and_then(Value::as_bool)
                .ok_or_else(|| framing("look entry missing truncated"))?,
            entry_meta: raw.get("entry_meta").cloned(),
        });
    }
    let freshness = match result.get("freshness").and_then(Value::as_str) {
        Some("fresh") => LookFreshness::Fresh,
        Some("stale") => LookFreshness::Stale,
        Some("initializing") => LookFreshness::Initializing,
        _ => {
            return Err(framing(
                "look reply freshness outside the closed enum",
            ));
        },
    };
    let source = match result.get("snapshot_source").and_then(Value::as_str) {
        Some("live") => LookSource::Live,
        Some("cache") => LookSource::Cache,
        Some("synthetic") => LookSource::Synthetic,
        Some("none") => LookSource::None,
        _ => {
            return Err(framing(
                "look reply snapshot_source outside the closed enum",
            ));
        },
    };
    Ok(LookSnapshot {
        entries_total: result
            .get("entries_total")
            .and_then(Value::as_u64)
            .ok_or_else(|| framing("look reply missing entries_total"))?,
        returned_entries_count: result
            .get("returned_entries_count")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                framing("look reply missing returned_entries_count")
            })?,
        entries,
        freshness,
        source,
        stale: result
            .get("stale")
            .and_then(Value::as_bool)
            .ok_or_else(|| framing("look reply missing stale"))?,
        discontinuity: result
            .get("discontinuity")
            .and_then(Value::as_bool)
            .ok_or_else(|| framing("look reply missing discontinuity"))?,
        stale_reason_code: result
            .get("stale_reason_code")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        snapshot_age_ms: result.get("snapshot_age_ms").and_then(Value::as_u64),
    })
}
