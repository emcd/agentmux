//! Turn-entry buffer vocabulary: the entries an adapter renders and
//! the relay reads.
//!
//! Both delivery directions name these types — the adapter appends
//! turn entries (user submissions, agent chunks, tool calls, updates)
//! and the relay renders them into look snapshots — so they live here,
//! below both sides in the dependency order, rather than inside either
//! side's module. This module imports nothing from `crate::relay`,
//! `crate::acp`, `crate::tmux`, `crate::pty`, or `crate::transports`;
//! the boundary lint enforces that.
//!
//! Provenance matters: see [`UserSource`]. A prompt-origin `User` tail
//! and a reader-origin `User` arrival are distinct operator
//! submissions and must remain two buffer entries.

use serde_json::Value;

use super::look::ToolCallStatus;

/// Provenance marker for `ReplayEntry::User` entries. The replay buffer
/// carries user-authored content from two distinct sources:
///
/// - `PromptPath` — the operator's local submission, added synchronously
///   at the framed write before the agent response arrives.
/// - `ReaderThread` — chunks parsed from `session/update` or `session/load`
///   notifications (a `user_message_chunk` emitted by the upstream ACP
///   server as part of the session history).
///
/// These two sources MUST NOT coalesce: a prompt-origin `User` tail and a
/// reader-origin `User` arrival represent two distinct operator
/// submissions and must remain two buffer entries. Coalescence within a
/// source (e.g., multiple back-to-back `user_message_chunk`s from the
/// server) is allowed and applied by `try_merge_adjacent`; coalescence
/// across sources is not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserSource {
    PromptPath,
    ReaderThread,
}

/// One turn entry in an adapter's replay buffer.
#[derive(Debug, Clone)]
pub enum ReplayEntry {
    User {
        lines: Vec<String>,
        source: UserSource,
    },
    Agent {
        lines: Vec<String>,
    },
    Cognition {
        lines: Vec<String>,
    },
    Invocation {
        call_id: String,
        status: ToolCallStatus,
        invocation: Value,
        result: Option<Value>,
    },
    Update {
        update_kind: String,
        lines: Vec<String>,
    },
}

/// Buffer-aware pending-tool-call record. The reader thread holds one of these
/// per in-flight `tool_call` notification so a later `tool_call_update` can
/// mutate the original buffer entry in place rather than appending a second
/// Invocation entry. `buffer_position` is the index of the Pending entry in
/// the buffer at the moment the parser pushed it; the cap-enforcement helper
/// keeps it valid across cap-driven drain.
#[derive(Debug, Clone)]
pub struct PendingToolCall {
    pub entry: ReplayEntry,
    pub buffer_position: usize,
}
