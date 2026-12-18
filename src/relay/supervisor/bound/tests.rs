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

/// Whether a holder pid is still alive, via a null signal that
/// kills nothing. ESRCH alone means gone; any other outcome
/// (including EPERM) means the process exists.
#[cfg(unix)]
fn holder_alive(pid: u32) -> bool {
    // SAFETY: signal 0 performs no action on the target.
    let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if result == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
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
    // holder writes its post-setsid pid to a receipt file, then
    // waits on a test-controlled release file (30s bounded
    // fallback so a dead test never strands it). The test proves
    // escape happened and the write end is still held before any
    // cessation verdict is attributed to the product — PID
    // liveness alone cannot prove FD ownership. All three paths
    // live in a private tempdir, so no stale receipt from an
    // earlier run can false-pass the wait.
    let dir = tempfile::TempDir::new().expect("tempdir");
    let script_path = dir.path().join("holder.sh");
    let ready_path = dir.path().join("holder.ready");
    let release_path = dir.path().join("holder.release");
    let sleeper = {
        let path = script_path.clone();
        std::fs::write(
            &path,
            "#!/bin/sh\n(setsid sh -c 'echo $$ > \"${0%.sh}.ready\"; i=0; while [ ! -f \"${0%.sh}.release\" ] && [ \"$i\" -lt 30 ]; do sleep 1; i=$((i + 1)); done; exit 0' \"$0\" >&- 2>/dev/null &)\nexit 0\n",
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
    // Escape receipt: the holder signals post-setsid readiness
    // with its own pid. A missing receipt fails here loudly
    // (spawn or setsid failure) instead of surfacing later as a
    // confusing fence verdict. The private tempdir means the
    // file can only come from this run's holder.
    let holder_pid: u32 = {
        let mut pid = None;
        for _ in 0..200 {
            let text =
                std::fs::read_to_string(&ready_path).unwrap_or_default();
            if let Ok(parsed) = text.trim().parse::<u32>() {
                pid = Some(parsed);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        pid.expect("holder signalled post-setsid escape")
    };
    // Exit and stdout EOF hold while the retained zombie keeps
    // the group occupied — yet cessation must stay refused
    // while the escaped grandchild holds the containment fd.
    // The group conjunct is overdetermined here by design: the retained
    // zombie leader keeps it false until the owner reaps, so
    // this first refusal is not yet a containment discriminator.
    // The containment probe is the proof of FD ownership (a live
    // pid alone cannot prove it); the pid check discriminates a
    // dead holder from a fence hole before the verdict is read.
    assert_eq!(
        super::super::process::process_group_empty(inner.process.id()),
        Some(false),
        "retained zombie leader still occupies the group"
    );
    let containment_open =
        inner.containment.as_mut().map(|reader| reader.is_eof());
    assert_eq!(
        containment_open,
        Some(Some(false)),
        "containment write end is still held at first observation"
    );
    assert!(
        holder_alive(holder_pid),
        "escaped holder process is alive at first observation"
    );
    assert!(
        !observe_cessation(&mut inner),
        "escaped holder blocks cessation despite drained pipes"
    );
    inner.process.terminate();
    // Collect our zombie with a successful owner reap: the
    // retained leader must not block the group check by itself
    // — the escaped holder still blocks via the containment
    // hold instead.
    let reap = inner.process.wait();
    assert!(reap.is_ok(), "owner reap of the exited leader succeeds");
    // Group kill cannot reach the escaped holder: still
    // refused. (A group-contained holder would certify here.)
    // Every non-containment conjunct is established first —
    // exited leader, drained stdout, emptied original group —
    // so the refusal below isolates containment as the sole
    // blocker, and only the holder's release may lift it.
    assert_eq!(
        inner.process.has_exited(),
        Some(true),
        "reaped leader reports exited"
    );
    let stdout_drained = inner.reader.as_mut().map(|reader| reader.is_eof());
    assert_eq!(
        stdout_drained,
        Some(Some(true)),
        "protocol stdout is fully drained"
    );
    assert_eq!(
        super::super::process::process_group_empty(inner.process.id()),
        Some(true),
        "original group is empty after owner reap"
    );
    let containment_open =
        inner.containment.as_mut().map(|reader| reader.is_eof());
    assert_eq!(
        containment_open,
        Some(Some(false)),
        "containment write end is still held after group kill"
    );
    assert!(
        holder_alive(holder_pid),
        "escaped holder process is alive after group kill"
    );
    assert!(
        !observe_cessation(&mut inner),
        "group kill cannot reach the escaped holder"
    );
    // Release the holder: only now may full cessation certify —
    // no orphan, no wedged verdict.
    std::fs::write(&release_path, "release").expect("release writes");
    let mut ceased = false;
    for _ in 0..400 {
        if observe_cessation(&mut inner) {
            ceased = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(ceased, "released holder completes full cessation");
    let _ = inner.process.wait();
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

/// Writes the daemon-tree fixture (see the process tests for the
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

#[cfg(all(unix, any(target_os = "linux", target_os = "macos")))]
#[test]
fn sweep_kills_escaped_grandchild_before_certifying() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    use super::super::generation::InstanceId;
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
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    use super::super::generation::InstanceId;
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
