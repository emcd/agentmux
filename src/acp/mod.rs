pub mod client;
pub mod permission;
pub mod permissions;
pub mod persistent_runtime;
pub mod render;
pub mod replay;
pub mod state;
pub mod text;
pub mod transport;
pub mod worker_driver;

pub use client::{
    AcpRequestError, AcpStdioClient, DispatchHandler, PromptCompletion,
    PromptCompletionHandler, PromptDispatchOutcome,
};
pub use permissions::{PermissionHandler, PermissionResponder};
pub use persistent_runtime::{
    ACP_ERROR_CODE_INITIALIZE_FAILED, AcpBootstrapError,
    PersistentAcpWorkerRuntime, bootstrap_acp_worker_runtime,
};
pub use render::{
    replay_entries_to_snapshot_entries, snapshot_entries_to_plain_lines,
};
pub use replay::REPLAY_BUFFER_MAX_ENTRIES;
pub use transport::{AcpReachability, AcpTransport};
pub use worker_driver::{AcpDriverServices, AcpWorkerDriver};

pub use crate::protocol::replay::{PendingToolCall, ReplayEntry, UserSource};

pub const PROTOCOL_VERSION: u32 = 1;

use serde_json::Value;

#[derive(Debug, Clone)]
pub struct PermissionRequest {
    pub request_id: u64,
    pub tool_call_title: String,
    pub requested_kind: String,
    pub requested_details: Value,
    pub options: Vec<PermissionOption>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct PermissionOption {
    pub option_id: String,
    pub name: String,
    pub kind: String,
}
