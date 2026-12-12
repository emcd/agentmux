//! `agentmux-adapter-tmux` — live tmux wire adapter.
//!
//! Speaks the frozen agent-adapter wire on stdin/stdout (newline-delimited
//! JSON-RPC 2.0) and drives one privately-owned tmux server hosting the
//! bound target's session. Submit pastes the unit through the pane;
//! look captures the pane; the terminator decides the evidence
//! category exactly like the in-process tmux transport. Never raises
//! `adapter.requestChoice`: a tmux child has no choice protocol to
//! speak, so the turn always completes on the write evidence alone.
//!
//! Spawn argv mirrors the supervisor (`--target/--profile/--executable`
//! plus backend flags); `--script` is intentionally absent — this
//! adapter is live, not scripted. `--directory` is canonicalized to
//! an absolute session directory; `--initial-command` passes through
//! verbatim, so a relative script path resolves against that
//! directory. There is no explicit socket path: the backend
//! allocates a private 0700 directory and owns everything inside
//! it. Diagnostics go to stderr; stdout carries frames only.
//!
//! Signal handling: the adapter installs orderly SIGTERM/SIGINT
//! teardown at startup (see `adapter_backends::supervise` for the
//! exact cessation-evidence scope and its accepted residual). The
//! supervisor's fence signal runs the backend kill tree plus a
//! bounded stray sweep; setup failures refuse startup before any
//! wire traffic, and an incomplete sweep is diagnosed on stderr
//! with a refusal exit code.

use std::collections::HashMap;
use std::env;
use std::io::BufWriter;
use std::process::ExitCode;
use std::time::Duration;

use agentmux::adapter::frame::TransportLoss;
use agentmux::adapter::handshake::{LimitsProposal, VersionOffer};
use agentmux::adapter::lifecycle::{Clock, StderrSink, SystemClock};
use agentmux::adapter::{AdapterConfig, run_stdio_with_backend};
use agentmux::adapter_backends::supervise;
use agentmux::adapter_backends::tmux::TmuxBackend;

fn usage() -> ! {
    eprintln!(
        "usage: agentmux-adapter-tmux --target <session> --initial-command <cmd> [--directory <dir>] [--profile generic] [--executable <path>] [--latency <type>=<ms>]... [--max-frame-bytes <n>] [--handshake-timeout-ms <n>] [--liveness-timeout-ms <n>]"
    );
    std::process::exit(2);
}

fn parse_latency(
    declarations: &mut HashMap<String, u64>,
    argument: &str,
) -> bool {
    let Some((content_type, millis)) = argument.split_once('=') else {
        return false;
    };
    let Ok(millis) = millis.parse::<u64>() else {
        return false;
    };
    if millis == 0 {
        return false;
    }
    declarations.insert(content_type.to_string(), millis);
    true
}

fn parse_timeout(value: Option<String>, fallback: u64) -> u64 {
    match value.and_then(|text| text.parse::<u64>().ok()) {
        Some(0) | None => fallback,
        Some(bound) => bound,
    }
}

struct StdinRaw;

#[cfg(unix)]
impl StdinRaw {
    fn new() -> Self {
        Self
    }
}

#[cfg(unix)]
impl std::io::Read for StdinRaw {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let taken = unsafe {
                libc::read(
                    0,
                    buf.as_mut_ptr().cast::<libc::c_void>(),
                    buf.len(),
                )
            };
            if taken < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            return Ok(taken as usize);
        }
    }
}

fn main() -> ExitCode {
    if unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) } == libc::SIG_ERR {
        eprintln!("agentmux-adapter-tmux: cannot ignore SIGPIPE");
        return ExitCode::from(2);
    }
    let mut arguments = env::args().skip(1);
    let mut target: Option<String> = None;
    let mut profile = "generic".to_string();
    let mut executable = "agentmux-adapter-tmux".to_string();
    let mut initial_command: Option<String> = None;
    let mut directory = ".".to_string();
    let mut max_frame_bytes = 1_048_576_u64;
    let mut handshake_timeout_ms: Option<String> = None;
    let mut liveness_timeout_ms: Option<String> = None;
    let mut latency = HashMap::from([("default".to_string(), 5_000_u64)]);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--target" => target = arguments.next(),
            "--profile" => {
                profile = arguments.next().unwrap_or_default();
            },
            "--executable" => {
                executable = arguments.next().unwrap_or_default();
            },
            "--initial-command" => initial_command = arguments.next(),
            "--directory" => {
                directory = arguments.next().unwrap_or_default();
            },
            "--latency" => {
                let Some(value) = arguments.next() else {
                    usage();
                };
                if !parse_latency(&mut latency, &value) {
                    usage();
                }
            },
            "--max-frame-bytes" => {
                let Some(value) = arguments.next() else {
                    usage();
                };
                match value.parse::<u64>() {
                    Ok(bound) if (4096..=67_108_864).contains(&bound) => {
                        max_frame_bytes = bound;
                    },
                    _ => usage(),
                }
            },
            "--handshake-timeout-ms" => {
                handshake_timeout_ms = arguments.next();
            },
            "--liveness-timeout-ms" => {
                liveness_timeout_ms = arguments.next();
            },
            _ => usage(),
        }
    }
    let (Some(target), Some(initial_command)) = (target, initial_command)
    else {
        usage()
    };
    if profile != "generic" {
        eprintln!(
            "agentmux-adapter-tmux: unsupported profile {profile:?}: this transport speaks generic only"
        );
        return ExitCode::from(2);
    }
    // Own every descendant from here on: orphaned grandchildren
    // reparent to this adapter instead of init, keeping the fence
    // set observable until reaped. Supervision is armed BEFORE
    // any payload spawns, through a startup slot: a catchable
    // fence during setup aborts the handoff window instead of
    // bypassing cleanup, and the backend installs into the slot
    // the moment construction completes.
    if let Err(cause) = supervise::become_subreaper() {
        eprintln!("agentmux-adapter-tmux: {cause}");
        return ExitCode::from(2);
    }
    let loss = std::sync::Arc::new(TransportLoss::new());
    let slot: std::sync::Arc<supervise::StartupSlot<TmuxBackend>> =
        std::sync::Arc::new(supervise::StartupSlot::new());
    {
        let signal_slot = std::sync::Arc::clone(&slot);
        let exclude_slot = std::sync::Arc::clone(&slot);
        if let Err(cause) = supervise::install_signal_supervision(
            move || {
                signal_slot.request_abort();
                // Wait for the handoff to RESOLVE: a lapsed wait
                // is still spawn-owned (Pending), and the worker
                // must never sweep under unresolved ownership.
                match signal_slot.wait_resolved() {
                    supervise::StartupWait::Backend(backend) => {
                        backend.teardown()
                    },
                    supervise::StartupWait::FinishedEmpty => true,
                    supervise::StartupWait::Pending => {
                        unreachable!("wait_resolved never returns Pending")
                    },
                }
            },
            // Consulted only after the shutdown closure above
            // returns, which is only post-resolution — an absent
            // backend there means finished-empty, safe to sweep.
            move || match exclude_slot.backend() {
                Some(backend) => backend.sweep_exclusions(),
                None => Some(Vec::new()),
            },
        ) {
            eprintln!("agentmux-adapter-tmux: {cause}");
            return ExitCode::from(2);
        }
    }
    let backend = std::sync::Arc::new(
        match TmuxBackend::spawn(
            target.as_str(),
            directory.as_str(),
            initial_command.as_str(),
        ) {
            Ok(backend) => backend,
            Err(cause) => {
                slot.finish();
                eprintln!("agentmux-adapter-tmux: cannot spawn pane: {cause}");
                let _ = supervise::reap_descendants(
                    Duration::from_secs(2),
                    &|| Some(Vec::new()),
                );
                return ExitCode::from(2);
            },
        },
    );
    slot.install(std::sync::Arc::clone(&backend));
    // Abort consumer: a fence that landed during spawn must not
    // enter the wire loop. Tear down here (idempotent against
    // the signal worker's own teardown) and refuse startup.
    if slot.aborted() {
        let _ = backend.teardown();
        let _ = supervise::reap_descendants(Duration::from_secs(2), &|| {
            backend.sweep_exclusions()
        });
        return ExitCode::from(2);
    }
    // No scripted turns, choices, snapshots, or lifecycle events:
    // the backend is live, and the supervisor's bind ping consumes
    // exactly the next frame after the hello result — any
    // post-handshake pre-pong frame would fail the bind. Lifecycle
    // failure signals still flow when they occur; only the spawn
    // announcement is omitted, and the bind itself is the liveness
    // proof the ping round trip establishes.
    let script_text = "";
    let script = match agentmux::adapter::script::parse_script(script_text) {
        Ok(script) => script,
        Err(error) => {
            eprintln!("agentmux-adapter-tmux: invalid live script: {error}");
            return ExitCode::from(2);
        },
    };
    let config = AdapterConfig {
        executable,
        profile,
        target_session: target,
        offer: VersionOffer::current(),
        proposal: LimitsProposal {
            max_frame_bytes,
            ..LimitsProposal::negotiation_defaults(latency)
        },
        script,
        handshake_timeout_ms: parse_timeout(handshake_timeout_ms, 30_000),
        liveness_timeout_ms: parse_timeout(liveness_timeout_ms, 60_000),
    };
    #[cfg(unix)]
    let reader = StdinRaw::new();
    #[cfg(not(unix))]
    let reader = std::io::stdin();
    let writer = BufWriter::new(std::io::stdout());
    let mut sink = StderrSink;
    // Loss detection, independent of dispatch progress: a
    // hangup observer marks stdin hangup on the transport fd
    // directly (the reader can be parked on its handoff), and a
    // watcher drives backend teardown on loss or admitted-frame
    // silence past the liveness bound. Admission closes, parked
    // effects abandon, the payload dies. Either thread failing
    // to spawn refuses startup before wire traffic — a silently
    // missing loss path is not acceptable.
    if let Err(cause) =
        supervise::watch_fd_hangup(std::sync::Arc::clone(&loss))
    {
        eprintln!("agentmux-adapter-tmux: {cause}");
        let _ = backend.teardown();
        let _ = supervise::reap_descendants(Duration::from_secs(2), &|| {
            backend.sweep_exclusions()
        });
        return ExitCode::from(2);
    }
    {
        let watcher_backend = std::sync::Arc::clone(&backend);
        let watcher_loss = std::sync::Arc::clone(&loss);
        let liveness_timeout_ms = config.liveness_timeout_ms;
        if let Err(cause) = std::thread::Builder::new()
            .name("adapter-loss-watcher".to_string())
            .spawn(move || {
                loop {
                    let now_ms = SystemClock.now_ms();
                    if watcher_loss.lost()
                        || watcher_loss.stale(now_ms, liveness_timeout_ms)
                    {
                        let _ = watcher_backend.teardown();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            })
        {
            eprintln!(
                "agentmux-adapter-tmux: cannot spawn loss watcher: {cause}"
            );
            let _ = backend.teardown();
            let _ =
                supervise::reap_descendants(Duration::from_secs(2), &|| {
                    backend.sweep_exclusions()
                });
            return ExitCode::from(2);
        }
    }
    let code = run_stdio_with_backend(
        &config,
        &SystemClock,
        reader,
        writer,
        &mut sink,
        std::sync::Arc::clone(&backend)
            as std::sync::Arc<
                dyn agentmux::adapter::backend::EffectBoundary + Send + Sync,
            >,
        loss,
    );
    let direct_complete = backend.teardown();
    let swept = supervise::reap_descendants(
        std::time::Duration::from_secs(2),
        &|| backend.sweep_exclusions(),
    );
    if !direct_complete || !swept {
        eprintln!("agentmux-adapter-tmux: teardown incomplete at exit");
        return ExitCode::from(2);
    }
    ExitCode::from(code as u8)
}
