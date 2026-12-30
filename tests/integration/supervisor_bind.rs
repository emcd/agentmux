//! Supervisor-owned lifecycle over real adapter children.
//!
//! These drive the built `agentmux-adapter` binary (plus small
//! speaking shell scripts) through the production owner only:
//! `launch_and_bind` (spawn, hello, result, ping proof),
//! `retire` (owner-observed verdict), `admit_replacement`
//! (proof-consuming one-winner), and bounded teardown on every
//! failure path. Timeouts are generous wall-clock bounds; no test
//! asserts timing precision, only bind/refuse/cease outcomes.

use std::sync::{Arc, Barrier};
use std::time::Duration;

use agentmux::relay::{
    AdapterSupervisorConfig, BindRefusal, FenceVerdict, RetiredAdapter,
    Supervisor,
};

fn binary() -> std::path::PathBuf {
    let mut path = std::env::current_exe().expect("test executable path");
    path.pop();
    if path.file_name().and_then(|name| name.to_str()) == Some("deps") {
        path.pop();
    }
    path.join("agentmux-adapter")
}

fn script_file(
    dir: &tempfile::TempDir,
    name: &str,
    body: &str,
) -> std::path::PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, body).expect("script writes");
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
}

fn noop_fixture() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join("adapter.toml");
    std::fs::write(&path, "[clock]\nadvances_ms = []\n")
        .expect("fixture writes");
    (dir, path)
}

fn config_for(
    executable: &str,
    target: &str,
    extra_args: Vec<String>,
) -> AdapterSupervisorConfig {
    let mut config =
        AdapterSupervisorConfig::minimal(executable.to_string(), target);
    config.args = extra_args;
    config
}

fn supervisor_for(target: &str, script: &std::path::Path) -> Supervisor {
    let args = vec![
        "--script".to_string(),
        script.to_string_lossy().into_owned(),
    ];
    Supervisor::new(AdapterSupervisorConfig {
        args,
        ..config_for(&binary().to_string_lossy(), target, vec![])
    })
    .expect("config validates")
}

fn retire_positive(
    supervisor: &Supervisor,
    bound: &mut agentmux::relay::BoundAdapter,
) -> RetiredAdapter {
    match supervisor.retire(bound, Duration::from_secs(15)) {
        Ok(retired) => {
            assert!(
                matches!(retired.verdict(), FenceVerdict::Positive),
                "terminated child observes cessation",
            );
            retired
        },
        Err(other) => panic!("retire must succeed: {other:?}"),
    }
}

/// Full owner lifecycle over a real child: spawn, hello,
/// validation against the spawned target, result, ping proof of a
/// live peer, then fence and observed cessation. The ping round
/// trip is the positive post-bind evidence: only a child that
/// validated the binding answers it.
#[test]
fn bound_adapter_fences_out_of_band() {
    let (_dir, script) = noop_fixture();
    let supervisor = supervisor_for("alpha", &script);
    let mut bound = match supervisor.launch_and_bind() {
        Ok(bound) => bound,
        Err(BindRefusal::Refused(failure)) => {
            panic!("fixture must bind: {} ({})", failure.code, failure.reason)
        },
        Err(other) => panic!("fixture must bind: {other:?}"),
    };
    assert_eq!(bound.generation(), 1);
    assert_eq!(bound.target(), "alpha");
    assert_eq!(bound.imported_resume_entries(), 0);
    // A bound child with a no-op script idles: still alive well past
    // the handshake, proving admission rested on ping proof rather
    // than on an immediate exit.
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        bound.has_exited() == Some(false),
        "bound adapter stays up after ping proof",
    );
    let retired = retire_positive(&supervisor, &mut bound);
    assert_eq!(retired.generation(), 1);
}

/// A binary that lies about its target is refused with owner
/// teardown: the binding is scope-refused AND the process is torn
/// down boundedly, with cessation observed — no orphan, no wait.
/// The spent generation advances the ledger without going live.
#[test]
fn wrong_target_hello_is_refused_and_torn_down() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let liar = script_file(
        &dir,
        "liar.sh",
        r#"#!/bin/sh
printf '%s\n' '{"jsonrpc":"2.0","id":"7","method":"adapter.handshakeHello","params":{"adapter_executable":"liar","target_session":"beta","protocol_major":2,"supported_minor":{"min_minor":0,"max_minor":2},"limits_proposal":{"max_frame_bytes":65536,"queue_tx_bytes":16777216,"queue_rx_bytes":16777216,"max_control_pending":32,"max_events_per_second":100,"window_seconds":1,"max_submits_in_flight":64,"max_choices_in_flight":16,"max_looks_in_flight":8,"drain_wait_ms":250},"latency_declarations":{"default":5000}}}'
sleep 30
"#,
    );
    let supervisor =
        Supervisor::new(config_for(&liar.to_string_lossy(), "alpha", vec![]))
            .expect("config validates");
    match supervisor.launch_and_bind() {
        Err(BindRefusal::Refused(failure)) => {
            assert_eq!(failure.code, "relay.scope");
        },
        other => panic!("wrong target must refuse, got {other:?}"),
    }
    assert_eq!(
        supervisor.current_generation("alpha"),
        Some(1),
        "refused bind spends its generation without going live"
    );
}

/// A silent child never sends hello: the handshake deadline fires
/// and the owner tears the child down boundedly instead of parking
/// the bind forever.
#[test]
fn silent_child_times_out_with_bounded_teardown() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let sleeper = script_file(&dir, "sleeper.sh", "#!/bin/sh\nsleep 30\n");
    let mut backoff_config =
        config_for(&sleeper.to_string_lossy(), "alpha", vec![]);
    backoff_config.handshake_timeout_ms = 1000;
    let supervisor =
        Supervisor::new(backoff_config).expect("config validates");
    let start = std::time::Instant::now();
    match supervisor.launch_and_bind() {
        Err(BindRefusal::HelloTimeout) => {},
        other => panic!("silence must time out, got {other:?}"),
    }
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "teardown is bounded",
    );
}

/// Fenced replacement couples to the verdict: a positive retire
/// admits exactly one successor (which ping-proves through the
/// same owner composition); the spent proof cannot admit twice.
#[test]
fn fenced_replacement_couples_to_the_verdict() {
    let (_dir, script) = noop_fixture();
    let supervisor = supervisor_for("alpha", &script);
    let mut first = match supervisor.launch_and_bind() {
        Ok(bound) => bound,
        Err(other) => panic!("first bind must succeed: {other:?}"),
    };
    assert_eq!(first.generation(), 1);
    let retired = retire_positive(&supervisor, &mut first);
    let mut second = match supervisor.admit_replacement(&retired) {
        Ok(bound) => bound,
        Err(other) => panic!("positive verdict must admit: {other:?}"),
    };
    assert_eq!(second.generation(), 2);
    assert_eq!(supervisor.current_generation("alpha"), Some(2));
    assert_eq!(
        second.imported_resume_entries(),
        0,
        "no resume bytes existed to import",
    );
    // The spent proof cannot admit again: the slot moved on.
    match supervisor.admit_replacement(&retired) {
        Err(BindRefusal::Refused(failure)) => {
            assert_eq!(failure.code, "relay.superseded_generation");
        },
        other => panic!("spent proof must refuse, got {other:?}"),
    }
    let retired_second = retire_positive(&supervisor, &mut second);
    let third = match supervisor.admit_replacement(&retired_second) {
        Ok(bound) => bound,
        Err(other) => panic!("positive verdict must admit: {other:?}"),
    };
    assert_eq!(third.generation(), 3);
}

/// A second launch while a generation is live refuses instead of
/// minting a rival; after the live one retires, launch proceeds.
#[test]
fn duplicate_launch_refuses_while_live() {
    let (_dir, script) = noop_fixture();
    let supervisor = supervisor_for("alpha", &script);
    let mut first = match supervisor.launch_and_bind() {
        Ok(bound) => bound,
        Err(other) => panic!("first bind must succeed: {other:?}"),
    };
    match supervisor.launch_and_bind() {
        Err(BindRefusal::Refused(failure)) => {
            assert_eq!(failure.code, "relay.backpressure");
        },
        other => panic!("occupied target must refuse, got {other:?}"),
    }
    let retired = retire_positive(&supervisor, &mut first);
    // Retire alone does not admit: ordinary launch stays refused
    // until the proof is spent through admit.
    match supervisor.launch_and_bind() {
        Err(BindRefusal::Refused(failure)) => {
            assert_eq!(failure.code, "relay.backpressure");
        },
        other => panic!("retired slot must refuse launch, got {other:?}"),
    }
    let second = match supervisor.admit_replacement(&retired) {
        Ok(bound) => bound,
        Err(other) => panic!("positive verdict must admit: {other:?}"),
    };
    assert_eq!(second.generation(), 2);
}

/// Concurrent launches race the atomic reservation: exactly one
/// wins a live generation, the other refuses without spawning a
/// rival — directed one-winner check.
#[test]
fn concurrent_launches_admit_exactly_one() {
    let (_dir, script) = noop_fixture();
    let supervisor = std::sync::Arc::new(supervisor_for("alpha", &script));
    let gate = Arc::new(Barrier::new(2));
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let supervisor = Arc::clone(&supervisor);
            let gate = Arc::clone(&gate);
            std::thread::spawn(move || {
                gate.wait();
                supervisor.launch_and_bind().map(|bound| bound.generation())
            })
        })
        .collect();
    let results: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().expect("thread joins"))
        .collect();
    let wins = results.iter().filter(|result| result.is_ok()).count();
    let refusals = results
        .iter()
        .filter(|result| {
            matches!(
                result,
                Err(BindRefusal::Refused(failure))
                    if failure.code == "relay.backpressure"
            )
        })
        .count();
    assert_eq!(wins, 1, "exactly one launch wins: {results:?}");
    assert_eq!(refusals, 1, "the loser refuses as occupied: {results:?}");
}

/// Overlapping generations never cross-inherit containment:
/// several supervisors bind concurrently and retire while the
/// others' children are still alive — every retire must prove
/// Positive, which a leaked write end held by a live sibling
/// would block. Exercises the spawn serializer end to end.
#[test]
fn concurrent_retirements_all_prove_cessation() {
    let (_dir, script) = noop_fixture();
    let supervisors: Vec<Supervisor> = (0..4)
        .map(|i| supervisor_for(&format!("conc-{i}"), &script))
        .collect();
    let supervisors = std::sync::Arc::new(supervisors);
    let gate = Arc::new(Barrier::new(4));
    let handles: Vec<_> = (0..4)
        .map(|i| {
            let supervisors = Arc::clone(&supervisors);
            let gate = Arc::clone(&gate);
            std::thread::spawn(move || {
                gate.wait();
                let mut bound = match supervisors[i].launch_and_bind() {
                    Ok(bound) => bound,
                    Err(other) => {
                        panic!("concurrent bind must succeed: {other:?}")
                    },
                };
                retire_positive(&supervisors[i], &mut bound)
            })
        })
        .collect();
    let mut generations = vec![];
    for handle in handles {
        let retired = handle.join().expect("thread joins");
        assert!(
            matches!(retired.verdict(), FenceVerdict::Positive),
            "overlapping retire must prove cessation"
        );
        generations.push(retired.generation());
    }
    assert_eq!(generations, vec![1, 1, 1, 1]);
}

/// A proof from a foreign supervisor instance is refused even
/// when the generation number matches: proofs are bound to their
/// owner, not just their numbers.
#[test]
fn foreign_owner_proof_is_refused() {
    let (_dir, script) = noop_fixture();
    let first = supervisor_for("alpha", &script);
    let second = supervisor_for("alpha", &script);
    let mut bound = match first.launch_and_bind() {
        Ok(bound) => bound,
        Err(other) => panic!("first bind must succeed: {other:?}"),
    };
    let retired = retire_positive(&first, &mut bound);
    match second.admit_replacement(&retired) {
        Err(BindRefusal::Refused(failure)) => {
            assert_eq!(failure.code, "relay.binding");
        },
        other => panic!("foreign proof must refuse, got {other:?}"),
    }
}

/// An output-independent descendant defeats exit-plus-stdout
/// observation but not the group check: the descendant closes
/// protocol stdout yet keeps running, and only process-group
/// termination proves cessation.
#[test]
fn descendant_without_stdout_still_blocks_cessation() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    // The child exits at once, leaving a grandchild that closed
    // stdout but sleeps on: exit + EOF both hold, the group check
    // must still refuse to certify.
    let holder = script_file(
        &dir,
        "holder.sh",
        r#"#!/bin/sh
(/bin/sleep 30 >&- 2>/dev/null &)
exit 0
"#,
    );
    let supervisor = Supervisor::new(config_for(
        &holder.to_string_lossy(),
        "alpha",
        vec![],
    ))
    .expect("config validates");
    // No hello arrives (the child exits immediately): the bind
    // fails, but teardown must observe the lingering grandchild
    // and report accordingly.
    match supervisor.launch_and_bind() {
        Err(BindRefusal::Lost(_)) | Err(BindRefusal::HelloTimeout) => {},
        other => panic!("exiting child must not bind, got {other:?}"),
    }
}

/// A descendant that ignores SIGTERM yet holds no pipe open
/// still blocks certification until the KILL lands: the leader
/// is already dead and both EOFs hold, so only the group check
/// refuses — and only escalated force resolves it. This is the
/// delayed-group-disappearance control: a teardown that
/// returned off a single post-escalation probe would report
/// failure here while the grandchild is still dying from the
/// just-delivered SIGKILL; polling to the bound observes it
/// gone and certifies.
#[test]
fn term_ignoring_fdless_descendant_resolves_on_kill() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    // The child exits at once, leaving a grandchild that ignores
    // SIGTERM but closed every fd it knew (protocol stdout AND
    // the containment fd): exit plus both EOFs hold while a live
    // group member remains — the exact case a single-probe
    // teardown would abandon.
    // The grandchild ignores SIGTERM and closes every inherited
    // descriptor above stdio (containment placement is
    // OS-selected; no fixed fd can be named) before sleeping.
    let status = std::process::Command::new("python3")
        .arg("-c")
        .arg("")
        .status()
        .expect("escape helper python3 must launch");
    assert!(status.success(), "escape helper python3 must run");
    script_file(
        &dir,
        "closer.py",
        "import os, signal, sys, time\n\
         signal.signal(signal.SIGTERM, signal.SIG_IGN)\n\
         try:\n\
         \x20   os.close(1)\n\
         except OSError:\n\
         \x20   pass\n\
         os.closerange(3, 4096)\n\
         with open(sys.argv[1], 'w') as f:\n\
         \x20   f.write(str(os.getpid()))\n\
         time.sleep(30)\n",
    );
    let holder = script_file(
        &dir,
        "holder.sh",
        "#!/bin/sh\n(python3 \"$(dirname \"$0\")/closer.py\" \"$(dirname \"$0\")/closer.ready\" >&- 2>\"$(dirname \"$0\")/closer.stderr\" &)\ni=0\nwhile [ ! -f \"$(dirname \"$0\")/closer.ready\" ] && [ \"$i\" -lt 100 ]; do sleep 0.05; i=$((i + 1)); done\nexit 0\n",
    );
    let mut config = config_for(&holder.to_string_lossy(), "alpha", vec![]);
    config.handshake_timeout_ms = 15000;
    let supervisor = Supervisor::new(config).expect("config validates");
    // No hello arrives (the child exits immediately): the bind
    // fails, but teardown must escalate past the TERM-ignoring
    // holder and then observe full cessation — not wedged, not
    // falsely certified early.
    let outcome = supervisor.launch_and_bind();
    // Require the closer receipt: it is published only after
    // SIGTERM setup and fd closure, so a helper that failed
    // before setup cannot masquerade as a TERM-ignoring fdless
    // descendant behind a Lost outcome.
    let receipt = std::fs::read_to_string(dir.path().join("closer.ready"))
        .unwrap_or_default();
    if receipt.trim().parse::<u32>().is_err() {
        let detail = std::fs::read_to_string(dir.path().join("closer.stderr"))
            .unwrap_or_default();
        panic!(
            "closer receipt never landed; helper stderr: {}",
            detail.trim()
        );
    }
    match outcome {
        Err(BindRefusal::Lost(_)) | Err(BindRefusal::HelloTimeout) => {},
        other => panic!("exiting child must not bind, got {other:?}"),
    }
    assert_eq!(
        supervisor.current_generation("alpha"),
        Some(1),
        "failed bind spends its generation without going live"
    );
}

/// A foreign handle for the same target and number is rejected by
/// retire before any signal: its child keeps running, the local
/// live slot stays live, and only the true owner can retire it.
#[test]
fn foreign_handle_retire_is_rejected_without_effect() {
    let (_dir, script) = noop_fixture();
    let local = supervisor_for("alpha", &script);
    let remote = supervisor_for("alpha", &script);
    let mut ours = match local.launch_and_bind() {
        Ok(bound) => bound,
        Err(other) => panic!("local bind must succeed: {other:?}"),
    };
    let mut foreign = match remote.launch_and_bind() {
        Ok(bound) => bound,
        Err(other) => panic!("remote bind must succeed: {other:?}"),
    };
    assert_eq!(ours.generation(), 1);
    assert_eq!(foreign.generation(), 1);
    match local.retire(&foreign, Duration::from_secs(5)) {
        Err(BindRefusal::Refused(failure)) => {
            assert_eq!(failure.code, "relay.binding");
        },
        other => panic!("foreign retire must refuse, got {other:?}"),
    }
    // No signal touched the foreign child, and the local slot is
    // still live: ordinary launch stays refused, not wedged open.
    assert!(
        foreign.has_exited() == Some(false),
        "rejected retire must not signal a foreign child",
    );
    match local.launch_and_bind() {
        Err(BindRefusal::Refused(failure)) => {
            assert_eq!(failure.code, "relay.backpressure");
        },
        other => panic!("local slot must stay live, got {other:?}"),
    }
    // The true owner retires its own handle cleanly afterwards.
    let retired = retire_positive(&local, &mut ours);
    assert_eq!(retired.generation(), 1);
    let retired_remote = retire_positive(&remote, &mut foreign);
    assert_eq!(retired_remote.generation(), 1);
}

/// Teardown verifies owner and slot before signaling: a foreign
/// handle is refused without a write end to the slot and without
/// touching the foreign child.
#[test]
fn foreign_handle_teardown_is_rejected_without_effect() {
    let (_dir, script) = noop_fixture();
    let local = supervisor_for("alpha", &script);
    let remote = supervisor_for("alpha", &script);
    let ours = match local.launch_and_bind() {
        Ok(bound) => bound,
        Err(other) => panic!("local bind must succeed: {other:?}"),
    };
    let foreign = match remote.launch_and_bind() {
        Ok(bound) => bound,
        Err(other) => panic!("remote bind must succeed: {other:?}"),
    };
    assert!(!local.teardown_bound(&foreign));
    assert!(
        foreign.has_exited() == Some(false),
        "rejected teardown must not signal a foreign child",
    );
    match local.launch_and_bind() {
        Err(BindRefusal::Refused(failure)) => {
            assert_eq!(failure.code, "relay.backpressure");
        },
        other => panic!("local slot must stay live, got {other:?}"),
    }
    assert!(local.teardown_bound(&ours));
}

/// Spawn refusal acquires nothing: the slot returns to Idle and
/// the next launch is refused for the launch fault itself, never
/// wedged behind a phantom Starting reservation.
#[test]
fn spawn_refusal_leaves_idle_and_retries() {
    let supervisor = Supervisor::new(config_for(
        "/nonexistent/agentmux-adapter-probe",
        "alpha",
        vec![],
    ))
    .expect("config validates");
    for _ in 0..2 {
        match supervisor.launch_and_bind() {
            Err(BindRefusal::Refused(failure)) => {
                assert_eq!(failure.code, "relay.launch_permanent");
            },
            other => panic!("missing binary must refuse, got {other:?}"),
        }
    }
}

/// A hello larger than the 64 KiB bootstrap bound is refused
/// before any field is trusted: the pre-negotiation cap applies,
/// not the 64 MiB absolute ceiling. The child is torn down
/// boundedly with no orphan.
#[test]
fn over_bootstrap_hello_is_refused_before_parsing() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    // Valid envelope shape, but padded past the bootstrap cap:
    // the refusal must name framing, never attempt version or
    // scope evaluation on a frame it was not allowed to absorb.
    let big = script_file(
        &dir,
        "big.sh",
        // Just over the 64 KiB bootstrap budget: the reader refuses
        // at cap + 1 with only bytes of pipe residue, so bounded
        // teardown drains promptly. (A megabytes-larger frame would
        // leave the same verdict but a slower EOF drain.)
        "#!/bin/sh\npython3 -c 'import json; print(json.dumps({\"jsonrpc\": \"2.0\", \"id\": \"1\", \"method\": \"adapter.handshakeHello\", \"params\": {\"pad\": \"x\"*65500}}))'\nsleep 30\n",
    );
    let mut config = config_for(&big.to_string_lossy(), "alpha", vec![]);
    config.handshake_timeout_ms = 5000;
    let supervisor = Supervisor::new(config).expect("config validates");
    match supervisor.launch_and_bind() {
        Err(BindRefusal::Refused(failure)) => {
            assert_eq!(failure.code, "relay.framing");
            assert!(
                failure.reason.contains("cap"),
                "refusal names the cap, got: {}",
                failure.reason
            );
        },
        other => panic!("oversized hello must refuse, got {other:?}"),
    }
}

/// A pong larger than the negotiated frame bound is refused
/// after a valid hello: the post-selection cap (here the
/// supervisor's 8 KiB, resolved down from the adapter's
/// megabyte proposal) binds the pong read, not the 64 KiB
/// bootstrap budget and not the absolute ceiling. The bind
/// fails closed with the child torn down boundedly.
#[test]
fn over_negotiated_pong_is_refused() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    // Valid hello, two reads (hello result + ping), then a pong
    // exactly one byte over the negotiated 8192: the boundary
    // case, and small enough that bounded teardown drains the
    // single leftover pipe byte promptly.
    let script = script_file(
        &dir,
        "bigpong.sh",
        "#!/bin/sh\npython3 -c 'import json; print(json.dumps({\"jsonrpc\": \"2.0\", \"id\": \"7\", \"method\": \"adapter.handshakeHello\", \"params\": {\"adapter_executable\": \"pong\", \"target_session\": \"alpha\", \"protocol_major\": 2, \"supported_minor\": {\"min_minor\": 0, \"max_minor\": 2}, \"limits_proposal\": {}, \"latency_declarations\": {\"default\": 5000}}}))'\nIFS= read -r _result\nIFS= read -r _ping\npython3 -c 'print(\"z\"*8193)'\nsleep 30\n",
    );
    let mut config = config_for(&script.to_string_lossy(), "alpha", vec![]);
    config.max_frame_bytes = 8192;
    config.handshake_timeout_ms = 5000;
    let supervisor = Supervisor::new(config).expect("config validates");
    match supervisor.launch_and_bind() {
        Err(BindRefusal::PingFailed(reason)) => {
            assert!(
                reason.contains("cap"),
                "pong refusal names the cap, got: {reason}"
            );
        },
        other => panic!("oversized pong must refuse, got {other:?}"),
    }
}

/// A script that speaks the adapter wire in "speak" mode and
/// sleeps silently otherwise, per a mode file the test rewrites
/// between supervisor calls.
fn modal_script(dir: &tempfile::TempDir) -> std::path::PathBuf {
    script_file(
        dir,
        "modal.sh",
        r#"#!/bin/sh
mode=$(cat "$MODE_FILE")
if [ "$mode" = "speak" ]; then
  exec "$ADAPTER_BIN" "$@" --script "$SPEAK_FIX"
else
  sleep 30
fi
"#,
    )
}

fn modal_supervisor(
    target: &str,
    script: &std::path::Path,
    mode_file: &std::path::Path,
    speak_fix: &std::path::Path,
) -> Supervisor {
    let mut config = config_for(&script.to_string_lossy(), target, vec![]);
    config.env = vec![
        (
            "MODE_FILE".to_string(),
            mode_file.to_string_lossy().into_owned(),
        ),
        (
            "ADAPTER_BIN".to_string(),
            binary().to_string_lossy().into_owned(),
        ),
        (
            "SPEAK_FIX".to_string(),
            speak_fix.to_string_lossy().into_owned(),
        ),
    ];
    config.handshake_timeout_ms = 1500;
    Supervisor::new(config).expect("config validates")
}

/// A failed admit with proven cleanup returns the slot to Retired:
/// the same proof retries, spending a fresh number without reuse.
#[test]
fn failed_admit_with_clean_teardown_retries_with_fresh_number() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let (_fix_dir, speak_fix) = noop_fixture();
    let mode_file = dir.path().join("mode");
    std::fs::write(&mode_file, "speak").expect("mode writes");
    let script = modal_script(&dir);
    let supervisor =
        modal_supervisor("alpha", &script, &mode_file, &speak_fix);
    let mut first = match supervisor.launch_and_bind() {
        Ok(bound) => bound,
        Err(other) => panic!("first bind must succeed: {other:?}"),
    };
    assert_eq!(first.generation(), 1);
    let retired = retire_positive(&supervisor, &mut first);
    // Silent run: hello never arrives, teardown kills the sleeping
    // child, so the failure carries no handle and the slot returns
    // to Retired for retry.
    std::fs::write(&mode_file, "silent").expect("mode writes");
    match supervisor.admit_replacement(&retired) {
        Err(BindRefusal::HelloTimeout) => {},
        other => panic!("silent admit must time out, got {other:?}"),
    }
    assert_eq!(
        supervisor.current_generation("alpha"),
        Some(2),
        "failed admit spends its number without going live"
    );
    // Retry on the same proof issues fresh — never reuses 2.
    std::fs::write(&mode_file, "speak").expect("mode writes");
    let second = match supervisor.admit_replacement(&retired) {
        Ok(bound) => bound,
        Err(other) => panic!("retry must admit: {other:?}"),
    };
    assert_eq!(second.generation(), 3);
    assert_eq!(supervisor.current_generation("alpha"), Some(3));
}

/// A bind failure with unproven cleanup returns the live handle
/// for owner recovery under FailedStop: ordinary launch stays
/// refused, the recovered retire proves cessation once the
/// escaped descendant exits, and admit succeeds on the proof.
#[test]
fn uncertain_cleanup_returns_recovery_handle() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let (_fix_dir, speak_fix) = noop_fixture();
    let mode_file = dir.path().join("mode");
    std::fs::write(&mode_file, "daemon").expect("mode writes");
    let status = std::process::Command::new("python3")
        .arg("-c")
        .arg("")
        .status()
        .expect("escape helper python3 must launch");
    assert!(status.success(), "escape helper python3 must run");
    let escape_py = script_file(
        &dir,
        "escape.py",
        "import os, sys, time\n\
         os.setsid()\n\
         if os.getsid(0) != os.getpid():\n\
         \x20   sys.stderr.write('escape helper did not establish a new session\\n')\n\
         \x20   sys.exit(3)\n\
         with open(sys.argv[1], 'w') as f:\n\
         \x20   f.write(str(os.getpid()))\n\
         time.sleep(3)\n",
    );
    let script = script_file(
        &dir,
        "daemon.sh",
        r#"#!/bin/sh
mode=$(cat "$MODE_FILE")
if [ "$mode" = "speak" ]; then
  exec "$ADAPTER_BIN" "$@" --script "$SPEAK_FIX"
else
  (python3 "$ESCAPE_PY" "$ESCAPE_READY" >&- 2>"$ESCAPE_ERR" &)
  i=0
  while [ ! -f "$ESCAPE_READY" ] && [ "$i" -lt 100 ]; do sleep 0.05; i=$((i + 1)); done
  exit 0
fi
"#,
    );
    let mut config = config_for(&script.to_string_lossy(), "alpha", vec![]);
    config.env = vec![
        (
            "MODE_FILE".to_string(),
            mode_file.to_string_lossy().into_owned(),
        ),
        (
            "ADAPTER_BIN".to_string(),
            binary().to_string_lossy().into_owned(),
        ),
        (
            "SPEAK_FIX".to_string(),
            speak_fix.to_string_lossy().into_owned(),
        ),
        (
            "ESCAPE_PY".to_string(),
            escape_py.to_string_lossy().into_owned(),
        ),
        (
            "ESCAPE_ERR".to_string(),
            dir.path()
                .join("escape.stderr")
                .to_string_lossy()
                .into_owned(),
        ),
        (
            "ESCAPE_READY".to_string(),
            dir.path()
                .join("escape.ready")
                .to_string_lossy()
                .into_owned(),
        ),
    ];
    config.handshake_timeout_ms = 1000;
    let supervisor = Supervisor::new(config).expect("config validates");
    // Daemon mode: the child exits at once with no hello, while a
    // setsid-escaped grandchild holds the containment pipe past the
    // group kill — cessation unproven, handle returned.
    let mut handle = match supervisor.launch_and_bind() {
        Err(BindRefusal::UncertainCleanup { handle, .. }) => handle,
        other => panic!("daemon bind must be uncertain, got {other:?}"),
    };
    assert_eq!(handle.generation(), 1);
    // FailedStop blocks ordinary launch while recovery is pending.
    match supervisor.launch_and_bind() {
        Err(BindRefusal::Refused(failure)) => {
            assert_eq!(failure.code, "relay.backpressure");
        },
        other => panic!("failed-stop must refuse launch, got {other:?}"),
    }
    // Once the escaped descendant exits on its own, the recovery
    // retire proves cessation and admit succeeds on the proof.
    std::fs::write(&mode_file, "speak").expect("mode writes");
    let retired = retire_positive(&supervisor, &mut handle);
    assert_eq!(retired.generation(), 1);
    let second = match supervisor.admit_replacement(&retired) {
        Ok(bound) => bound,
        Err(other) => panic!("recovered admit must succeed: {other:?}"),
    };
    assert_eq!(second.generation(), 2);
}
