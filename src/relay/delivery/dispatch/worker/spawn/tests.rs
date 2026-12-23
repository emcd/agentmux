//! Worker spawn tests: supervised host lifecycle, activation
//! pin, and retention mechanics.

use super::*;
use std::path::PathBuf;

use crate::configuration::{
    AdapterLaunchRecord, NameValueEntry, TargetConfiguration,
};

fn reference_adapter() -> PathBuf {
    let mut path = std::env::current_exe().expect("test executable path");
    path.pop();
    if path.file_name().and_then(|name| name.to_str()) == Some("deps") {
        path.pop();
    }
    path.join("agentmux-adapter")
}

#[test]
fn supervised_host_launches_retires_and_admits() {
    let _serial = crate::relay::supervisor::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::TempDir::new().expect("tempdir");
    let script = dir.path().join("adapter.toml");
    std::fs::write(&script, "[clock]\nadvances_ms = []\n")
        .expect("fixture writes");
    let member = BundleMember {
        id: "alpha".to_string(),
        name: None,
        working_directory: Some(dir.path().to_path_buf()),
        target: TargetConfiguration::Adapter,
        coder_session_id: None,
        policy_id: None,
        environment: Vec::new(),
        adapter: Some(AdapterLaunchRecord {
            registration: "reference".to_string(),
            executable: reference_adapter(),
            arguments: Vec::new(),
            payload_format: crate::configuration::PayloadFormat::Mail,
            payload_sweep_required: false,
        }),
    };
    // The mapped config is the host's launch shape; the
    // reference adapter additionally needs its fixture script
    // (and rejects the acp mapping's --agent-command), so the
    // test substitutes its args wholesale. Real ACP adapters
    // take --agent-command instead. The ACP mapping is used
    // here because it is the cooperative (sweep-free) shape:
    // retire must certify Positive on this path, while
    // sweep-required deployments downgrade by design.
    let mut config = build_supervisor_config(&member).expect("mapping builds");
    config.args = vec!["--script".to_string(), script.display().to_string()];
    let mut host = SupervisedHost::launch_with_config(config)
        .map_err(|failure| match failure {
            HostLaunchFailure::Relay(error) => error,
            HostLaunchFailure::Uncertain { error, .. } => error,
        })
        .expect("host launches");
    assert_eq!(
        host.bound.as_ref().expect("bound").generation(),
        1,
        "first launch binds generation 1"
    );
    assert!(host.retire(), "retire proves cessation");
    assert!(
        host.retired
            .as_ref()
            .is_some_and(|proof| proof.unswept_payloads().is_empty()),
        "positive retire records no unswept payloads"
    );
    host.admit().expect("admit on the positive proof");
    assert_eq!(
        host.bound.as_ref().expect("bound").generation(),
        2,
        "admission issues generation 2 on the same store"
    );
    assert!(host.retire(), "second retire also proves cessation");
}

#[tokio::test]
async fn supervised_launch_is_absent_without_adapter_identity() {
    let member = BundleMember {
        id: "alpha".to_string(),
        name: None,
        working_directory: None,
        target: TargetConfiguration::Adapter,
        coder_session_id: None,
        policy_id: None,
        environment: Vec::new(),
        adapter: None,
    };
    let delivery = Arc::new(DeliveryContext::new(Default::default()));
    let key = crate::relay::delivery::async_worker::registry::build_worker_key(
        "ns",
        std::path::Path::new("/tmp"),
        "alpha",
    );
    let host = launch_or_admit_supervised(None, &member, &delivery, &key)
        .await
        .expect("no adapter identity launches nothing");
    assert!(host.is_none(), "in-process driver path stays unhosted");
}

/// Cross-worker recovery custody mechanics: a host retained
/// under its worker key comes back on take (the next
/// election's build), still owning its live generation.
#[test]
fn supervised_host_retention_roundtrips_through_delivery() {
    let _serial = crate::relay::supervisor::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::TempDir::new().expect("tempdir");
    let script = dir.path().join("adapter.toml");
    std::fs::write(&script, "[clock]\nadvances_ms = []\n")
        .expect("fixture writes");
    let member = BundleMember {
        id: "alpha".to_string(),
        name: None,
        working_directory: Some(dir.path().to_path_buf()),
        target: TargetConfiguration::Adapter,
        coder_session_id: None,
        policy_id: None,
        environment: Vec::new(),
        adapter: Some(AdapterLaunchRecord {
            registration: "reference".to_string(),
            executable: reference_adapter(),
            arguments: Vec::new(),
            payload_format: crate::configuration::PayloadFormat::Mail,
            payload_sweep_required: false,
        }),
    };
    let mut config = build_supervisor_config(&member).expect("mapping builds");
    config.args = vec!["--script".to_string(), script.display().to_string()];
    let host = SupervisedHost::launch_with_config(config)
        .map_err(|failure| match failure {
            HostLaunchFailure::Relay(error) => error,
            HostLaunchFailure::Uncertain { error, .. } => error,
        })
        .expect("host launches");
    let delivery = Arc::new(DeliveryContext::new(Default::default()));
    let key = crate::relay::delivery::async_worker::registry::build_worker_key(
        "ns",
        &dir.path().join("runtime"),
        "alpha",
    );
    delivery.retain_supervised_host(key.clone(), host);
    let mut recovered = delivery
        .take_supervised_host(&key)
        .expect("retained host comes back for the next election");
    assert!(
        delivery.take_supervised_host(&key).is_none(),
        "take removes the retention"
    );
    assert_eq!(
        recovered.bound.as_ref().expect("bound").generation(),
        1,
        "same live generation, same supervisor instance"
    );
    assert!(recovered.retire(), "recovered host retires cleanly");
}

/// Profile-change latch through the real Claim election
/// shape (worker passes `supervised: None`; custody is taken
/// inside build_generation after the latch check): custody
/// retained after an actual
/// negative retire (sweep-required tmux host always
/// downgrades) blocks a later adapter-less build for the
/// same target — before generation issuance — and stays
/// parked for the next supervised election.
#[test]
fn retained_custody_blocks_adapterless_build() {
    let _serial = crate::relay::supervisor::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::TempDir::new().expect("tempdir");
    let script = dir.path().join("adapter.toml");
    std::fs::write(&script, "[clock]\nadvances_ms = []\n")
        .expect("fixture writes");
    let member = BundleMember {
        id: "alpha".to_string(),
        name: None,
        working_directory: Some(dir.path().to_path_buf()),
        target: TargetConfiguration::Adapter,
        coder_session_id: None,
        policy_id: None,
        environment: Vec::new(),
        adapter: Some(AdapterLaunchRecord {
            registration: "reference".to_string(),
            executable: reference_adapter(),
            arguments: Vec::new(),
            payload_format: crate::configuration::PayloadFormat::PasteText,
            payload_sweep_required: true,
        }),
    };
    let mut config = build_supervisor_config(&member).expect("mapping builds");
    assert!(config.payload_sweep_required);
    config.args = vec!["--script".to_string(), script.display().to_string()];
    let mut host = SupervisedHost::launch_with_config(config)
        .map_err(|failure| match failure {
            HostLaunchFailure::Relay(error) => error,
            HostLaunchFailure::Uncertain { error, .. } => error,
        })
        .expect("host launches");
    assert!(
        !host.retire(),
        "sweep-required retire downgrades (actual negative verdict)"
    );
    let delivery = Arc::new(DeliveryContext::new(Default::default()));
    let runtime_directory = dir.path().join("runtime");
    let key = crate::relay::delivery::async_worker::registry::build_worker_key(
        "ns",
        &runtime_directory,
        "alpha",
    );
    delivery.retain_supervised_host(key.clone(), host);

    // Adapter-less reconfiguration (profile change removed
    // the registration): same target, same key — the latch
    // must refuse before any generation issues.
    let plain_member = BundleMember {
        target: TargetConfiguration::Ui,
        adapter: None,
        ..member.clone()
    };
    let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let owner =
        crate::relay::delivery::async_worker::registry::register_worker(
            delivery.async_registry(),
            key.clone(),
            sender,
            Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            false,
        );
    let source = WorkerTransportSource::Direct(WorkerTransportContext {
        namespace: "ns".to_string(),
        runtime_directory,
        target_session: "alpha".to_string(),
        target_member: Some(plain_member),
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    let error = match runtime.block_on(build_generation(
        &delivery,
        &key,
        owner,
        &source,
        PromptBatchSettings::default(),
        &Arc::new(tokio::sync::Notify::new()),
        ConsumerGenerationStep::Claim,
        None,
    )) {
        Ok(_) => panic!("adapter-less build blocked by retained custody"),
        Err(error) => error,
    };
    assert_eq!(error.code, "relay.supervised_failed_stop");
    assert!(
        delivery.has_supervised_ownership(&key),
        "custody remains parked after the refused build"
    );
    let mut recovered = delivery
        .take_supervised_host(&key)
        .expect("custody still takeable");
    let _ = recovered.retire();
}

/// Ownership-mode exclusivity: supervised and legacy claims
/// are mutually exclusive per target, wrong-mode clears are
/// no-ops, and clearing the held mode frees the other claim.
#[test]
fn ownership_modes_are_exclusive_and_clear_by_mode() {
    use crate::relay::delivery::context::OwnershipClaim;

    let delivery = Arc::new(DeliveryContext::new(Default::default()));
    let key = crate::relay::delivery::async_worker::registry::build_worker_key(
        "ns",
        std::path::Path::new("/tmp"),
        "alpha",
    );
    let OwnershipClaim::Attempt(legacy) =
        delivery.claim_legacy_ownership(&key)
    else {
        panic!("legacy claim acquired as attempt");
    };
    assert_eq!(
        delivery.claim_supervised_ownership(&key),
        OwnershipClaim::Denied,
        "legacy-held target refuses supervised claim"
    );
    assert!(!delivery.has_supervised_ownership(&key));
    delivery.clear_supervised_ownership(&key);
    assert_eq!(
        delivery.claim_supervised_ownership(&key),
        OwnershipClaim::Denied,
        "wrong-mode clear must not steal legacy ownership"
    );
    // A second same-mode claim observes the outstanding attempt
    // without acquiring a second token or creation right.
    assert_eq!(
        delivery.claim_legacy_ownership(&key),
        OwnershipClaim::AttemptOutstanding
    );
    // Proven-no-spawn release frees only this attempt.
    delivery.release_legacy_attempt_for(
        "ns",
        std::path::Path::new("/tmp"),
        "alpha",
        legacy,
    );
    let OwnershipClaim::Attempt(supervised) =
        delivery.claim_supervised_ownership(&key)
    else {
        panic!("supervised claim after legacy release");
    };
    assert!(delivery.has_supervised_ownership(&key));
    assert_eq!(
        delivery.claim_legacy_ownership(&key),
        OwnershipClaim::Denied,
        "supervised-held target refuses legacy claim"
    );
    // A stale attempt token cannot release the live claim.
    delivery.release_supervised_attempt(&key, legacy);
    assert!(
        delivery.has_supervised_ownership(&key),
        "stale token release is a no-op"
    );
    // Commit then proven-cessation clear frees the target.
    delivery.commit_supervised_ownership(&key, supervised);
    assert_eq!(
        delivery.claim_supervised_ownership(&key),
        OwnershipClaim::Committed
    );
    delivery.clear_supervised_ownership(&key);
    assert!(!delivery.has_supervised_ownership(&key));
}
/// Activation pin (inverts the pre-activation staging pin):
/// a supervised member builds the wire transport over its
/// launched adapter — exactly one payload execution,
/// parented by the adapter — and never an in-process
/// transport. The counting initial command runs inside the
/// adapter's tmux pane; a shadow spawn (in-process build
/// beside the host) would run it twice.
#[test]
fn supervised_member_activates_wire_only_single_execution() {
    let _serial = crate::relay::supervisor::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    runtime.block_on(async {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let counter = dir.path().join("initial-runs");
        let mut adapter = std::env::current_exe().expect("test exe path");
        adapter.pop();
        if adapter.file_name().and_then(|name| name.to_str()) == Some("deps") {
            adapter.pop();
        }
        adapter.push("agentmux-adapter-tmux");
        assert!(adapter.exists(), "live tmux adapter built: {adapter:?}");
        let member = BundleMember {
            id: "alpha".to_string(),
            name: None,
            working_directory: Some(dir.path().to_path_buf()),
            target: TargetConfiguration::Adapter,
            coder_session_id: None,
            policy_id: None,
            environment: Vec::new(),
            adapter: Some(AdapterLaunchRecord {
                registration: "tmux-live".to_string(),
                executable: adapter.clone(),
                arguments: vec![
                    NameValueEntry {
                        name: "initial-command".to_string(),
                        value: format!(
                            "sh -c 'echo run >> {}; exec sleep 30'",
                            counter.display()
                        ),
                    },
                    NameValueEntry {
                        name: "directory".to_string(),
                        value: dir.path().display().to_string(),
                    },
                ],
                payload_format: crate::configuration::PayloadFormat::PasteText,
                payload_sweep_required: true,
            }),
        };
        let delivery = Arc::new(DeliveryContext::new(Default::default()));
        let runtime_directory = dir.path().join("runtime");
        let key =
            crate::relay::delivery::async_worker::registry::build_worker_key(
                "ns",
                &runtime_directory,
                "alpha",
            );
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let owner =
            crate::relay::delivery::async_worker::registry::register_worker(
                delivery.async_registry(),
                key.clone(),
                sender,
                Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                false,
            );
        let source = WorkerTransportSource::Direct(WorkerTransportContext {
            namespace: "ns".to_string(),
            runtime_directory,
            target_session: "alpha".to_string(),
            target_member: Some(member),
        });
        let mut built = build_generation(
            &delivery,
            &key,
            owner,
            &source,
            PromptBatchSettings::default(),
            &Arc::new(tokio::sync::Notify::new()),
            ConsumerGenerationStep::Claim,
            None,
        )
        .await
        .expect("supervised member activates on the wire transport");
        assert!(
            matches!(built.transport, TransportImpl::Wire(_)),
            "the one payload owner at activation is the wire transport"
        );
        assert!(built.transport.can_be_looked());
        // The adapter seeds its pane at startup: wait (bounded)
        // for the counting initial command, then prove it ran
        // exactly once — no shadow in-process execution beside it.
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            let runs = std::fs::read_to_string(&counter)
                .map(|text| text.lines().count())
                .unwrap_or(0);
            if runs >= 1 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "adapter initial command never ran"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let runs = std::fs::read_to_string(&counter)
            .expect("counter readable")
            .lines()
            .count();
        assert_eq!(runs, 1, "exactly one adapter-parented execution");
        built.transport.shutdown();
        if let Some(mut host) = built.supervised.take() {
            // Tmux is may-daemonize: the dispatcher set
            // payload_sweep_required, so the fence downgrades
            // by design (never Positive on sweep evidence) —
            // the production-path composition pin.
            assert!(
                !host.retire(),
                "sweep-required activation never certifies Positive"
            );
            let proof = host.retired.as_ref().expect("retire proof");
            assert_eq!(proof.verdict(), FenceVerdict::Negative);
        }
    });
}
