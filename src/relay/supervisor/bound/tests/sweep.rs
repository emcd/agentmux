//! Payload-sweep tests for bound adapters: daemon-tree fixtures
//! whose escaped grandchild must be swept before certification.

use super::super::BoundAdapter;
use super::{config_for, holder_alive};
use crate::relay::supervisor::process::{LaunchOutcome, SupervisedProcess};

/// Portable escape helper: a process that establishes its own
/// session (validated before the pid receipt is published),
/// closes protocol stdout, and sleeps. External `setsid` binaries
/// are not portable across unix hosts (absent on macOS), and
/// discarding helper stderr turns launch failures into receipt
/// timeouts; this helper keeps stderr in a sibling file the
/// receipt waits surface on failure. All other inherited fds
/// (including the containment write end) stay open.
#[cfg(unix)]
fn write_daemon_helper(dir: &std::path::Path) -> std::path::PathBuf {
    let status = std::process::Command::new("python3")
        .arg("-c")
        .arg("")
        .status()
        .expect("escape helper python3 must launch");
    assert!(status.success(), "escape helper python3 must run");
    let path = dir.join("daemon.py");
    std::fs::write(
        &path,
        "import os, sys, time\n\
         os.setsid()\n\
         if os.getsid(0) != os.getpid():\n\
         \x20   sys.stderr.write('escape helper did not establish a new session\\n')\n\
         \x20   sys.exit(3)\n\
         with open(sys.argv[1], 'w') as f:\n\
         \x20   f.write(str(os.getpid()))\n\
         time.sleep(30)\n",
    )
    .expect("daemon helper writes");
    path
}

/// shape): leader waits on an intermediate shell, which
/// backgrounds a setsid'd daemon that closes stdout/stderr.
/// Receipt pids land in `dir` via the `PAYLOAD_DIR` env var.
#[cfg(unix)]
fn daemon_tree(dir: &std::path::Path) -> std::path::PathBuf {
    write_daemon_helper(dir);
    let intermediate = dir.join("intermediate.sh");
    std::fs::write(
        &intermediate,
        "#!/bin/sh\npython3 \"$PAYLOAD_DIR/daemon.py\" \"$PAYLOAD_DIR/daemon.pid\" >&- 2>\"$PAYLOAD_DIR/daemon.stderr\" &\nwait\n",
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

/// Diagnostic stage for one pid under a fresh whole-host
/// snapshot, for failure messages only (never the success
/// path): enumeration unavailable, identity absent, live, or
/// zombie stay distinguishable instead of folding into one
/// boolean.
#[cfg(unix)]
fn intermediate_snapshot_stage(pid: u32) -> String {
    use crate::relay::supervisor::process::payload;
    match payload::process_snapshot() {
        None => "snapshot unavailable".to_string(),
        Some(snapshot) => match snapshot.identity_of(pid) {
            None => "identity absent".to_string(),
            Some(id) if snapshot.payload_alive(&id) => {
                "identity live".to_string()
            },
            Some(_) => "identity zombie".to_string(),
        },
    }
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
    let stderr_path = path.with_extension("stderr");
    let detail = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    panic!(
        "pid receipt {} never landed; helper stderr: {}",
        path.display(),
        detail.trim(),
    );
}

// Linux only: only Linux supplies a stable identity carrier
// (pidfd) for verified payload kills; on macOS the sweep fails
// closed (downgrade) instead of signaling on a check-to-use gap.
#[cfg(all(unix, target_os = "linux"))]
#[test]
fn sweep_kills_escaped_grandchild_without_certifying() {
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
    let bound =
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
    // signal (the intermediate still parents the daemon then)
    // and sweeps every live candidate by direct pid as cleanup
    // evidence — but ppid custody can never prove the full
    // effect set (a helper may have launched and exited between
    // scans), so the verdict is always the downgrade: daemon
    // proven dead, certification still withheld.
    assert!(
        !bound.teardown(std::time::Duration::from_secs(10)),
        "sweep-required teardown never certifies Positive"
    );
    assert!(
        !bound.generation_ceased(),
        "sweep quiet is cleanup evidence, never certification"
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
        "nothing remains unswept after cleanup"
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
    let bound =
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
    write_daemon_helper(dir);
    let intermediate = dir.join("intermediate.sh");
    std::fs::write(
        &intermediate,
        "#!/bin/sh\npython3 \"$PAYLOAD_DIR/daemon.py\" \"$PAYLOAD_DIR/daemon.pid\" >&- 2>\"$PAYLOAD_DIR/daemon.stderr\" &\nwait\n",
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
    let mut process = match SupervisedProcess::spawn(&config) {
        LaunchOutcome::Launched(child) => child,
        LaunchOutcome::Refused(failure) => {
            panic!("leader spawns: {}", failure.reason)
        },
    };
    let daemon_pid = wait_pid_file(&dir.path().join("daemon.pid"));
    // The leader exits at once; by capture time the candidate
    // chain has already reparented out of ppid reach. Waiting
    // for both receipts before assembling makes that ordering
    // deterministic: capture must fail closed (root already
    // exited), never certify an empty sweep over a live daemon,
    // and never pin a partial chain whose daemon launched after
    // capture.
    for _ in 0..100 {
        if process.has_exited() == Some(true) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        process.has_exited(),
        Some(true),
        "leader exits before capture (chain lost pre-capture)"
    );
    let owner = InstanceId::fresh();
    let bound =
        BoundAdapter::assemble(1, "alpha".to_string(), process, &owner);
    assert!(
        holder_alive(daemon_pid),
        "escaped daemon is alive before teardown"
    );
    let ceased = bound.teardown(std::time::Duration::from_secs(2));
    assert!(!ceased, "latched downgrade never certifies cessation");
    let failed = bound
        .inner
        .lock()
        .expect("adapter poisoned")
        .process
        .payload_enumeration_failed();
    #[cfg(target_os = "linux")]
    let proc_state =
        std::fs::read_to_string(format!("/proc/{daemon_pid}/stat"))
            .map(|stat| {
                stat.split_whitespace().nth(2).unwrap_or("?").to_string()
            })
            .unwrap_or_else(|error| format!("unreadable: {error}"));
    #[cfg(not(target_os = "linux"))]
    let proc_state = "n/a".to_string();
    assert!(
        failed,
        "negative verdict over a live payload is a latched downgrade \
         (daemon pid {daemon_pid} proc state: {proc_state})",
    );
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

/// Writes the post-bind intermediate fixture: the leader shell
/// waits on an intermediate that (once the parent releases it,
/// after binding tracked it) launches a setsid'd fd-less daemon
/// and exits; the leader reaps it, publishes a reaped receipt,
/// then execs sleep so the root stays alive. The daemon
/// reparents to init when the intermediate exits.
#[cfg(unix)]
fn daemon_tree_post_bind_helper(dir: &std::path::Path) -> std::path::PathBuf {
    write_daemon_helper(dir);
    let intermediate = dir.join("intermediate.sh");
    std::fs::write(
        &intermediate,
        "#!/bin/sh\necho $$ > \"$PAYLOAD_DIR/intermediate.pid\"\ni=0\nwhile [ ! -f \"$PAYLOAD_DIR/intermediate.release\" ] && [ \"$i\" -lt 30 ]; do sleep 1; i=$((i + 1)); done\n[ -f \"$PAYLOAD_DIR/intermediate.release\" ] || exit 3\npython3 \"$PAYLOAD_DIR/daemon.py\" \"$PAYLOAD_DIR/daemon.pid\" >&- 2>\"$PAYLOAD_DIR/daemon.stderr\" &\nexit 0\n",
    )
    .expect("intermediate script writes");
    let leader = dir.join("leader.sh");
    std::fs::write(
        &leader,
        "#!/bin/sh\nsh \"$PAYLOAD_DIR/intermediate.sh\" &\nwait $!\nif [ $? -ne 0 ]; then exit 4; fi\necho reaped > \"$PAYLOAD_DIR/intermediate.reaped\"\nexec sleep 30\n",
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
fn sweep_never_certifies_post_bind_intermediate_payload() {
    let _serial = crate::relay::supervisor::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    use crate::relay::supervisor::generation::InstanceId;
    let dir = tempfile::TempDir::new().expect("tempdir");
    let leader = daemon_tree_post_bind_helper(dir.path());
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
    // The intermediate is tracked while binding (its receipt
    // lands before assemble captures the initial candidate set).
    let intermediate_pid = wait_pid_file(&dir.path().join("intermediate.pid"));
    let owner = InstanceId::fresh();
    let bound =
        BoundAdapter::assemble(1, "alpha".to_string(), process, &owner);
    #[cfg(target_os = "linux")]
    {
        let captured = bound
            .inner
            .lock()
            .expect("adapter poisoned")
            .process
            .captured_payload_pids();
        assert!(
            captured.contains(&intermediate_pid),
            "intermediate tracked at binding: {captured:?}"
        );
    }
    // Release the intermediate only now that binding (and the
    // Linux capture check above) has observed it: it launches
    // the escaped fixture and exits; the daemon reparents to
    // init while the leader (and the retained root identity)
    // stay alive.
    std::fs::write(dir.path().join("intermediate.release"), "")
        .expect("release intermediate");
    let daemon_pid = wait_pid_file(&dir.path().join("daemon.pid"));
    // Fixture-owned evidence: the leader waited its exact
    // intermediate, reaped it, and published a receipt before
    // exec'ing sleep. Polling the receipt needs no whole-host
    // snapshot, whose unavailability would otherwise fold into
    // "still alive"; the snapshot stage is recorded in the
    // failure message so unavailable, absent, live, and zombie
    // stay distinguishable.
    let reaped_path = dir.path().join("intermediate.reaped");
    let mut intermediate_reaped = false;
    for _ in 0..200 {
        if reaped_path.exists() {
            intermediate_reaped = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        intermediate_reaped,
        "intermediate helper exited and was reaped after launching \
         the fixture (daemon stderr: {}; snapshot stage: {})",
        std::fs::read_to_string(dir.path().join("daemon.stderr"))
            .unwrap_or_default()
            .trim(),
        intermediate_snapshot_stage(intermediate_pid),
    );
    assert!(
        holder_alive(daemon_pid),
        "escaped fixture is alive before retirement"
    );
    assert_eq!(
        bound.has_exited(),
        Some(false),
        "adapter root is still alive across the custody gap"
    );
    // The exact safety property: retirement must not certify
    // Positive while the fixture lives, however quiet the
    // remaining ppid tree looks.
    assert!(
        !bound.teardown(std::time::Duration::from_secs(5)),
        "post-bind intermediate payload blocks certification"
    );
    assert!(
        !bound.generation_ceased(),
        "no Positive while the payload lives"
    );
    assert!(
        holder_alive(daemon_pid),
        "fixture survives the downgraded fence (operator cleanup)"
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
