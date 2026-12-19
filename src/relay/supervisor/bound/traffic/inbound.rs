//! Inbound adapter-originated request handling: choice and
//! persist dispatch, with binding/version validation before any
//! handler or store sees a frame. Split from `traffic.rs`
//! (pending routing + reader thread) for size.

use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD as Base64};
use serde_json::{Value, json};

use super::{
    ChoiceOption, ChoiceOutcome, ChoiceRequest, FrameWriter, PendingTraffic,
    PersistHandler, PersistOutcome, PersistRequest, ReaderBinding,
    error_reply, write_frame,
};

/// Parses and shape-validates one inbound choice request.
/// `Err(reason)` is a validation failure answered as a wire
/// error — never handed to the operator chooser.
fn parse_choice_request(
    params: &Value,
    default_target: &str,
) -> Result<ChoiceRequest, String> {
    let correlation_id = params
        .get("correlation_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or("choice missing correlation_id")?;
    let title = params
        .get("title")
        .and_then(Value::as_str)
        .ok_or("choice missing title")?;
    let species = params
        .get("species")
        .and_then(Value::as_str)
        .ok_or("choice missing species")?;
    let details = params
        .get("details")
        .filter(|value| !value.is_null())
        .cloned()
        .ok_or("choice missing details")?;
    let raw_options = params
        .get("options")
        .and_then(Value::as_array)
        .ok_or("choice missing options")?;
    if raw_options.is_empty() {
        return Err("choice options must be non-empty".to_string());
    }
    let mut options = Vec::with_capacity(raw_options.len());
    for option in raw_options {
        options.push(ChoiceOption {
            option_id: option
                .get("option_id")
                .and_then(Value::as_str)
                .ok_or("choice option missing option_id")?
                .to_string(),
            name: option
                .get("name")
                .and_then(Value::as_str)
                .ok_or("choice option missing name")?
                .to_string(),
            species: option
                .get("species")
                .and_then(Value::as_str)
                .ok_or("choice option missing species")?
                .to_string(),
        });
    }
    Ok(ChoiceRequest {
        correlation_id: correlation_id.to_string(),
        message_id: params
            .get("message_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        target_session: params
            .get("target_session")
            .and_then(Value::as_str)
            .unwrap_or(default_target)
            .to_string(),
        decider_sessions: params
            .get("decider_sessions")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_else(|| vec![default_target.to_string()]),
        title: title.to_string(),
        species: species.to_string(),
        details,
        options,
    })
}

fn choice_outcome_value(outcome: &ChoiceOutcome) -> Value {
    match outcome {
        ChoiceOutcome::Chosen {
            option_id,
            decided_by,
        } => json!({
            "chosen": {
                "option_id": option_id,
                "decided_by": decided_by,
            }
        }),
        ChoiceOutcome::Cancelled {
            decided_by,
            reason_code,
            reason,
        } => {
            let mut cancelled = json!({ "reason_code": reason_code });
            if let Some(decided_by) = decided_by {
                cancelled["decided_by"] = json!(decided_by);
            }
            if let Some(reason) = reason {
                cancelled["reason"] = json!(reason);
            }
            json!({ "cancelled": cancelled })
        },
    }
}

/// Dispatches one already-parsed inbound choice frame to a
/// handler on its own thread and writes the reply when the
/// operator decision lands. Shared by the reader route and the
/// pre-handler queue drain.
pub(crate) fn dispatch_choice_frame(
    frame: &Value,
    pending: &Arc<PendingTraffic>,
    writer: &FrameWriter,
    default_target: &str,
) {
    let Some(id) = frame.get("id").cloned() else {
        return;
    };
    let cap = pending.frame_cap();
    let params = frame.get("params").cloned().unwrap_or(Value::Null);
    let request = match parse_choice_request(&params, default_target) {
        Ok(request) => request,
        Err(reason) => {
            let _ = write_frame(
                writer,
                &error_reply(&id, "relay.framing", &reason),
                cap,
                Instant::now() + Duration::from_secs(5),
            );
            return;
        },
    };
    let Some(handler) = pending.take_choice_handler() else {
        // Caller (reader route) queues pre-handler frames itself;
        // reaching here with no handler means a drain raced a
        // handler swap — requeue bounded or cancel honestly.
        if pending.enqueue_choice(frame.clone()).is_err() {
            let _ = write_frame(
                writer,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "correlation_id": request.correlation_id,
                        "outcome": choice_outcome_value(&ChoiceOutcome::Cancelled {
                            decided_by: None,
                            reason_code: "relay.queue_full".to_string(),
                            reason: Some("no choice handler registered".to_string()),
                        }),
                    },
                }),
                cap,
                Instant::now() + Duration::from_secs(5),
            );
        }
        return;
    };
    let writer = writer.clone();
    std::thread::Builder::new()
        .name("adapter-choice".to_string())
        .spawn(move || {
            let outcome = handler(request.clone());
            let reply = json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "correlation_id": request.correlation_id,
                    "outcome": choice_outcome_value(&outcome),
                },
            });
            let _ = write_frame(
                &writer,
                &reply,
                cap,
                Instant::now() + Duration::from_secs(30),
            );
        })
        .expect("choice dispatch thread spawns");
    let _ = pending;
}

/// Handles one inbound persistState frame: shape/tag validation
/// inline (validation failures are wire errors), store commit on
/// a short thread, reply only after commit-or-refusal.
pub(crate) fn handle_persist_frame(
    frame: &Value,
    binding: &ReaderBinding,
    persist: &Option<PersistHandler>,
    writer: &FrameWriter,
    cap: u64,
) {
    let Some(id) = frame.get("id").cloned() else {
        return;
    };
    let params = frame.get("params").cloned().unwrap_or(Value::Null);
    let correlation_id = params
        .get("correlation_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let reply_error = |writer: &FrameWriter, reason: String| {
        let _ = write_frame(
            writer,
            &error_reply(&id, "relay.framing", &reason),
            cap,
            Instant::now() + Duration::from_secs(5),
        );
    };
    let tag = params.get("tag").cloned().unwrap_or(Value::Null);
    let tag_instance = tag.get("runtime_instance").and_then(Value::as_str);
    let tag_target = tag.get("target_session").and_then(Value::as_str);
    let tag_generation = tag.get("adapter_generation").and_then(Value::as_u64);
    if tag_instance != Some(binding.instance.as_str())
        || tag_target != Some(binding.target.as_str())
        || tag_generation != Some(binding.generation)
    {
        reply_error(
            writer,
            "persist tag does not match the bound generation".to_string(),
        );
        return;
    }
    let write_id = match params.get("write_id").and_then(Value::as_str) {
        Some(write_id) if !write_id.is_empty() => write_id.to_string(),
        _ => {
            reply_error(writer, "persist missing write_id".to_string());
            return;
        },
    };
    let blob_text = match params.get("blob_b64").and_then(Value::as_str) {
        Some(blob) => blob.to_string(),
        None => {
            reply_error(writer, "persist missing blob_b64".to_string());
            return;
        },
    };
    let blob = match Base64.decode(blob_text.as_str()) {
        Ok(blob) => blob,
        Err(_) => {
            reply_error(writer, "persist blob_b64 is not base64".to_string());
            return;
        },
    };
    let Some(handler) = persist.clone() else {
        reply_error(writer, "no persist handler registered".to_string());
        return;
    };
    let writer = writer.clone();
    let tag_generation = binding.generation;
    std::thread::Builder::new()
        .name("adapter-persist".to_string())
        .spawn(move || {
            let outcome = handler(PersistRequest {
                write_id,
                blob,
                tag_generation,
            });
            let reply = match outcome {
                PersistOutcome::Persisted => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "correlation_id": correlation_id,
                        "persisted": true,
                    },
                }),
                PersistOutcome::RefusedSuperseded
                | PersistOutcome::RefusedRetention => {
                    let code = if outcome == PersistOutcome::RefusedSuperseded
                    {
                        "superseded-generation"
                    } else {
                        "retention-full"
                    };
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "correlation_id": correlation_id,
                            "persisted": false,
                            "refusal_code": code,
                        },
                    })
                },
                PersistOutcome::Invalid(reason) => {
                    error_reply(&id, "relay.framing", &reason)
                },
            };
            let _ = write_frame(
                &writer,
                &reply,
                cap,
                Instant::now() + Duration::from_secs(30),
            );
        })
        .expect("persist dispatch thread spawns");
}

/// Validates inbound request params against the selected
/// versions and the full binding triple. Applied to every
/// adapter-originated request (choice, persist) before any
/// handler or store sees it: outer params must independently
/// match, inner tags are checked again downstream.
pub(crate) fn validate_inbound_params(
    params: &Value,
    binding: &ReaderBinding,
    pending: &PendingTraffic,
) -> Result<(), String> {
    let (major, minor) = pending.selected_versions();
    let offered_major = params
        .get("protocol_major")
        .and_then(Value::as_u64)
        .ok_or("inbound params missing protocol_major")?;
    let offered_minor = params
        .get("protocol_minor")
        .and_then(Value::as_u64)
        .ok_or("inbound params missing protocol_minor")?;
    if offered_major != u64::from(major) || offered_minor != u64::from(minor) {
        return Err(format!(
            "inbound params version {offered_major}.{offered_minor} \
             does not match selected {major}.{minor}"
        ));
    }
    if params.get("runtime_instance").and_then(Value::as_str)
        != Some(binding.instance.as_str())
    {
        return Err(
            "inbound params runtime_instance does not match the bound instance"
                .to_string(),
        );
    }
    if params.get("target_session").and_then(Value::as_str)
        != Some(binding.target.as_str())
    {
        return Err(
            "inbound params target_session does not match the bound target"
                .to_string(),
        );
    }
    if params.get("adapter_generation").and_then(Value::as_u64)
        != Some(binding.generation)
    {
        return Err(
            "inbound params adapter_generation does not match the bound generation"
                .to_string(),
        );
    }
    Ok(())
}
