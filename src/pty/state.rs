//! Pty transport state and shared view.
//!
//! The terminal remains owned by the worker thread because libghostty-vt is
//! `!Send + !Sync`. Cross-thread look and readiness observations use snapshot
//! requests routed through that worker.

use std::sync::{Arc, atomic::AtomicBool};

use regex::Regex;
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

use crate::transports::{
    LookMode, LookSnapshotPayload, OutputView, TransportError,
};

/// Default pty look window applied when the caller omits a window size.
pub const LOOK_LINES_DEFAULT: usize = 120;

/// Per-coder pty configuration shared with the snapshot observer.
#[derive(Clone, Debug)]
pub struct PtyConfigSnapshot {
    pub target_member_id: String,
    pub cols: u16,
    pub rows: u16,
    pub prompt_regex: Option<Regex>,
    pub prompt_inspect_lines: u16,
    pub prompt_idle_column: Option<u16>,
}

/// Snapshot request routed from the look path or readiness observer through
/// the worker thread.
pub struct SnapshotRequest {
    pub inspect_lines: Option<usize>,
    pub tx: oneshot::Sender<SnapshotResponse>,
}

/// Worker response containing the rendered tail and cursor state.
#[derive(Clone, Debug)]
pub struct SnapshotResponse {
    pub tail: String,
    pub cursor_x: u16,
    pub cursor_y: u16,
    pub cursor_visible: bool,
}

/// `Send + Sync` state consulted by look and readiness paths.
#[derive(Clone)]
pub struct PtyShared {
    pub config: PtyConfigSnapshot,
    pub snapshot_tx: mpsc::Sender<SnapshotRequest>,
    pub child_exited: Arc<AtomicBool>,
}

/// Worker-thread-local terminal and snapshot receiver.
pub struct PtyState {
    pub terminal: libghostty_vt::Terminal<'static, 'static>,
    pub snapshot_rx: mpsc::Receiver<SnapshotRequest>,
}

/// Handle used by the relay's look request path.
pub struct PtyOutputView {
    shared: PtyShared,
}

impl PtyOutputView {
    #[must_use]
    pub fn new(shared: PtyShared) -> Self {
        Self { shared }
    }
}

impl PtyOutputView {
    /// Async handshake for the look path. The snapshot request is sent via
    /// `mpsc::Sender::send().await` and the response awaited, so the calling
    /// tokio worker thread is never blocked. This is the off-runtime path the
    /// transport-contracts spec requires.
    pub async fn look_async(
        &self,
        mode: LookMode,
    ) -> Result<LookSnapshotPayload, TransportError> {
        // Same offset contract as the synchronous twin: nonzero
        // offsets refuse rather than answering the wrong window.
        if mode.offset.unwrap_or(0) > 0 {
            return Err(TransportError {
                code: "validation_offset_unsupported".to_string(),
                reason: "offset is only supported for ACP look targets"
                    .to_string(),
                details: Some(json!({ "offset": mode.offset })),
            });
        }
        let (tx, rx) = oneshot::channel();
        self.shared
            .snapshot_tx
            .send(SnapshotRequest {
                inspect_lines: mode.lines.map(|lines| lines as usize),
                tx,
            })
            .await
            .map_err(|_request| TransportError {
                code: "internal_unexpected_failure".to_string(),
                reason: "pty snapshot channel closed; transport not running"
                    .to_string(),
                details: None,
            })?;
        let response = rx.await.map_err(|_canceled| TransportError {
            code: "internal_unexpected_failure".to_string(),
            reason: "pty snapshot response canceled before delivery"
                .to_string(),
            details: None,
        })?;
        Ok(snapshot_to_lines_payload(response, &mode))
    }
}

/// Shared tail-windowing: newest-first take, oldest-first return.
/// Used by both the async handshake and the synchronous poll
/// below so the two paths cannot disagree on windowing.
fn snapshot_to_lines_payload(
    response: SnapshotResponse,
    mode: &LookMode,
) -> LookSnapshotPayload {
    let requested_lines = mode
        .lines
        .map(|lines| lines as usize)
        .unwrap_or(LOOK_LINES_DEFAULT);
    let snapshot_lines = response
        .tail
        .lines()
        .rev()
        .take(requested_lines)
        .map(str::to_string)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    LookSnapshotPayload::Lines { snapshot_lines }
}

impl OutputView for PtyOutputView {
    fn look(
        &self,
        mode: LookMode,
    ) -> Result<LookSnapshotPayload, TransportError> {
        // Offsets select from the newest end of an ACP replay
        // buffer; a terminal tail has no equivalent window
        // origin, so nonzero offsets refuse with the same typed
        // code tmux uses rather than silently answering the
        // wrong window.
        if mode.offset.unwrap_or(0) > 0 {
            return Err(TransportError {
                code: "validation_offset_unsupported".to_string(),
                reason: "offset is only supported for ACP look targets"
                    .to_string(),
                details: Some(json!({ "offset": mode.offset })),
            });
        }
        // Synchronous twin of `look_async` for the relay look path,
        // which runs on a blocking pool (never a runtime worker):
        // poll the worker handshake with try_send/try_recv and a
        // bounded prime-wait, mirroring the ACP view's polling
        // structure. No blocking primitives, so no scheduler
        // assumptions beyond "the worker thread is making
        // progress" — which the deadline bounds anyway.
        let (tx, mut rx) = oneshot::channel();
        let mut request = Some(SnapshotRequest {
            inspect_lines: mode.lines.map(|lines| lines as usize),
            tx,
        });
        let deadline = std::time::Instant::now() + mode.prime_timeout;
        loop {
            if let Some(pending) = request.take() {
                match self.shared.snapshot_tx.try_send(pending) {
                    Ok(()) => {},
                    Err(tokio::sync::mpsc::error::TrySendError::Full(
                        unsent,
                    )) => {
                        request = Some(unsent);
                    },
                    Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                        return Err(TransportError {
                            code: "internal_unexpected_failure".to_string(),
                            reason: "pty snapshot channel closed; transport not running"
                                .to_string(),
                            details: None,
                        });
                    },
                }
            }
            match rx.try_recv() {
                Ok(response) => {
                    return Ok(snapshot_to_lines_payload(response, &mode));
                },
                Err(oneshot::error::TryRecvError::Empty) => {},
                Err(oneshot::error::TryRecvError::Closed) => {
                    return Err(TransportError {
                        code: "internal_unexpected_failure".to_string(),
                        reason:
                            "pty snapshot response canceled before delivery"
                                .to_string(),
                        details: None,
                    });
                },
            }
            if std::time::Instant::now() >= deadline {
                return Err(TransportError {
                    code: "pty_snapshot_prime_timeout".to_string(),
                    reason: "pty snapshot worker did not answer before the prime deadline"
                        .to_string(),
                    details: None,
                });
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

/// Whether a rendered terminal snapshot satisfies this target's prompt-readiness
/// template.
///
/// Both halves are permissive when unconfigured, and deliberately so: a target
/// with no template configured is one the operator has said nothing about, and
/// withholding delivery from it would turn silence into a refusal.
///
/// Kept here rather than inside the delivery writer because it is the predicate,
/// not the observation. The writer reads the terminal it owns directly; a
/// cross-thread caller would have to go through the snapshot channel. Separating
/// the two is what lets the predicate be exercised against a snapshot the test
/// wrote itself, without a live terminal behind it.
#[must_use]
pub fn prompt_satisfied(
    config: &PtyConfigSnapshot,
    snapshot: &SnapshotResponse,
) -> bool {
    let regex_matches = config
        .prompt_regex
        .as_ref()
        .is_none_or(|regex| regex.is_match(&snapshot.tail));
    let cursor_ready = config
        .prompt_idle_column
        .is_none_or(|expected| snapshot.cursor_x == expected);
    regex_matches && cursor_ready
}

impl PtyConfigSnapshot {
    /// Stable target identifier used by transport diagnostics and tests.
    pub fn target_id(&self) -> &str {
        &self.target_member_id
    }
}
