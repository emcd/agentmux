//! Supervisor-owned lifecycle over the live transport adapters.
//!
//! Each test drives the built binary (tmux or pty) through the
//! production owner only: `launch_and_bind` (spawn, hello,
//! validation against the spawned target, result, ping proof),
//! then `retire` with owner-observed cessation and a Positive
//! verdict. No scripted fixture: the adapter seeds a live pane or
//! pty child from the deterministic seed scripts.

use std::time::{Duration, Instant};

use agentmux::relay::{
    AdapterProfile, AdapterSupervisorConfig, BindRefusal, FenceVerdict,
    Supervisor,
};

fn tmux_binary() -> String {
    let mut path = std::env::current_exe().expect("test executable path");
    path.pop();
    if path.file_name().and_then(|name| name.to_str()) == Some("deps") {
        path.pop();
    }
    path.join("agentmux-adapter-tmux")
        .to_string_lossy()
        .into_owned()
}

#[cfg(feature = "pty")]
fn pty_binary() -> String {
    let mut path = std::env::current_exe().expect("test executable path");
    path.pop();
    if path.file_name().and_then(|name| name.to_str()) == Some("deps") {
        path.pop();
    }
    path.join("agentmux-adapter-pty")
        .to_string_lossy()
        .into_owned()
}

fn seed_script(name: &str) -> String {
    std::fs::canonicalize(format!("tests/fixtures/adapter/panes/{name}"))
        .expect("seed script exists")
        .to_string_lossy()
        .into_owned()
}

fn config_for(
    executable: &str,
    target: &str,
    seed: &str,
    directory: &std::path::Path,
) -> AdapterSupervisorConfig {
    let mut config = AdapterSupervisorConfig::minimal(
        executable.to_string(),
        target,
        AdapterProfile::Generic,
    );
    config.args = vec![
        "--initial-command".to_string(),
        seed.to_string(),
        "--directory".to_string(),
        directory.to_string_lossy().into_owned(),
    ];
    config
}

fn bind_and_retire(
    executable: &str,
    target: &str,
    seed: &str,
    directory: &tempfile::TempDir,
) {
    let supervisor = Supervisor::new(config_for(
        executable,
        target,
        seed,
        directory.path(),
    ))
    .expect("config validates");
    let mut bound = match supervisor.launch_and_bind() {
        Ok(bound) => bound,
        Err(BindRefusal::Refused(failure)) => panic!(
            "live adapter must bind: {} ({})",
            failure.code, failure.reason
        ),
        Err(other) => panic!("live adapter must bind: {other:?}"),
    };
    assert_eq!(bound.generation(), 1);
    assert_eq!(bound.target(), target);
    // The pane/child stays live well past the handshake: admission
    // rested on ping proof rather than on an immediate exit.
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        bound.has_exited() == Some(false),
        "bound live adapter stays up after ping proof",
    );
    match supervisor.retire(&mut bound, Duration::from_secs(15)) {
        Ok(retired) => {
            assert!(
                matches!(retired.verdict(), FenceVerdict::Positive),
                "terminated child observes cessation",
            );
            assert_eq!(retired.generation(), 1);
        },
        Err(other) => panic!("retire must succeed: {other:?}"),
    }
}

#[test]
fn live_tmux_adapter_binds_and_retires_through_supervisor() {
    let directory = tempfile::TempDir::new().expect("tempdir");
    bind_and_retire(
        &tmux_binary(),
        "alpha",
        &seed_script("seed-tmux.sh"),
        &directory,
    );
}

#[cfg(feature = "pty")]
#[test]
fn live_pty_adapter_binds_and_retires_through_supervisor() {
    let directory = tempfile::TempDir::new().expect("tempdir");
    bind_and_retire(
        &pty_binary(),
        "alpha",
        &seed_script("seed-pty.sh"),
        &directory,
    );
}

/// A HUP/TERM-ignoring payload that outlives its parent shell: the
/// shell is the direct child and the sleeper its grandchild, so a
/// group-only SIGTERM fence reaches neither. Retire must still end
/// with every payload process reaped — a Positive verdict with a
/// survivor still running is the failure this test exists to catch.
/// The sleep duration doubles as the per-transport identity so
/// parallel tests never observe each other's payloads.
fn payload_alive(marker: &str) -> bool {
    std::process::Command::new("pgrep")
        .args(["-f", marker])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn await_payload_present(marker: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !payload_alive(marker) {
        assert!(
            Instant::now() < deadline,
            "resistant payload never appeared"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn bind_retire_and_prove_no_survivors(
    executable: &str,
    target: &str,
    seed: &str,
    marker: &str,
    directory: &tempfile::TempDir,
) {
    let supervisor = Supervisor::new(config_for(
        executable,
        target,
        seed,
        directory.path(),
    ))
    .expect("config validates");
    let mut bound = match supervisor.launch_and_bind() {
        Ok(bound) => bound,
        Err(BindRefusal::Refused(failure)) => panic!(
            "live adapter must bind: {} ({})",
            failure.code, failure.reason
        ),
        Err(other) => panic!("live adapter must bind: {other:?}"),
    };
    // The payload must genuinely be alive before retire: otherwise
    // the no-survivor assertion afterwards proves nothing.
    await_payload_present(marker);
    match supervisor.retire(&mut bound, Duration::from_secs(20)) {
        Ok(retired) => {
            assert!(
                matches!(retired.verdict(), FenceVerdict::Positive),
                "terminated payload observes cessation",
            );
            // Replacement rides the same proof: admit the next
            // generation, bind a fresh payload set, and retire it
            // again — still with no survivors at the end.
            let mut bound = match supervisor.admit_replacement(&retired) {
                Ok(bound) => bound,
                Err(other) => panic!("replacement must admit: {other:?}"),
            };
            assert_eq!(bound.generation(), 2);
            await_payload_present(marker);
            match supervisor.retire(&mut bound, Duration::from_secs(20)) {
                Ok(retired) => {
                    assert!(
                        matches!(retired.verdict(), FenceVerdict::Positive),
                        "replacement retires cleanly too",
                    );
                },
                Err(other) => {
                    panic!("replacement retire must succeed: {other:?}")
                },
            }
        },
        Err(other) => panic!("retire must succeed: {other:?}"),
    }
    assert!(
        !payload_alive(marker),
        "no {marker} payload may survive a positive retire"
    );
}

#[test]
fn resistant_tmux_payload_cannot_outlive_retire() {
    let directory = tempfile::TempDir::new().expect("tempdir");
    bind_retire_and_prove_no_survivors(
        &tmux_binary(),
        "alpha",
        &seed_script("seed-resistant-tmux.sh"),
        "sleep 121",
        &directory,
    );
}

#[cfg(feature = "pty")]
#[test]
fn resistant_pty_payload_cannot_outlive_retire() {
    let directory = tempfile::TempDir::new().expect("tempdir");
    bind_retire_and_prove_no_survivors(
        &pty_binary(),
        "alpha",
        &seed_script("seed-resistant-pty.sh"),
        "sleep 122",
        &directory,
    );
}
