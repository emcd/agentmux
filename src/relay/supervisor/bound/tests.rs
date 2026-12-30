use super::super::config::AdapterSupervisorConfig;
use super::super::process::LaunchOutcome;
use super::*;

fn config_for(executable: &str, args: Vec<String>) -> AdapterSupervisorConfig {
    let mut config = AdapterSupervisorConfig::minimal("true", "alpha");
    if executable != "true" {
        config.executable = executable.to_string();
    }
    config.args = args;
    config.handshake_timeout_ms = 5_000;
    config
}

/// Removes scratch paths on drop so a failed assertion never
/// leaks temp files or strands a later run on stale results.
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
        traffic: None,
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
        traffic: None,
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
        // Portable escape helper (see the sweep fixtures): the
        // holder establishes its own session, validated before
        // publishing its pid, closes protocol stdout, keeps every
        // other inherited fd (containment included), and retains
        // stderr in a sibling file for receipt diagnostics.
        let status = std::process::Command::new("python3")
            .arg("-c")
            .arg("")
            .status()
            .expect("escape helper python3 must launch");
        assert!(status.success(), "escape helper python3 must run");
        std::fs::write(
            dir.path().join("holder.py"),
            "import os, sys, time\n\
             os.setsid()\n\
             if os.getsid(0) != os.getpid():\n\
             \x20   sys.stderr.write('escape helper did not establish a new session\\n')\n\
             \x20   sys.exit(3)\n\
             ready, release = sys.argv[1], sys.argv[2]\n\
             with open(ready, 'w') as f:\n\
             \x20   f.write(str(os.getpid()))\n\
             i = 0\n\
             while not os.path.exists(release) and i < 30:\n\
             \x20   time.sleep(1)\n\
             \x20   i += 1\n",
        )
        .expect("holder helper writes");
        std::fs::write(
            &path,
            "#!/bin/sh\npython3 \"$(dirname \"$0\")/holder.py\" \"${0%.sh}.ready\" \"${0%.sh}.release\" >&- 2>\"${0%.sh}.stderr\" &\nexit 0\n",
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
        traffic: None,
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
        pid.unwrap_or_else(|| {
            let stderr_path = ready_path.with_extension("stderr");
            let detail =
                std::fs::read_to_string(&stderr_path).unwrap_or_default();
            panic!(
                "holder signalled post-setsid escape (helper stderr: {})",
                detail.trim(),
            )
        })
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
    let dir = tempfile::TempDir::new().expect("tempdir");
    let sleeper = {
        let path = dir.path().join("leader.sh");
        // The grandchild closes every descriptor it inherited
        // above stdio (the containment number is OS-selected, so
        // no fixed fd can be named), then publishes a pid
        // receipt, then sleeps. The leader stays alive until the
        // receipt lands (bounded), so a helper that fails before
        // setup cannot masquerade as a closed-fd descendant.
        let status = std::process::Command::new("python3")
            .arg("-c")
            .arg("")
            .status()
            .expect("escape helper python3 must launch");
        assert!(status.success(), "escape helper python3 must run");
        std::fs::write(
            dir.path().join("closer.py"),
            "import os, sys, time\n\
             try:\n\
             \x20   os.close(1)\n\
             except OSError:\n\
             \x20   pass\n\
             os.closerange(3, 4096)\n\
             with open(sys.argv[1], 'w') as f:\n\
             \x20   f.write(str(os.getpid()))\n\
             time.sleep(30)\n",
        )
        .expect("closer helper writes");
        std::fs::write(
            &path,
            "#!/bin/sh\n(python3 \"$(dirname \"$0\")/closer.py\" \"$(dirname \"$0\")/closer.ready\" >&- 2>\"$(dirname \"$0\")/closer.stderr\" &)\ni=0\nwhile [ ! -f \"$(dirname \"$0\")/closer.ready\" ] && [ \"$i\" -lt 100 ]; do sleep 0.05; i=$((i + 1)); done\nexit 0\n",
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
        traffic: None,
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
    // The closer publishes its receipt only after closing its
    // descriptors: require the receipt (helper stderr surfaced
    // on absence), a live helper, and both EOF flags, so this
    // discrimination cannot pass on a leader zombie alone.
    let ready_path = dir.path().join("closer.ready");
    let mut helper_pid = None;
    for _ in 0..200 {
        if let Ok(parsed) = std::fs::read_to_string(&ready_path)
            .unwrap_or_default()
            .trim()
            .parse::<u32>()
        {
            helper_pid = Some(parsed);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let helper_pid = helper_pid.unwrap_or_else(|| {
        let detail = std::fs::read_to_string(dir.path().join("closer.stderr"))
            .unwrap_or_default();
        panic!(
            "closer receipt never landed; helper stderr: {}",
            detail.trim()
        )
    });
    assert!(holder_alive(helper_pid), "closer helper is alive");
    let mut both_eof = false;
    for _ in 0..200 {
        let stdout_eof = inner
            .reader
            .as_mut()
            .is_some_and(|reader| reader.is_eof() == Some(true));
        let containment_eof = inner
            .containment
            .as_mut()
            .is_some_and(|reader| reader.is_eof() == Some(true));
        if stdout_eof && containment_eof {
            both_eof = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(both_eof, "both EOFs hold while the closer helper lives");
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
        traffic: None,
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
        traffic: None,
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
        traffic: None,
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
    let bound =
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
    let bound =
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
    let bound =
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

#[cfg(unix)]
mod sweep;

#[cfg(unix)]
mod traffic;
