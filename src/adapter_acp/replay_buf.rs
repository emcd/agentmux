//! Replay-buffer ingestion for the ACP profile.
//!
//! Faithful port of the in-process ingestion rules (`crate::acp::replay`
//! plus the text helper): same coalescence, same wire-order
//! preservation, same cap enforcement with pending-position
//! maintenance, same entry shapes — the look snapshot contract is
//! identical whether the buffer lives in-process or across the wire.
//! The single deliberate delta: diagnostics go to the injected
//! [`DiagnosticSink`] instead of the global inscription path, which
//! would be a back-edge from this tree. Entry types come from
//! [`crate::protocol::replay`], neutral ground for both directions.

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::adapter::choice::{DiagnosticEntry, DiagnosticSink};
use crate::protocol::{
    ToolCallStatus,
    replay::{PendingToolCall, ReplayEntry, UserSource},
};

/// Maximum replay-buffer entries; overflow drains oldest-first with
/// pending-position maintenance, never silent eviction of live ids.
pub const REPLAY_BUFFER_MAX_ENTRIES: usize = 1000;

/// Splits a text field into non-empty lines, trimming trailing `\r`.
/// Shared by the prompt path and the reader parser so neither depends
/// on the other for a string utility.
pub fn append_text_lines(text: &str, output: &mut Vec<String>) {
    for line in text.split('\n') {
        let normalized = line.trim_end_matches('\r');
        if !normalized.is_empty() {
            output.push(normalized.to_string());
        }
    }
}

/// Non-coalescing replay-buffer append. Reserved for the prompt path:
/// back-to-back prompts are semantically distinct inputs, never merged.
pub fn append_replay_entries(
    buffer: &mut Vec<ReplayEntry>,
    pending_calls: &mut HashMap<String, PendingToolCall>,
    entries: Vec<ReplayEntry>,
) {
    buffer.extend(entries);
    enforce_replay_buffer_cap_and_maintain_positions(buffer, pending_calls);
}

/// Coalescing append for the reader ingestion path. Walks `new_entries`
/// and merges adjacent same-kind entries with the buffer tail by
/// `lines` extension. `User` merges only within one [`UserSource`];
/// `Update` merges only on identical `update_kind`; `Invocation` never
/// merges; different-kind adjacency never merges.
pub fn coalesce_replay_entries_on_append(
    buffer: &mut Vec<ReplayEntry>,
    new_entries: Vec<ReplayEntry>,
) {
    for new_entry in new_entries {
        if let Some(tail) = buffer.last_mut()
            && try_merge_adjacent(tail, &new_entry)
        {
            continue;
        }
        buffer.push(new_entry);
    }
}

/// Enforces the entry cap and atomically adjusts every recorded
/// `PendingToolCall::buffer_position` down by the drain count,
/// removing pendings whose Pending Invocations were evicted. The only
/// code path that evicts from the buffer front.
pub fn enforce_replay_buffer_cap_and_maintain_positions(
    buffer: &mut Vec<ReplayEntry>,
    pending_calls: &mut HashMap<String, PendingToolCall>,
) {
    if buffer.len() <= REPLAY_BUFFER_MAX_ENTRIES {
        return;
    }
    let overflow = buffer.len() - REPLAY_BUFFER_MAX_ENTRIES;
    buffer.drain(0..overflow);
    pending_calls.retain(|_, pending| {
        if pending.buffer_position < overflow {
            false
        } else {
            pending.buffer_position -= overflow;
            true
        }
    });
}

/// Returns `true` when `new_entry` merged into `tail` in place.
fn try_merge_adjacent(
    tail: &mut ReplayEntry,
    new_entry: &ReplayEntry,
) -> bool {
    use ReplayEntry::{
        Agent as AgentEntry, Cognition as CognitionEntry,
        Update as UpdateEntry, User as UserEntry,
    };
    match (tail, new_entry) {
        (
            UserEntry {
                lines: tail_lines,
                source: tail_source,
            },
            UserEntry {
                lines: new_lines,
                source: new_source,
            },
        ) if tail_source == new_source => {
            tail_lines.extend(new_lines.iter().cloned());
            true
        },
        (
            AgentEntry { lines: tail_lines },
            AgentEntry { lines: new_lines },
        ) => {
            tail_lines.extend(new_lines.iter().cloned());
            true
        },
        (
            CognitionEntry { lines: tail_lines },
            CognitionEntry { lines: new_lines },
        ) => {
            tail_lines.extend(new_lines.iter().cloned());
            true
        },
        (
            UpdateEntry {
                update_kind: tail_kind,
                lines: tail_lines,
            },
            UpdateEntry {
                update_kind: new_kind,
                lines: new_lines,
            },
        ) if tail_kind == new_kind => {
            tail_lines.extend(new_lines.iter().cloned());
            true
        },
        _ => false,
    }
}

/// Parses an ACP `session/update` notification's `params.update`
/// payload into the buffer with full buffer-awareness: wire-order
/// application, per-`call_id` pending map updates, and one atomic cap
/// enforcement at the end of the pass. `sink` receives the malformed-
/// update diagnostics the global inscription path carries in-process.
pub fn parse_replay_entries_from_params(
    params: &Value,
    pending_calls: &mut HashMap<String, PendingToolCall>,
    buffer: &mut Vec<ReplayEntry>,
    sink: &mut impl DiagnosticSink,
) {
    let update_field = params.get("update").unwrap_or(&Value::Null);
    let updates: Vec<&Value> = match update_field.as_array() {
        Some(arr) => arr.iter().collect(),
        None if !update_field.is_null() => vec![update_field],
        None => return,
    };
    for update in updates {
        let Some(update_kind) = update
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .map(String::from)
        else {
            sink.record(DiagnosticEntry {
                code: "acp.reader.session_update_missing_kind".to_string(),
                detail: json!({"update": update}).to_string(),
            });
            continue;
        };
        match update_kind.as_str() {
            "user_message_chunk" => {
                let lines = collect_text_lines_from_value(update);
                if !lines.is_empty() {
                    coalesce_replay_entries_on_append(
                        buffer,
                        vec![ReplayEntry::User {
                            lines,
                            source: UserSource::ReaderThread,
                        }],
                    );
                }
            },
            "agent_message_chunk" => {
                let lines = collect_text_lines_from_value(update);
                if !lines.is_empty() {
                    coalesce_replay_entries_on_append(
                        buffer,
                        vec![ReplayEntry::Agent { lines }],
                    );
                }
            },
            "agent_thought_chunk" => {
                let lines = collect_text_lines_from_value(update);
                if !lines.is_empty() {
                    coalesce_replay_entries_on_append(
                        buffer,
                        vec![ReplayEntry::Cognition { lines }],
                    );
                }
            },
            "tool_call" => {
                let Some(call_id) = update
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .map(String::from)
                else {
                    sink.record(DiagnosticEntry {
                        code: "acp.reader.tool_call_missing_id".to_string(),
                        detail: json!({"update": update}).to_string(),
                    });
                    continue;
                };
                let invocation = update.clone();
                let pending_entry = ReplayEntry::Invocation {
                    call_id: call_id.clone(),
                    status: ToolCallStatus::Pending,
                    invocation,
                    result: None,
                };
                coalesce_replay_entries_on_append(
                    buffer,
                    vec![pending_entry.clone()],
                );
                let buffer_position = buffer.len() - 1;
                pending_calls.insert(
                    call_id,
                    PendingToolCall {
                        entry: pending_entry,
                        buffer_position,
                    },
                );
            },
            "tool_call_update" => {
                let Some(call_id) = update
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .map(String::from)
                else {
                    sink.record(DiagnosticEntry {
                        code: "acp.reader.tool_call_update_missing_id"
                            .to_string(),
                        detail: json!({"update": update}).to_string(),
                    });
                    continue;
                };
                let result = update.clone();
                match pending_calls.remove(&call_id) {
                    Some(pending) => {
                        match &mut buffer[pending.buffer_position] {
                            ReplayEntry::Invocation {
                                status,
                                result: existing_result,
                                ..
                            } => {
                                *status = ToolCallStatus::Completed;
                                *existing_result = Some(result);
                            },
                            _ => panic!(
                                "tool_call_lifecycle invariant violated: pending call_id={} recorded at buffer position {} but entry is not Invocation",
                                call_id, pending.buffer_position
                            ),
                        }
                    },
                    None => {
                        let orphan_entry = ReplayEntry::Invocation {
                            call_id,
                            status: ToolCallStatus::Completed,
                            invocation: serde_json::json!({}),
                            result: Some(result),
                        };
                        coalesce_replay_entries_on_append(
                            buffer,
                            vec![orphan_entry],
                        );
                    },
                }
            },
            _ => {
                let entry = ReplayEntry::Update {
                    update_kind,
                    lines: collect_text_lines_from_value(update),
                };
                coalesce_replay_entries_on_append(buffer, vec![entry]);
            },
        }
    }
    enforce_replay_buffer_cap_and_maintain_positions(buffer, pending_calls);
}

fn collect_text_lines_from_value(value: &Value) -> Vec<String> {
    let mut output = Vec::new();
    collect_text_lines_recursive(value, &mut output);
    output
}

fn collect_text_lines_recursive(value: &Value, output: &mut Vec<String>) {
    match value {
        Value::Array(values) => {
            for value in values {
                collect_text_lines_recursive(value, output);
            }
        },
        Value::Object(values) => {
            if let Some(text) = values.get("text").and_then(Value::as_str) {
                append_text_lines(text, output);
            }
            for value in values.values() {
                collect_text_lines_recursive(value, output);
            }
        },
        _ => {},
    }
}
