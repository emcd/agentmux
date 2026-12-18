use std::sync::Arc;

use tokio::sync::mpsc::UnboundedSender;

use super::*;
use crate::configuration::PtyTargetConfiguration;
use crate::transports::{LookMode, LookSnapshotPayload, TransportError};

/// Scripted look handle: proves the arm resolves to a *working*
/// view, not merely a non-`None` slot.
struct ScriptedView {
    lines: Vec<String>,
}
impl OutputView for ScriptedView {
    fn look(
        &self,
        _mode: LookMode,
    ) -> Result<LookSnapshotPayload, TransportError> {
        Ok(LookSnapshotPayload::Lines {
            snapshot_lines: self.lines.clone(),
        })
    }
}

fn pty_member(id: &str) -> BundleMember {
    BundleMember {
        id: id.to_string(),
        name: None,
        working_directory: None,
        target: TargetConfiguration::Pty(PtyTargetConfiguration {
            initial_command: "sh".to_string(),
            resume_command: String::new(),
            prompt_readiness: None,
            cols: 120,
            rows: 40,
            term_protocol: crate::configuration::TermProtocol::default(),
        }),
        coder_session_id: None,
        policy_id: None,
        environment: Vec::new(),
        adapter: None,
    }
}

fn registered(
    registry: &AsyncDeliveryRegistry,
) -> (
    AsyncWorkerKey,
    UnboundedSender<AsyncDeliveryTask>,
    WorkerOwner,
) {
    let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let key = build_worker_key(
        "probe-ns",
        std::path::Path::new("/tmp/probe-runtime"),
        "pty-probe",
    );
    let owner = register_worker(
        registry,
        key.clone(),
        sender.clone(),
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        false,
    );
    (key, sender, owner)
}

#[test]
fn pty_arm_resolves_published_view() {
    let registry = AsyncDeliveryRegistry::default();
    let (_key, _sender, owner) = registered(&registry);
    // Unpublished: the established stale/unavailable answer.
    let member = pty_member("pty-probe");
    assert!(
        get_output_view(
            &registry,
            "probe-ns",
            std::path::Path::new("/tmp/probe-runtime"),
            &member,
        )
        .is_none(),
        "unstarted pty keeps the stale/unavailable mapping"
    );
    install_pty_worker_output_view(
        &registry,
        owner,
        "probe-ns",
        std::path::Path::new("/tmp/probe-runtime"),
        "pty-probe",
        Some(Arc::new(ScriptedView {
            lines: vec!["live".to_string()],
        })),
    );
    let view = get_output_view(
        &registry,
        "probe-ns",
        std::path::Path::new("/tmp/probe-runtime"),
        &member,
    )
    .expect("published pty view resolves through the arm");
    let snapshot = view
        .look(LookMode {
            lines: None,
            offset: None,
            prime_timeout: std::time::Duration::from_secs(1),
        })
        .expect("scripted view looks");
    assert!(
        matches!(
            snapshot,
            LookSnapshotPayload::Lines { ref snapshot_lines }
            if snapshot_lines == &vec!["live".to_string()]
        ),
        "the arm resolves a working view, not a placeholder"
    );
}

#[test]
fn stale_pty_publisher_cannot_claim_a_reused_slot() {
    // Ownership gate: a superseded worker (stale owner) must not
    // install its view into a slot the registry has since handed
    // to a successor. Without the check, a detached publisher
    // could describe its successor's attempt — the same hazard
    // the readiness mirror owner-checks against.
    let registry = AsyncDeliveryRegistry::default();
    let (_key, _sender, owner) = registered(&registry);
    let stale_owner = WorkerOwner::mint();
    assert_ne!(stale_owner, owner, "test needs two distinct owners");
    install_pty_worker_output_view(
        &registry,
        stale_owner,
        "probe-ns",
        std::path::Path::new("/tmp/probe-runtime"),
        "pty-probe",
        Some(Arc::new(ScriptedView {
            lines: vec!["stale".to_string()],
        })),
    );
    let member = pty_member("pty-probe");
    assert!(
        get_output_view(
            &registry,
            "probe-ns",
            std::path::Path::new("/tmp/probe-runtime"),
            &member,
        )
        .is_none(),
        "stale owner must not publish into a reused slot"
    );
    // The rightful owner still can.
    install_pty_worker_output_view(
        &registry,
        owner,
        "probe-ns",
        std::path::Path::new("/tmp/probe-runtime"),
        "pty-probe",
        Some(Arc::new(ScriptedView {
            lines: vec!["live".to_string()],
        })),
    );
    assert!(
        get_output_view(
            &registry,
            "probe-ns",
            std::path::Path::new("/tmp/probe-runtime"),
            &member,
        )
        .is_some(),
        "current owner publishes normally after a refused stale write"
    );
}

#[test]
fn delayed_publication_becomes_visible_without_rebuild() {
    // Directed delayed-publication control: looks issued before
    // any publisher ran answer stale; a publisher arriving later
    // makes the very next look serve — the arm re-reads the
    // registry on every call and never caches absence, and no
    // rebuild or re-registration is needed for late liveness.
    let registry = AsyncDeliveryRegistry::default();
    let (_key, _sender, owner) = registered(&registry);
    let member = pty_member("pty-probe");
    let look = || {
        get_output_view(
            &registry,
            "probe-ns",
            std::path::Path::new("/tmp/probe-runtime"),
            &member,
        )
    };
    assert!(look().is_none(), "no publisher yet: stale");
    assert!(look().is_none(), "absence is stable, not cached-error");
    install_pty_worker_output_view(
        &registry,
        owner,
        "probe-ns",
        std::path::Path::new("/tmp/probe-runtime"),
        "pty-probe",
        Some(Arc::new(ScriptedView {
            lines: vec!["late".to_string()],
        })),
    );
    let view = look().expect("late publication is visible at once");
    let snapshot = view
        .look(LookMode {
            lines: None,
            offset: None,
            prime_timeout: std::time::Duration::from_secs(1),
        })
        .expect("late-published view looks");
    assert!(
        matches!(
            snapshot,
            LookSnapshotPayload::Lines { ref snapshot_lines }
            if snapshot_lines == &vec!["late".to_string()]
        ),
        "the late view serves immediately"
    );
}
