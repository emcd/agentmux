use super::super::config::{AdapterProfile, AdapterSupervisorConfig};
use super::super::process::LaunchOutcome;
use super::*;

fn config_for(executable: &str, args: Vec<String>) -> AdapterSupervisorConfig {
    let mut config = AdapterSupervisorConfig::minimal(
        "true",
        "alpha",
        AdapterProfile::Generic,
    );
    if executable != "true" {
        config.executable = executable.to_string();
    }
    config.args = args;
    config.handshake_timeout_ms = 5_000;
    config
}

/// Removes scratch paths on drop so a failed assertion never
/// leaks temp files or strands a later run on stale results.
struct ScrubPaths(Vec<std::path::PathBuf>);
impl Drop for ScrubPaths {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Marks a borrowed test fd close-on-exec: a concurrently
/// spawned test child must never inherit a phantom write end
/// that would wedge a later EOF observation.
fn cloexec(fd: std::os::unix::io::RawFd) {
    // SAFETY: queries and sets only the fd flag on an owned open fd.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        assert!(flags >= 0, "test fd flags are readable");
        assert_eq!(
            libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC),
            0,
            "test fd is close-on-exec"
        );
    }
}

/// A containment read end whose write end is already closed:
/// immediate EOF, so tests that target other conjuncts are
/// not blocked by containment.
fn closed_containment() -> PipeReader {
    use std::os::unix::io::{FromRawFd, IntoRawFd};
    use std::os::unix::net::UnixStream;
    let (reader_end, writer_end) = UnixStream::pair().expect("socketpair");
    drop(writer_end);
    // SAFETY: into_raw_fd relinquishes ownership; from_raw_fd
    // takes it exactly once here.
    let raw = reader_end.into_raw_fd();
    cloexec(raw);
    let file: std::fs::File = unsafe { std::fs::File::from_raw_fd(raw) };
    PipeReader::new(file).expect("nonblocking")
}

#[test]
fn direct_child_exit_alone_is_not_cessation() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    use std::os::unix::io::{FromRawFd, IntoRawFd};
    use std::os::unix::net::UnixStream;
    let (reader_end, holder_end) = UnixStream::pair().expect("socketpair");
    // Both ends close-on-exec before any spawn: a concurrently
    // spawned test child must never inherit either end.
    // SAFETY: into_raw_fd relinquishes ownership; from_raw_fd
    // takes it exactly once here; flag queries set nothing else.
    let (reader_raw, holder_raw) =
        (reader_end.into_raw_fd(), holder_end.into_raw_fd());
    cloexec(reader_raw);
    cloexec(holder_raw);
    let reader_file: std::fs::File =
        unsafe { std::fs::File::from_raw_fd(reader_raw) };
    let _holder = unsafe { std::fs::File::from_raw_fd(holder_raw) };
    let config = config_for("true", vec![]);
    let mut process = match SupervisedProcess::spawn(&config) {
        LaunchOutcome::Launched(child) => child,
        LaunchOutcome::Refused(failure) => {
            panic!("true spawns: {}", failure.reason)
        },
    };
    let _ = process.take_stdin();
    let reader = PipeReader::new(reader_file).expect("nonblocking");
    let mut inner = AdapterInner {
        process,
        stdin: None,
        reader: Some(reader),
        eof_seen: false,
        containment: Some(closed_containment()),
        containment_eof_seen: false,
        uncertain_seen: false,
        cessation_certified: false,
    };
    let mut exited = false;
    for _ in 0..100 {
        if inner.process.has_exited() == Some(true) {
            exited = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(exited, "true exits at once");
    assert!(
        !observe_cessation(&mut inner),
        "live FD holder blocks cessation"
    );
    drop(_holder);
    // Collect our zombie now that nothing else can block on it:
    // the retained leader would otherwise keep the group
    // non-empty forever (production teardown reaps at the same
    // point, after its last signal). Non-blocking: exit proven.
    let _ = inner.process.wait();
    let mut ceased = false;
    for _ in 0..200 {
        if observe_cessation(&mut inner) {
            ceased = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(ceased, "closed write ends observe full cessation");
    let _ = inner.process.wait();
}

#[test]
fn output_independent_descendant_blocks_cessation() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // A child that exits at once, leaving a grandchild that
    // closed protocol stdout but keeps running: exit and EOF
    // both hold, so only the process-group check refuses to
    // certify — this is the descendant the FD observation
    // alone cannot see.
    let sleeper = {
        let path = std::env::temp_dir()
            .join(format!("supervisor-holder-{}.sh", std::process::id()));
        std::fs::write(
            &path,
            "#!/bin/sh\n(sleep 30 >&- 2>/dev/null &)\nexit 0\n",
        )
        .expect("script writes");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&path)
                .expect("script exists")
                .permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&path, permissions)
                .expect("script executable");
        }
        path
    };
    let config = config_for(&sleeper.to_string_lossy(), vec![]);
    let mut process = match SupervisedProcess::spawn(&config) {
        LaunchOutcome::Launched(child) => child,
        LaunchOutcome::Refused(failure) => {
            panic!("script spawns: {}", failure.reason)
        },
    };
    let stdout = process.take_stdout().expect("stdout taken once");
    let reader = PipeReader::from_child_stdout(stdout).expect("nonblocking");
    let mut inner = AdapterInner {
        process,
        stdin: None,
        reader: Some(reader),
        eof_seen: false,
        containment: Some(closed_containment()),
        containment_eof_seen: false,
        uncertain_seen: false,
        cessation_certified: false,
    };
    let mut exited = false;
    for _ in 0..100 {
        if inner.process.has_exited() == Some(true) {
            exited = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(exited, "script child exits at once");
    assert!(
        !observe_cessation(&mut inner),
        "live group member blocks cessation despite EOF"
    );
    inner.process.terminate();
    // The group kill reached every in-group member; collect our
    // zombie so the retained leader does not block the group
    // check by itself (production teardown reaps here too).
    let _ = inner.process.wait();
    let mut ceased = false;
    for _ in 0..200 {
        if observe_cessation(&mut inner) {
            ceased = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(ceased, "group kill observes full cessation");
    let _ = inner.process.wait();
    let _ = std::fs::remove_file(&sleeper);
}

#[test]
fn setsid_escaped_descendant_still_blocks_cessation() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // A grandchild that re-setsids out of the group AND closes
    // protocol stdout defeats both the exit and group checks —
    // only the containment pipe it inherited unknowingly still
    // holds the verdict open. Adapter-side detach is prohibited
    // (see the supervisor README author guide); the supervisor
    // observes and fences it instead of preventing it. The
    // holder exits on its own after 4s so the test needs no
    // cleanup kill.
    let script_path = std::env::temp_dir()
        .join(format!("supervisor-setsid-{}.sh", std::process::id()));
    let _scrub = ScrubPaths(vec![script_path.clone()]);
    let sleeper = {
        let path = script_path.clone();
        let _ = std::fs::remove_file(&path);
        std::fs::write(
            &path,
            "#!/bin/sh\n(setsid sleep 4 >&- 2>/dev/null &)\nexit 0\n",
        )
        .expect("script writes");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&path)
                .expect("script exists")
                .permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&path, permissions)
                .expect("script executable");
        }
        path
    };
    let config = config_for(&sleeper.to_string_lossy(), vec![]);
    let mut process = match SupervisedProcess::spawn(&config) {
        LaunchOutcome::Launched(child) => child,
        LaunchOutcome::Refused(failure) => {
            panic!("script spawns: {}", failure.reason)
        },
    };
    let stdout = process.take_stdout().expect("stdout taken once");
    let reader = PipeReader::from_child_stdout(stdout).expect("nonblocking");
    let containment = process
        .take_containment()
        .map(|file| PipeReader::new(file).expect("containment nonblocking"));
    assert!(
        containment.is_some(),
        "spawn provides the containment read end"
    );
    let mut inner = AdapterInner {
        process,
        stdin: None,
        reader: Some(reader),
        eof_seen: false,
        containment,
        containment_eof_seen: false,
        uncertain_seen: false,
        cessation_certified: false,
    };
    let mut exited = false;
    for _ in 0..100 {
        if inner.process.has_exited() == Some(true) {
            exited = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(exited, "script child exits at once");
    // Exit, stdout EOF, and an empty group all hold — the
    // escaped grandchild left the group — yet cessation must
    // stay refused while it holds the containment fd.
    assert!(
        !observe_cessation(&mut inner),
        "escaped holder blocks cessation despite empty group"
    );
    inner.process.terminate();
    // Collect our zombie: the retained leader must not block
    // the group check by itself — the escaped holder still
    // blocks via the containment hold instead.
    let _ = inner.process.wait();
    // Group kill cannot reach the escaped holder: still
    // refused. (A group-contained holder would certify here.)
    assert!(
        !observe_cessation(&mut inner),
        "group kill cannot reach the escaped holder"
    );
    // The holder exits on its own: only then is full cessation
    // observed — no orphan, no wedged verdict.
    let mut ceased = false;
    for _ in 0..400 {
        if observe_cessation(&mut inner) {
            ceased = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(ceased, "exited holder releases full cessation");
    let _ = inner.process.wait();
    let _ = std::fs::remove_file(&sleeper);
}

#[test]
fn closed_known_fds_do_not_hide_in_group_descendant() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // An in-group grandchild that closes every fd it knows
    // (protocol stdout AND the containment fd) defeats both EOF
    // conjuncts — yet cessation stays refused on the group
    // check alone, and group termination certifies. Pipe EOFs
    // are liveness signals; group membership is the boundary.
    let sleeper = {
        let path = std::env::temp_dir()
            .join(format!("supervisor-nofds-{}.sh", std::process::id()));
        let _ = std::fs::remove_file(&path);
        std::fs::write(
            &path,
            "#!/bin/sh\n(sleep 30 17>&- >&- 2>/dev/null &)\nexit 0\n",
        )
        .expect("script writes");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&path)
                .expect("script exists")
                .permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&path, permissions)
                .expect("script executable");
        }
        path
    };
    let _scrub = ScrubPaths(vec![sleeper.clone()]);
    let config = config_for(&sleeper.to_string_lossy(), vec![]);
    let mut process = match SupervisedProcess::spawn(&config) {
        LaunchOutcome::Launched(child) => child,
        LaunchOutcome::Refused(failure) => {
            panic!("script spawns: {}", failure.reason)
        },
    };
    let stdout = process.take_stdout().expect("stdout taken once");
    let reader = PipeReader::from_child_stdout(stdout).expect("nonblocking");
    let containment = process
        .take_containment()
        .map(|file| PipeReader::new(file).expect("containment nonblocking"));
    assert!(
        containment.is_some(),
        "spawn provides the containment read end"
    );
    let mut inner = AdapterInner {
        process,
        stdin: None,
        reader: Some(reader),
        eof_seen: false,
        containment,
        containment_eof_seen: false,
        uncertain_seen: false,
        cessation_certified: false,
    };
    let mut exited = false;
    for _ in 0..100 {
        if inner.process.has_exited() == Some(true) {
            exited = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(exited, "script child exits at once");
    // Both EOFs hold (known fds closed) yet the live group
    // member blocks cessation.
    assert!(
        !observe_cessation(&mut inner),
        "in-group member blocks cessation despite closed fds"
    );
    inner.process.terminate();
    // The group kill reached every in-group member; collect our
    // zombie so the retained leader does not block the group
    // check by itself (production teardown reaps here too).
    let _ = inner.process.wait();
    let mut ceased = false;
    for _ in 0..400 {
        if observe_cessation(&mut inner) {
            ceased = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(ceased, "group kill observes full cessation");
    let _ = inner.process.wait();
}

#[test]
fn uncertain_observation_latches_and_never_certifies() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Direct latch check: once uncertain_seen, no later clean
    // poll can talk the handle into proof — fail-closed per
    // handle, whatever the underlying pipes report.
    let mut config = config_for("true", vec![]);
    config.env = vec![];
    let mut process = match SupervisedProcess::spawn(&config) {
        LaunchOutcome::Launched(child) => child,
        LaunchOutcome::Refused(failure) => {
            panic!("true spawns: {}", failure.reason)
        },
    };
    let _ = process.take_stdin();
    let stdout = process.take_stdout().expect("stdout taken once");
    drop(stdout);
    let reader = closed_containment();
    let mut inner = AdapterInner {
        process,
        stdin: None,
        reader: Some(reader),
        eof_seen: true,
        containment: Some(closed_containment()),
        containment_eof_seen: true,
        uncertain_seen: true,
        cessation_certified: false,
    };
    for _ in 0..200 {
        if inner.process.has_exited() == Some(true) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        inner.process.has_exited() == Some(true),
        "true exits at once"
    );
    assert!(
        !observe_cessation(&mut inner),
        "latched uncertainty never certifies"
    );
    let _ = inner.process.wait();
}

#[test]
fn missing_containment_never_certifies() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // No containment read end (unsupported scope/platform):
    // the first poll latches uncertain and every later poll
    // refuses, even with exit, EOF, and an empty group.
    let mut config = config_for("true", vec![]);
    config.env = vec![];
    let mut process = match SupervisedProcess::spawn(&config) {
        LaunchOutcome::Launched(child) => child,
        LaunchOutcome::Refused(failure) => {
            panic!("true spawns: {}", failure.reason)
        },
    };
    let _ = process.take_stdin();
    let stdout = process.take_stdout().expect("stdout taken once");
    drop(stdout);
    let reader = closed_containment();
    let mut inner = AdapterInner {
        process,
        stdin: None,
        reader: Some(reader),
        eof_seen: false,
        containment: None,
        containment_eof_seen: false,
        uncertain_seen: false,
        cessation_certified: false,
    };
    for _ in 0..200 {
        if inner.process.has_exited() == Some(true) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        inner.process.has_exited() == Some(true),
        "true exits at once"
    );
    assert!(!observe_cessation(&mut inner), "absence is not evidence");
    assert!(
        inner.uncertain_seen,
        "missing containment latches uncertain"
    );
    assert!(
        !observe_cessation(&mut inner),
        "latched absence never certifies"
    );
    let _ = inner.process.wait();
}

#[test]
fn external_reap_latches_uncertain_and_never_certifies() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // The reaper itself can fail: if the child is reaped
    // outside the handle (raw waitpid here), the handle's
    // try_wait errors ECHILD. That is uncertainty, not
    // pending — it latches, and even complete EOFs plus an
    // empty group never certify afterwards. Errors never
    // become positive evidence.
    let mut config = config_for("true", vec![]);
    config.env = vec![];
    let mut process = match SupervisedProcess::spawn(&config) {
        LaunchOutcome::Launched(child) => child,
        LaunchOutcome::Refused(failure) => {
            panic!("true spawns: {}", failure.reason)
        },
    };
    let pid = process.id();
    let _ = process.take_stdin();
    let stdout = process.take_stdout().expect("stdout taken once");
    drop(stdout);
    // SAFETY: reaping our own direct child exactly once; the
    // handle below never reaps it again (its wait is skipped).
    let reaped =
        unsafe { libc::waitpid(pid as libc::pid_t, std::ptr::null_mut(), 0) };
    assert!(
        reaped == pid as libc::pid_t,
        "external reap takes the child"
    );
    let reader = closed_containment();
    let mut inner = AdapterInner {
        process,
        stdin: None,
        reader: Some(reader),
        eof_seen: false,
        containment: Some(closed_containment()),
        containment_eof_seen: false,
        uncertain_seen: false,
        cessation_certified: false,
    };
    assert_eq!(
        inner.process.has_exited(),
        None,
        "reaped-outside PID errors the reaper"
    );
    assert!(
        !observe_cessation(&mut inner),
        "reaper error never certifies"
    );
    assert!(inner.uncertain_seen, "reaper error latches uncertain");
    assert!(
        !observe_cessation(&mut inner),
        "latched reaper error never certifies"
    );
}

#[test]
fn certified_handle_short_circuits_signals_and_records() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    use super::super::generation::InstanceId;
    // A fully ceased generation certifies through the four
    // conjuncts (driven here by the production teardown, which
    // reaps our zombie before the final group check — the
    // retained leader would otherwise block it by itself); from
    // then on both signals short-circuit to AlreadyGone (no
    // syscall, so no reused PGID can be hit) and every attempt
    // is still recorded on the fence.
    let mut config = config_for("true", vec![]);
    config.env = vec![];
    let process = match SupervisedProcess::spawn(&config) {
        LaunchOutcome::Launched(child) => child,
        LaunchOutcome::Refused(failure) => {
            panic!("true spawns: {}", failure.reason)
        },
    };
    let owner = InstanceId::fresh();
    let mut bound =
        BoundAdapter::assemble(1, "alpha".to_string(), process, &owner);
    assert!(
        bound.teardown(std::time::Duration::from_secs(10)),
        "exited true with closed pipes tears down clean"
    );
    assert_eq!(
        bound.terminate(),
        super::super::process::SignalOutcome::AlreadyGone,
        "certified terminate short-circuits"
    );
    assert_eq!(
        bound.kill(),
        super::super::process::SignalOutcome::AlreadyGone,
        "certified kill short-circuits"
    );
    assert_eq!(
        bound.fence_handle().last_signal(),
        Some(super::super::process::SignalOutcome::AlreadyGone),
        "short-circuited signals are still recorded"
    );
    assert!(bound.generation_ceased(), "certification stays latched");
}

#[test]
fn externally_reaped_teardown_issues_no_signal_and_stays_failed() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    use super::super::generation::InstanceId;
    // An externally reaped child destroys PID custody mid-bind:
    // teardown must not issue any numeric group signal (the PGID
    // may already name a recycled group), records Uncertain, and
    // stays failed — fail closed, never a false proof.
    let mut config = config_for("true", vec![]);
    config.env = vec![];
    let process = match SupervisedProcess::spawn(&config) {
        LaunchOutcome::Launched(child) => child,
        LaunchOutcome::Refused(failure) => {
            panic!("true spawns: {}", failure.reason)
        },
    };
    let pid = process.id();
    // SAFETY: reaping our own direct child exactly once.
    let reaped =
        unsafe { libc::waitpid(pid as libc::pid_t, std::ptr::null_mut(), 0) };
    assert!(
        reaped == pid as libc::pid_t,
        "external reap takes the child"
    );
    let owner = InstanceId::fresh();
    let mut bound =
        BoundAdapter::assemble(1, "alpha".to_string(), process, &owner);
    assert!(
        !bound.teardown(std::time::Duration::from_secs(2)),
        "custody lost: teardown never certifies"
    );
    assert!(
        matches!(
            bound.fence_handle().last_signal(),
            Some(super::super::process::SignalOutcome::Uncertain(_))
        ),
        "the suppressed escalation is recorded as uncertain"
    );
    assert!(
        !bound.generation_ceased(),
        "uncertain custody never becomes proof"
    );
}

#[test]
fn trait_route_parks_without_owner_reap() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    use super::super::generation::InstanceId;
    // Pins the narrowed interface: the transport-trait sequence
    // (cooperative mark, single TERM, observe-only — no KILL, no
    // reap) on a real bound adapter records its signal and keeps
    // polling, but never certifies: the unreaped zombie holds the
    // group by design. Only the owner's teardown (escalate, reap,
    // re-check) completes. Would-be trait drivers must go
    // through owner retire for replacement in this slice.
    let mut config = config_for("true", vec![]);
    config.env = vec![];
    let process = match SupervisedProcess::spawn(&config) {
        LaunchOutcome::Launched(child) => child,
        LaunchOutcome::Refused(failure) => {
            panic!("true spawns: {}", failure.reason)
        },
    };
    let owner = InstanceId::fresh();
    let mut bound =
        BoundAdapter::assemble(1, "alpha".to_string(), process, &owner);
    // Exit fast; pipes drain on their own.
    let mut exited = false;
    for _ in 0..100 {
        if bound.has_exited() == Some(true) {
            exited = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(exited, "true exits at once");
    // Trait-equivalent drive with a short bound: mark, one TERM,
    // observe. No KILL, no reap — the zombie parks the verdict.
    // The contract is bounded non-cessation, not signal success:
    // on an already-exited leader the TERM may land (Linux) or
    // report honest uncertainty (XNU answers EPERM for
    // zombie-only groups, which also refuses live members under
    // MAC policy) — either way nothing may certify here.
    bound.fence_generation();
    let route_outcome = bound.terminate();
    assert!(
        matches!(
            route_outcome,
            super::super::process::SignalOutcome::Signaled
                | super::super::process::SignalOutcome::Uncertain(_)
        ),
        "one TERM issues without certifying anything"
    );
    let start = std::time::Instant::now();
    let mut certified = false;
    while start.elapsed() < std::time::Duration::from_secs(2) {
        if bound.generation_ceased() {
            certified = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        !certified,
        "observe-only route parks: only the owner reaps the anchor"
    );
    assert_eq!(
        bound.fence_handle().last_signal(),
        Some(route_outcome),
        "the trait-route outcome is recorded as returned, never manufactured"
    );
    // The owner path completes where the trait route parks.
    assert!(
        bound.teardown(std::time::Duration::from_secs(10)),
        "owner teardown certifies after reap"
    );
    assert!(bound.generation_ceased(), "certification latches");
}
