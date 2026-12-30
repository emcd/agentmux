use super::super::pipe::PipeReader;
use super::*;
use std::sync::Mutex;

fn config() -> AdapterSupervisorConfig {
    AdapterSupervisorConfig::minimal("echo", "alpha")
}

/// A `sleep 30` script file, never a direct `sh`/`sleep`
/// invocation: the supervisor appends `--target/
/// --executable` argv that a directly-invoked shell parses as
/// *its own options* and rejects (`Illegal option`), and that GNU
/// sleep rejects as an invalid interval — so a direct spawn dies
/// instantly and every aliveness assertion races shell exit (won
/// under no load, lost under parallel review runs). Through a
/// script file the injected flags land as harmless positional
/// parameters instead, on any `/bin/sh`. Unique per call so
/// parallel tests never share a path. The script `exec`s its
/// sleeper so the long-lived child *is* the directly spawned
/// (and reaped) pid — no intermediate shell lingers in the
/// process group to muddy group-cessation accounting.
#[cfg(unix)]
fn sleeper_script(case: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    static COUNTER: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join(format!(
        "supervisor-sleeper-{}-{}-{}.sh",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        case
    ));
    std::fs::write(&path, "#!/bin/sh\nexec sleep 30\n")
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
    (dir, path)
}

#[test]
fn invalid_config_refuses_before_spawn() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut bad = config();
    bad.executable.clear();
    match SupervisedProcess::spawn(&bad) {
        LaunchOutcome::Refused(failure) => {
            assert_eq!(failure.code, "relay.launch_permanent")
        },
        LaunchOutcome::Launched(_) => {
            panic!("empty executable must refuse before spawn")
        },
    }
}

/// Plugs free descriptors below `target` with `/dev/null` reads
/// held for the caller's scope, so the next spawn's descriptor
/// allocation (containment read end, stdio pipes, error socket)
/// lands in the free run ending at fd 17 — the layout under
/// which a fixed containment target would overwrite the spawn
/// error-reporting socket. Already-occupied descriptors are left
/// untouched; the returned guards restore the layout on drop.
#[cfg(unix)]
fn occupy_fds_below(target: i32) -> Vec<std::fs::File> {
    let mut held = Vec::new();
    for fd in 3..target {
        let occupied = unsafe { libc::fcntl(fd, libc::F_GETFD) } >= 0;
        if !occupied
            && let Ok(file) =
                std::fs::OpenOptions::new().read(true).open("/dev/null")
        {
            held.push(file);
        }
    }
    held
}

#[test]
fn missing_binary_is_launch_permanent() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    #[cfg(unix)]
    let _layout = occupy_fds_below(11);
    let mut missing = config();
    missing.executable = "/nonexistent/agentmux-adapter-probe".to_string();
    match SupervisedProcess::spawn(&missing) {
        LaunchOutcome::Refused(failure) => {
            assert!(failure.is_permanent());
        },
        LaunchOutcome::Launched(mut child) => {
            panic!(
                "missing binary must refuse: spawned {child:?} \
                 has_exited={:?} wait={:?}",
                child.has_exited(),
                child.wait(),
            )
        },
    }
}

/// Under the forced layout, a successful launch still parks the
/// containment write end where descendants inherit it: EOF stays
/// open while a background grandchild lives (past the leader's
/// own lifetime accounting) and closes only once leader and
/// grandchild are both gone.
#[cfg(unix)]
#[test]
fn containment_retained_through_descendant_under_forced_layout() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _layout = occupy_fds_below(11);
    let dir = tempfile::TempDir::new().expect("tempdir");
    let script_path = dir.path().join("leader.sh");
    std::fs::write(
        &script_path,
        "#!/bin/sh\nsleep 30 &\necho $! > \"$PAYLOAD_DIR/grandchild.pid\"\nwait\n",
    )
    .expect("leader script writes");
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&script_path)
            .expect("script exists")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&script_path, permissions)
            .expect("script executable");
    }
    let mut cfg = config();
    cfg.executable = script_path.to_string_lossy().into_owned();
    cfg.env = vec![(
        "PAYLOAD_DIR".to_string(),
        dir.path().to_string_lossy().into_owned(),
    )];
    let mut child = SupervisedProcess::spawn(&cfg).expect_launched();
    let containment_file = child
        .take_containment()
        .expect("spawn provides containment read end");
    let mut reader =
        PipeReader::new(containment_file).expect("containment nonblocking");
    let pid_path = dir.path().join("grandchild.pid");
    let mut grandchild_pid = None;
    for _ in 0..200 {
        if let Ok(parsed) = std::fs::read_to_string(&pid_path)
            .unwrap_or_default()
            .trim()
            .parse::<u32>()
        {
            grandchild_pid = Some(parsed);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let grandchild_pid = grandchild_pid.expect("grandchild pid receipt lands");
    assert_eq!(
        reader.is_eof(),
        Some(false),
        "leader and grandchild hold the containment write end",
    );
    // SAFETY: signaling the fixture's own grandchild pid.
    unsafe {
        libc::kill(grandchild_pid as libc::pid_t, libc::SIGKILL);
    }
    let mut eof_seen = false;
    for _ in 0..200 {
        if reader.is_eof() == Some(true) {
            eof_seen = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        eof_seen,
        "containment closes once leader and grandchild are gone",
    );
    child.terminate();
}

#[cfg(unix)]
#[test]
fn spawn_and_terminate_true() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut true_config = config();
    true_config.executable = "true".to_string();
    let mut child = SupervisedProcess::spawn(&true_config).expect_launched();
    assert!(child.take_stdin().is_some());
    assert!(child.take_stdout().is_some());
    // `true` exits at once: cessation is prompt.
    let mut waited = false;
    for _ in 0..100 {
        if child.has_exited() == Some(true) {
            waited = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(waited, "exited child observes ceased");
    assert!(child.wait().expect("reap").success());
}

#[cfg(unix)]
#[test]
fn terminate_is_latched() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Script file, never a direct shell/sleep spawn (see
    // `sleeper_script`): the supervisor's injected argv would
    // otherwise be parsed as the child's own options.
    let (_dir, script) = sleeper_script("latched");
    let mut sleepy = config();
    sleepy.executable = script.to_string_lossy().into_owned();
    // Fail loudly (not silently skip) if the fixture cannot
    // start: a noexec temp mount or a broken supervisor spawn
    // must not let the custody assertions pass vacuously.
    let mut child = SupervisedProcess::spawn(&sleepy).expect_launched();
    assert_eq!(child.has_exited(), Some(false), "fresh sleep is alive");
    assert_eq!(child.terminate(), SignalOutcome::Signaled);
    assert_eq!(child.terminate(), SignalOutcome::Signaled);
    assert_eq!(child.kill(), SignalOutcome::Signaled);
    let _ = child.wait();
}

/// A revoked handle never signals, even while the group is
/// still alive: `AlreadyGone` while the child is verifiably
/// live proves the syscall was skipped (a real signal to this
/// live group would report `Signaled`, and a SIGKILL would
/// have killed it). Cleanup uses a raw group kill so the
/// revoked handle itself stays revoked to the end.
#[cfg(unix)]
#[test]
fn revoked_handle_never_signals_a_live_group() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Same script-file rule as above: no direct shell spawn.
    let (_dir, script) = sleeper_script("revoked");
    let mut sleepy = config();
    sleepy.executable = script.to_string_lossy().into_owned();
    let mut child = SupervisedProcess::spawn(&sleepy).expect_launched();
    let pid = child.id();
    assert_eq!(child.has_exited(), Some(false), "fresh sleep is alive");
    child.revoke_signaling();
    assert_eq!(
        child.terminate(),
        SignalOutcome::AlreadyGone,
        "revoked terminate short-circuits without a syscall"
    );
    assert_eq!(
        child.kill(),
        SignalOutcome::AlreadyGone,
        "revoked kill short-circuits without a syscall"
    );
    assert_eq!(
        child.has_exited(),
        Some(false),
        "revoked signals killed nothing: child still alive"
    );
    // Raw cleanup outside the revoked handle; then the reap
    // path revokes on its own.
    // SAFETY: signaling our own test group.
    unsafe {
        libc::killpg(pid as libc::pid_t, libc::SIGKILL);
    }
    let _ = child.wait();
    assert_eq!(
        child.terminate(),
        SignalOutcome::AlreadyGone,
        "reaped handle stays revoked"
    );
}

/// The injected signal seam records ordering without touching
/// any real unrelated process: with certain custody, TERM then
/// KILL record in order against the owned pid; the probe
/// suppresses the real killpg so the child is never actually
/// signaled through it.
#[cfg(unix)]
#[test]
fn signal_probe_records_custodied_escalation_order() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (_dir, script) = sleeper_script("probe-order");
    let mut sleepy = config();
    sleepy.executable = script.to_string_lossy().into_owned();
    let mut child = SupervisedProcess::spawn(&sleepy).expect_launched();
    let pid = child.id();
    child.set_signal_probe(Some(Mutex::new(Vec::new())));
    assert_eq!(child.has_exited(), Some(false), "fresh sleep is alive");
    assert_eq!(child.terminate(), SignalOutcome::Signaled);
    assert_eq!(child.kill(), SignalOutcome::Signaled);
    let recorded = child
        .signal_probe
        .as_ref()
        .expect("probe installed")
        .lock()
        .expect("probe readable")
        .clone();
    assert_eq!(
        recorded,
        vec![(pid, libc::SIGTERM), (pid, libc::SIGKILL)],
        "escalation records TERM then KILL against the owned pid"
    );
    // Custody still intact (nothing reaped): the child the probe
    // shielded is verifiably alive.
    assert_eq!(child.has_exited(), Some(false));
    // Real cleanup outside the probe: remove it, then the real
    // SIGKILL lands on the owned group and the reap revokes.
    child.set_signal_probe(None);
    assert_eq!(child.kill(), SignalOutcome::Signaled);
    let _ = child.wait();
    assert_eq!(
        child.terminate(),
        SignalOutcome::AlreadyGone,
        "reaped handle stays revoked"
    );
}

/// Custody lost suppresses every numeric signal: after an
/// external reap the probe records nothing (no killpg is even
/// attempted against the possibly-recycled number) and both
/// calls fail closed as uncertain. Uses `true` rather than
/// the sleeper script: the child only needs to exit so the
/// blocking reap returns at once — no 30s wait, no aliveness
/// window for the reaper to race.
#[cfg(unix)]
#[test]
fn uncertain_custody_suppresses_all_numeric_signals() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut true_config = config();
    true_config.executable = "true".to_string();
    let mut child = SupervisedProcess::spawn(&true_config).expect_launched();
    let pid = child.id();
    child.set_signal_probe(Some(Mutex::new(Vec::new())));
    // External reap destroys PID custody — the reaper error the
    // production teardown would see if another waiter ran first.
    // SAFETY: reaping our own direct child exactly once.
    let reaped =
        unsafe { libc::waitpid(pid as libc::pid_t, std::ptr::null_mut(), 0) };
    assert!(
        reaped == pid as libc::pid_t,
        "external reap takes the child"
    );
    assert_eq!(child.has_exited(), None, "reaped-outside PID is uncertain");
    assert!(
        matches!(child.terminate(), SignalOutcome::Uncertain(_)),
        "custody-lost terminate fails closed without signaling"
    );
    assert!(
        matches!(child.kill(), SignalOutcome::Uncertain(_)),
        "custody-lost kill fails closed without signaling"
    );
    assert!(
        child
            .signal_probe
            .as_ref()
            .expect("probe installed")
            .lock()
            .expect("probe readable")
            .is_empty(),
        "no numeric signal attempted after custody loss"
    );
}

/// The containment pair is born close-on-exec with no
/// inheritable window: mkfifo creates no fd, and the read end
/// opens O_CLOEXEC atomically. A held write end blocks EOF; a
/// closed one delivers it.
#[cfg(unix)]
#[test]
fn containment_pair_is_atomic_and_observes_holder() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::AsRawFd;
    let (dir, read, identity) = containment_pair().expect("pair creates");
    let path = dir.join("contain.fifo");
    // SAFETY: read-only flag query on an owned open fd.
    let flags = unsafe { libc::fcntl(read.as_raw_fd(), libc::F_GETFD) };
    assert!(flags >= 0, "flags are readable");
    assert_ne!(
        flags & libc::FD_CLOEXEC,
        0,
        "read end is close-on-exec from birth"
    );
    // The staged identity names this exact fifo.
    let check = fifo_identity(read.as_raw_fd()).expect("fstat reads");
    assert!(fifo_identity_matches(
        &check,
        identity.device,
        identity.inode
    ));
    assert!(check.device == identity.device);
    // SAFETY: the test holds the read end open, so a plain
    // O_WRONLY open succeeds without blocking. O_CLOEXEC so a
    // concurrently spawned test child never inherits a phantom
    // write end that would wedge the EOF assertion below.
    let path_cstr = std::ffi::CString::new(path.as_os_str().as_bytes());
    // SAFETY: NUL-terminated owned path, checked below.
    let path_cstr = path_cstr.expect("test path is NUL-clean");
    let write_fd = unsafe {
        libc::open(path_cstr.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC)
    };
    assert!(write_fd >= 0, "write end opens while held");
    let mut reader = PipeReader::new(read).expect("reader nonblocking");
    assert_eq!(reader.is_eof(), Some(false), "live holder blocks EOF");
    // SAFETY: owned test fd.
    unsafe { libc::close(write_fd) };
    assert_eq!(reader.is_eof(), Some(true), "closed write end reads EOF");
    drop(reader);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_dir(&dir);
    assert!(!dir.exists(), "teardown leaves no rendezvous behind");
}

#[test]
fn fifo_identity_match_is_exact() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let base = FifoIdentity {
        device: 7,
        inode: 42,
    };
    assert!(fifo_identity_matches(&base, 7, 42));
    assert!(!fifo_identity_matches(&base, 7, 43));
    assert!(!fifo_identity_matches(&base, 8, 42));
    assert!(!fifo_identity_matches(
        &FifoIdentity {
            device: 0,
            inode: 0
        },
        0,
        1
    ));
}

#[test]
fn setup_drop_cleans_the_rendezvous() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    let setup = containment_dir().expect("dir creates");
    let dir = setup.dir.as_ref().expect("dir owned").clone();
    assert!(dir.is_dir(), "private dir exists");
    assert_eq!(
        std::fs::metadata(&dir)
            .expect("metadata reads")
            .permissions()
            .mode()
            & 0o777,
        0o700,
        "rendezvous directory is private from creation"
    );
    // A fifo present at drop time is unlinked with the dir.
    let fifo = dir.join("contain.fifo");
    assert_eq!(
        unsafe {
            libc::mkfifo(
                std::ffi::CString::new(fifo.as_os_str().as_bytes())
                    .expect("test path is NUL-clean")
                    .as_ptr(),
                0o600,
            )
        },
        0,
        "test fifo creates"
    );
    drop(setup);
    assert!(!fifo.exists(), "drop unlinks the fifo");
    assert!(!dir.exists(), "drop removes dir and fifo");
}

#[test]
fn child_open_validates_identity_without_forking() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;

    // Private dir + fifo, Drop-guarded from creation like
    // production: `setup` stays alive until the end so every
    // failure below still cleans up.
    let setup = containment_dir().expect("dir creates");
    let dir = setup.dir.as_ref().expect("dir owned").clone();
    let path = dir.join("contain.fifo");
    let cpath = std::ffi::CString::new(path.as_os_str().as_bytes())
        .expect("test path is NUL-clean");
    // SAFETY: NUL-terminated owned path; no fd created.
    assert_eq!(
        unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) },
        0,
        "test fifo creates"
    );
    // SAFETY: read end opened here and held below.
    let read = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&path)
        .expect("read end opens");
    let identity = fifo_identity(read.as_raw_fd()).expect("identity reads");

    // Matching rendezvous opens.
    let fd = child_open_containment(&cpath, &identity);
    assert!(fd.is_ok(), "matching fifo opens");
    // SAFETY: owned test fd from the helper.
    unsafe { libc::close(fd.expect("opened above")) };

    // Wrong identity refuses without hanging.
    let wrong = FifoIdentity {
        device: identity.device,
        inode: identity.inode.wrapping_add(1),
    };
    assert!(
        child_open_containment(&cpath, &wrong).is_err(),
        "identity mismatch refuses"
    );

    // A regular file at the rendezvous path refuses: not a fifo.
    let regular = dir.join("plain.txt");
    std::fs::write(&regular, b"x").expect("plain file writes");
    let cpath2 = std::ffi::CString::new(regular.as_os_str().as_bytes())
        .expect("test path is NUL-clean");
    assert!(
        child_open_containment(&cpath2, &identity).is_err(),
        "non-fifo refuses"
    );
    let _ = std::fs::remove_file(&regular);

    // No reader held: a blocking O_WRONLY open would hang
    // here forever, so completing at all proves the open is
    // nonblocking. Without a reader the open is refused
    // (ENXIO) instead of parking the child setup.
    drop(read);
    let start = std::time::Instant::now();
    let refused = child_open_containment(&cpath, &identity);
    assert!(
        refused.is_err(),
        "readerless fifo refuses instead of hanging"
    );
    assert!(
        start.elapsed() < std::time::Duration::from_secs(5),
        "no-reader refusal must be immediate"
    );

    // A missing path refuses immediately instead of hanging:
    // the open is nonblocking.
    let missing =
        std::ffi::CString::new(dir.join("absent.fifo").as_os_str().as_bytes())
            .expect("test path is NUL-clean");
    assert!(
        child_open_containment(&missing, &identity).is_err(),
        "missing rendezvous refuses without blocking"
    );

    drop(setup);
    assert!(!dir.exists(), "teardown leaves no rendezvous behind");
}

/// Portable escape daemon: establishes its own session
/// (validated before the pid receipt), closes protocol stdout
/// (via the invoking redirect), retains stderr in a sibling
/// file, and sleeps. External `setsid` binaries are not
/// portable across unix hosts.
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

/// Writes the daemon-tree fixture: a leader script that stays
/// alive waiting on an intermediate shell, which backgrounds a
/// setsid'd daemon (`sleep`) that closes stdout/stderr. Receipt
/// files land in `dir` (named by the `PAYLOAD_DIR` env var):
/// `intermediate.pid` and `daemon.pid`. Returns the leader
/// script path.
#[cfg(unix)]
fn daemon_tree(
    dir: &std::path::Path,
    leader_waits: bool,
) -> std::path::PathBuf {
    write_daemon_helper(dir);
    let intermediate = dir.join("intermediate.sh");
    std::fs::write(
        &intermediate,
        "#!/bin/sh\npython3 \"$PAYLOAD_DIR/daemon.py\" \"$PAYLOAD_DIR/daemon.pid\" >&- 2>\"$PAYLOAD_DIR/daemon.stderr\" &\nwait\n",
    )
    .expect("intermediate script writes");
    let leader = dir.join("leader.sh");
    let leader_tail = if leader_waits { "wait\n" } else { "exit 0\n" };
    std::fs::write(
        &leader,
        format!(
            "#!/bin/sh\nsh \"$PAYLOAD_DIR/intermediate.sh\" &\necho $! > \"$PAYLOAD_DIR/intermediate.pid\"\n{leader_tail}"
        ),
    )
    .expect("leader script writes");
    for path in [&leader, &intermediate] {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(path)
                .expect("script exists")
                .permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(path, permissions)
                .expect("script executable");
        }
        let _ = path;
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
    let stderr_path = path.with_extension("stderr");
    let detail = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    panic!(
        "pid receipt {} never landed; helper stderr: {}",
        path.display(),
        detail.trim(),
    );
}

/// Whether a pid currently exists (null signal; ESRCH is the
/// only gone answer).
#[cfg(unix)]
fn pid_exists(pid: u32) -> bool {
    // SAFETY: signal 0 performs no action on the target.
    let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
    result == 0
        || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(all(unix, any(target_os = "linux", target_os = "macos")))]
#[test]
fn enumeration_finds_descendants_post_order() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::TempDir::new().expect("tempdir");
    let leader = daemon_tree(dir.path(), true);
    let mut cfg = config();
    cfg.executable = leader.to_string_lossy().into_owned();
    cfg.env = vec![(
        "PAYLOAD_DIR".to_string(),
        dir.path().to_string_lossy().into_owned(),
    )];
    let mut child = SupervisedProcess::spawn(&cfg).expect_launched();
    let leader_pid = child.id();
    let daemon_pid = wait_pid_file(&dir.path().join("daemon.pid"));
    let intermediate_pid = wait_pid_file(&dir.path().join("intermediate.pid"));
    let root_id =
        payload::payload_identity(leader_pid).expect("leader identity");
    let found = payload::enumerate_descendants(&[root_id])
        .expect("enumeration available on this platform");
    let pids: Vec<u32> = found.iter().map(|c| c.pid).collect();
    assert!(pids.contains(&daemon_pid), "daemon discovered: {pids:?}");
    assert!(
        pids.contains(&intermediate_pid),
        "intermediate discovered: {pids:?}"
    );
    let daemon_at = pids
        .iter()
        .position(|pid| *pid == daemon_pid)
        .expect("found");
    let intermediate_at = pids
        .iter()
        .position(|pid| *pid == intermediate_pid)
        .expect("found");
    assert!(
        daemon_at < intermediate_at,
        "post-order: daemon before its parent: {pids:?}"
    );
    let daemon_id = found
        .iter()
        .find(|c| c.pid == daemon_pid)
        .copied()
        .expect("daemon identity captured");
    let snapshot = payload::process_snapshot().expect("snapshot reads");
    assert!(
        snapshot.payload_alive(&daemon_id),
        "captured identity is alive with matching start marker"
    );
    // Cleanup: sweep-kill the daemon by identity, then reap the
    // leader through its own group termination.
    // SAFETY: signaling the fixture's own daemon pid.
    unsafe {
        libc::kill(daemon_id.pid as libc::pid_t, libc::SIGKILL);
    }
    child.terminate();
    let _ = child.wait();
    for _ in 0..100 {
        if !pid_exists(daemon_pid) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!pid_exists(daemon_pid), "daemon cleaned up");
}

#[cfg(all(unix, any(target_os = "linux", target_os = "macos")))]
#[test]
fn post_reap_walk_misses_reparented_daemon() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::TempDir::new().expect("tempdir");
    let leader = daemon_tree(dir.path(), true);
    let mut cfg = config();
    cfg.executable = leader.to_string_lossy().into_owned();
    cfg.env = vec![(
        "PAYLOAD_DIR".to_string(),
        dir.path().to_string_lossy().into_owned(),
    )];
    let mut child = SupervisedProcess::spawn(&cfg).expect_launched();
    let leader_pid = child.id();
    let daemon_pid = wait_pid_file(&dir.path().join("daemon.pid"));
    let intermediate_pid = wait_pid_file(&dir.path().join("intermediate.pid"));
    // Pre-signal walk (the fence's capture point) sees the
    // daemon through its intact parent chain.
    let root_id =
        payload::payload_identity(leader_pid).expect("leader identity");
    let before = payload::enumerate_descendants(&[root_id])
        .expect("enumeration available on this platform");
    assert!(
        before.iter().any(|c| c.pid == daemon_pid),
        "pre-signal walk pins the daemon"
    );
    // Group TERM kills leader and intermediate; the escaped
    // daemon reparents to init and survives untouched.
    child.terminate();
    let _ = child.wait();
    for _ in 0..200 {
        if !pid_exists(intermediate_pid) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        !pid_exists(intermediate_pid),
        "intermediate died with the group"
    );
    assert!(
        pid_exists(daemon_pid),
        "escaped daemon survives the group signal"
    );
    // Post-mortem walk from the dead leader is blind: this is
    // why capture must precede the signal.
    let after = payload::enumerate_descendants(&[root_id])
        .expect("enumeration available on this platform");
    assert!(
        !after.iter().any(|c| c.pid == daemon_pid),
        "post-mortem walk misses the reparented daemon"
    );
    // Cleanup outside the supervisor.
    // SAFETY: signaling the fixture's own daemon pid.
    unsafe {
        libc::kill(daemon_pid as libc::pid_t, libc::SIGKILL);
    }
    for _ in 0..100 {
        if !pid_exists(daemon_pid) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!pid_exists(daemon_pid), "daemon cleaned up");
}

#[cfg(target_os = "linux")]
#[test]
fn linux_stat_parser_tolerates_non_utf8_comm() {
    // comm may carry arbitrary non-UTF-8 bytes (prctl PR_SET_NAME
    // or an exec'd file with a non-UTF-8 name); the row must still
    // parse from the ASCII fields after the last ')'.
    let mut row: Vec<u8> = b"4242 (\xff\xfe daemon) ".to_vec();
    row.extend_from_slice(
        b"S 1 4242 4242 0 -1 4194304 100 0 0 0 0 0 0 0 20 0 1 0 987654 ",
    );
    row.extend_from_slice(b"0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n");
    let info =
        payload::parse_linux_stat(&row).expect("non-UTF-8 comm row parses");
    assert_eq!(info.ppid, 1);
    assert_eq!(info.started, 987654);
    assert!(!info.zombie);

    let mut zombie_row: Vec<u8> = b"4243 (daemon) ".to_vec();
    zombie_row.extend_from_slice(
        b"Z 1 4243 4243 0 -1 4194304 100 0 0 0 0 0 0 0 20 0 1 0 555 ",
    );
    zombie_row.extend_from_slice(b"0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n");
    let info =
        payload::parse_linux_stat(&zombie_row).expect("zombie row parses");
    assert_eq!(info.started, 555);
    assert!(info.zombie);
}

#[cfg(all(unix, any(target_os = "linux", target_os = "macos")))]
#[test]
fn capture_after_root_exit_fails_closed() {
    let _serial = super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::TempDir::new().expect("tempdir");
    let leader = daemon_tree(dir.path(), false);
    let mut cfg = config();
    cfg.executable = leader.to_string_lossy().into_owned();
    cfg.payload_sweep_required = true;
    cfg.env = vec![(
        "PAYLOAD_DIR".to_string(),
        dir.path().to_string_lossy().into_owned(),
    )];
    let mut child = SupervisedProcess::spawn(&cfg).expect_launched();
    let daemon_pid = wait_pid_file(&dir.path().join("daemon.pid"));
    for _ in 0..200 {
        if child.has_exited() == Some(true) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        child.has_exited(),
        Some(true),
        "leader exits before capture (chain already lost)"
    );
    child.capture_payloads();
    assert!(
        child.payload_enumeration_failed(),
        "zombie root at first capture latches the downgrade"
    );
    // Cleanup outside the supervisor.
    // SAFETY: signaling the fixture's own daemon pid.
    unsafe {
        libc::kill(daemon_pid as libc::pid_t, libc::SIGKILL);
    }
    let _ = child.wait();
}
