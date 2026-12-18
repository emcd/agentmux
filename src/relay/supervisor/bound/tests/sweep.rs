//! Payload-sweep tests for bound adapters: daemon-tree fixtures
//! whose escaped grandchild must be swept before certification.

use super::super::BoundAdapter;
use super::{config_for, holder_alive};
use crate::relay::supervisor::process::{LaunchOutcome, SupervisedProcess};

/// shape): leader waits on an intermediate shell, which
/// backgrounds a setsid'd daemon that closes stdout/stderr.
/// Receipt pids land in `dir` via the `PAYLOAD_DIR` env var.
#[cfg(unix)]
fn daemon_tree(dir: &std::path::Path) -> std::path::PathBuf {
    let intermediate = dir.join("intermediate.sh");
    std::fs::write(
        &intermediate,
        "#!/bin/sh\nsetsid sh -c 'echo $$ > \"$PAYLOAD_DIR/daemon.pid\"; exec sleep 30' >&- 2>/dev/null &\nwait\n",
    )
    .expect("intermediate script writes");
    let leader = dir.join("leader.sh");
    std::fs::write(
        &leader,
        "#!/bin/sh\nsh \"$PAYLOAD_DIR/intermediate.sh\" &\necho $! > \"$PAYLOAD_DIR/intermediate.pid\"\nwait\n",
    )
    .expect("leader script writes");
    for path in [&leader, &intermediate] {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(path)
            .expect("script exists")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(path, permissions)
            .expect("script executable");
    }
    leader
}

/// Waits (bounded) for a pid receipt file and parses it.
#[cfg(unix)]
fn wait_pid_file(path: &std::path::Path) -> u32 {
    for _ in 0..200 {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if let Ok(pid) = text.trim().parse::<u32>() {
            return pid;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("pid receipt {} never landed", path.display());
}

// Linux only: only Linux supplies a stable identity carrier
// (pidfd) for verified payload kills; on macOS the sweep fails
// closed (downgrade) instead of signaling on a check-to-use gap.
#[cfg(all(unix, target_os = "linux"))]
#[test]
fn sweep_kills_escaped_grandchild_before_certifying() {
    let _serial = crate::relay::supervisor::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    use crate::relay::supervisor::generation::InstanceId;
    let dir = tempfile::TempDir::new().expect("tempdir");
    let leader = daemon_tree(dir.path());
    let mut config = config_for(&leader.to_string_lossy(), vec![]);
    config.payload_sweep_required = true;
    config.env = vec![(
        "PAYLOAD_DIR".to_string(),
        dir.path().to_string_lossy().into_owned(),
    )];
    let process = match SupervisedProcess::spawn(&config) {
        LaunchOutcome::Launched(child) => child,
        LaunchOutcome::Refused(failure) => {
            panic!("leader spawns: {}", failure.reason)
        },
    };
    let owner = InstanceId::fresh();
    let mut bound =
        BoundAdapter::assemble(1, "alpha".to_string(), process, &owner);
    let daemon_pid = wait_pid_file(&dir.path().join("daemon.pid"));
    let intermediate_pid = wait_pid_file(&dir.path().join("intermediate.pid"));
    assert!(
        holder_alive(daemon_pid),
        "escaped daemon is alive before teardown"
    );
    assert!(
        holder_alive(intermediate_pid),
        "intermediate parent is alive before teardown"
    );
    assert!(!bound.generation_ceased(), "live leader cannot certify");
    // Teardown captures the candidate set before its first
    // signal (the intermediate still parents the daemon then),
    // sweeps every live candidate by direct pid, and only then
    // certifies: the daemon held the containment fd the whole
    // time, so the four conjuncts alone also refuse — the sweep
    // is what lets certification complete honestly.
    assert!(
        bound.teardown(std::time::Duration::from_secs(10)),
        "owner teardown sweeps the daemon and certifies"
    );
    assert!(
        bound.generation_ceased(),
        "certification latches after the sweep"
    );
    assert!(!holder_alive(daemon_pid), "escaped daemon was swept dead");
    let captured = bound
        .inner
        .lock()
        .expect("adapter poisoned")
        .process
        .captured_payload_pids();
    assert!(
        captured.contains(&daemon_pid),
        "pre-signal capture pinned the daemon: {captured:?}"
    );
    assert!(
        captured.contains(&intermediate_pid),
        "pre-signal capture pinned the intermediate: {captured:?}"
    );
    assert!(
        bound.unswept_payload_pids().is_empty(),
        "nothing remains unswept after certification"
    );
}

#[cfg(all(unix, any(target_os = "linux", target_os = "macos")))]
#[test]
fn sweep_enumeration_failure_downgrades_without_certifying() {
    let _serial = crate::relay::supervisor::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    use crate::relay::supervisor::generation::InstanceId;
    let dir = tempfile::TempDir::new().expect("tempdir");
    let leader = daemon_tree(dir.path());
    let mut config = config_for(&leader.to_string_lossy(), vec![]);
    config.payload_sweep_required = true;
    config.env = vec![(
        "PAYLOAD_DIR".to_string(),
        dir.path().to_string_lossy().into_owned(),
    )];
    let mut process = match SupervisedProcess::spawn(&config) {
        LaunchOutcome::Launched(child) => child,
        LaunchOutcome::Refused(failure) => {
            panic!("leader spawns: {}", failure.reason)
        },
    };
    process.set_force_payload_enumeration_failure(true);
    let owner = InstanceId::fresh();
    let mut bound =
        BoundAdapter::assemble(1, "alpha".to_string(), process, &owner);
    let daemon_pid = wait_pid_file(&dir.path().join("daemon.pid"));
    assert!(
        holder_alive(daemon_pid),
        "escaped daemon is alive before teardown"
    );
    // Enumeration failure downgrades: teardown never certifies,
    // however clean the four conjuncts look, and the escaped
    // daemon is left for operator cleanup (restart recovery).
    assert!(
        !bound.teardown(std::time::Duration::from_secs(2)),
        "unsweepable fence fails closed"
    );
    assert!(
        !bound.generation_ceased(),
        "downgraded handle never certifies"
    );
    {
        let guard = bound.inner.lock().expect("adapter poisoned");
        assert!(
            guard.process.payload_enumeration_failed(),
            "enumeration failure latched the downgrade"
        );
    }
    assert!(
        holder_alive(daemon_pid),
        "daemon survives the downgraded fence (operator cleanup)"
    );
    // Cleanup outside the supervisor.
    // SAFETY: signaling the fixture's own daemon pid.
    unsafe {
        libc::kill(daemon_pid as libc::pid_t, libc::SIGKILL);
    }
    for _ in 0..100 {
        if !holder_alive(daemon_pid) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!holder_alive(daemon_pid), "daemon cleaned up");
}

/// Writes the daemon-tree fixture with a leader that exits at
/// once (the intermediate reparents to init before any fence):
/// the chain is already lost when teardown later captures.
#[cfg(unix)]
fn daemon_tree_exited_leader(dir: &std::path::Path) -> std::path::PathBuf {
    let intermediate = dir.join("intermediate.sh");
    std::fs::write(
        &intermediate,
        "#!/bin/sh\nsetsid sh -c 'echo $$ > \"$PAYLOAD_DIR/daemon.pid\"; exec sleep 30' >&- 2>/dev/null &\nwait\n",
    )
    .expect("intermediate script writes");
    let leader = dir.join("leader.sh");
    std::fs::write(
        &leader,
        "#!/bin/sh\nsh \"$PAYLOAD_DIR/intermediate.sh\" &\necho $! > \"$PAYLOAD_DIR/intermediate.pid\"\nexit 0\n",
    )
    .expect("leader script writes");
    for path in [&leader, &intermediate] {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(path)
            .expect("script exists")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(path, permissions)
            .expect("script executable");
    }
    leader
}

#[cfg(all(unix, any(target_os = "linux", target_os = "macos")))]
#[test]
fn sweep_chain_lost_before_capture_downgrades() {
    let _serial = crate::relay::supervisor::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    use crate::relay::supervisor::generation::InstanceId;
    let dir = tempfile::TempDir::new().expect("tempdir");
    let leader = daemon_tree_exited_leader(dir.path());
    let mut config = config_for(&leader.to_string_lossy(), vec![]);
    config.payload_sweep_required = true;
    config.env = vec![(
        "PAYLOAD_DIR".to_string(),
        dir.path().to_string_lossy().into_owned(),
    )];
    let process = match SupervisedProcess::spawn(&config) {
        LaunchOutcome::Launched(child) => child,
        LaunchOutcome::Refused(failure) => {
            panic!("leader spawns: {}", failure.reason)
        },
    };
    let owner = InstanceId::fresh();
    let mut bound =
        BoundAdapter::assemble(1, "alpha".to_string(), process, &owner);
    let daemon_pid = wait_pid_file(&dir.path().join("daemon.pid"));
    // The leader exits at once; by teardown time the candidate
    // chain has already reparented out of ppid reach. Capture
    // must fail closed (root already exited), never certify an
    // empty sweep over a live daemon.
    for _ in 0..100 {
        if bound.has_exited() == Some(true) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        bound.has_exited(),
        Some(true),
        "leader exits before teardown (chain lost pre-capture)"
    );
    assert!(
        holder_alive(daemon_pid),
        "escaped daemon is alive before teardown"
    );
    // Safety property (either race outcome is honest): never
    // Positive while the payload lives. If the assemble-time
    // capture pinned the chain before the leader exited, the
    // sweep proves cleanup and certifies with the daemon dead;
    // if the chain was already lost, enumeration fails closed
    // and the verdict is Negative with the daemon left alive.
    let ceased = bound.teardown(std::time::Duration::from_secs(2));
    if ceased {
        assert!(
            !holder_alive(daemon_pid),
            "certification only after proven cleanup"
        );
    } else {
        let failed = bound
            .inner
            .lock()
            .expect("adapter poisoned")
            .process
            .payload_enumeration_failed();
        assert!(
            failed || holder_alive(daemon_pid),
            "negative verdict is a latched downgrade or a live payload"
        );
    }
    assert!(
        !bound.generation_ceased() || !holder_alive(daemon_pid),
        "no Positive while the payload lives"
    );
    // Cleanup outside the supervisor.
    // SAFETY: signaling the fixture's own daemon pid.
    unsafe {
        libc::kill(daemon_pid as libc::pid_t, libc::SIGKILL);
    }
    for _ in 0..100 {
        if !holder_alive(daemon_pid) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!holder_alive(daemon_pid), "daemon cleaned up");
}
