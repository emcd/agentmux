//! `agentmux-adapter-pty` — live pty wire adapter.
//!
//! Speaks the frozen agent-adapter wire on stdin/stdout (newline-delimited
//! JSON-RPC 2.0) and drives one privately-owned portable-pty child,
//! feeding its output through a libghostty-vt terminal on the
//! adapter's own threads. Submit writes the unit straight to the
//! master; look renders the terminal tail. The terminator decides the
//! evidence category: master acceptance without a trailing newline
//! reports `SubmissionUnknown`, never `Submitted`. Never raises
//! `adapter.requestChoice`: a pty shell child has no choice protocol
//! to speak, so the turn always completes on the write evidence
//! alone.
//!
//! Spawn argv mirrors the supervisor (`--target/--profile/--executable`
//! plus backend flags); `--script` is intentionally absent — this
//! adapter is live, not scripted. Diagnostics go to stderr; stdout
//! carries frames only.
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
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use agentmux::adapter::frame::TransportLoss;
use agentmux::adapter::handshake::{LimitsProposal, VersionOffer};
use agentmux::adapter::lifecycle::{Clock, StderrSink, SystemClock};
use agentmux::adapter::{AdapterConfig, run_stdio_with_backend};
use agentmux::adapter_backends::pty::PtyBackend;
use agentmux::adapter_backends::supervise;

fn usage() -> ! {
    eprintln!(
        "usage: agentmux-adapter-pty --target <session> --initial-command <cmd> [--directory <dir>] [--term-protocol <name>] [--cols <n>] [--rows <n>] [--profile generic] [--executable <path>] [--latency <type>=<ms>]... [--max-frame-bytes <n>] [--handshake-timeout-ms <n>] [--liveness-timeout-ms <n>]"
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

fn parse_dimension(value: Option<String>, fallback: u16) -> u16 {
    match value.and_then(|text| text.parse::<u16>().ok()) {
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
        eprintln!("agentmux-adapter-pty: cannot ignore SIGPIPE");
        return ExitCode::from(2);
    }
    let mut arguments = env::args().skip(1);
    let mut target: Option<String> = None;
    let mut profile = "generic".to_string();
    let mut executable = "agentmux-adapter-pty".to_string();
    let mut initial_command: Option<String> = None;
    let mut directory = ".".to_string();
    let mut term_protocol = "xterm-256color".to_string();
    let mut cols: Option<String> = None;
    let mut rows: Option<String> = None;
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
            "--term-protocol" => {
                term_protocol = arguments.next().unwrap_or_default();
            },
            "--cols" => cols = arguments.next(),
            "--rows" => rows = arguments.next(),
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
            "agentmux-adapter-pty: unsupported profile {profile:?}: this transport speaks generic only"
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
        eprintln!("agentmux-adapter-pty: {cause}");
        return ExitCode::from(2);
    }
    let loss = std::sync::Arc::new(TransportLoss::new());
    let slot: std::sync::Arc<supervise::StartupSlot<PtyBackend>> =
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
            move || match exclude_slot.backend() {
                Some(backend) => backend.sweep_exclusions(),
                None => Some(Vec::new()),
            },
        ) {
            eprintln!("agentmux-adapter-pty: {cause}");
            return ExitCode::from(2);
        }
    }
    let mut backend_obj = match PtyBackend::spawn(
        target.as_str(),
        initial_command.as_str(),
        PathBuf::from(directory).as_path(),
        term_protocol.as_str(),
        parse_dimension(cols, 120),
        parse_dimension(rows, 40),
    ) {
        Ok(backend) => backend,
        Err(cause) => {
            slot.finish();
            eprintln!("agentmux-adapter-pty: cannot spawn child: {cause}");
            let _ =
                supervise::reap_descendants(Duration::from_secs(2), &|| {
                    Some(Vec::new())
                });
            return ExitCode::from(2);
        },
    };
    backend_obj.watch_transport(std::sync::Arc::clone(&loss));
    let backend = std::sync::Arc::new(backend_obj);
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
            eprintln!("agentmux-adapter-pty: invalid live script: {error}");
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
    // writes abandon as unknown, the payload dies. Either
    // thread failing to spawn refuses startup before wire
    // traffic — a silently missing loss path is not acceptable.
    if let Err(cause) =
        supervise::watch_fd_hangup(std::sync::Arc::clone(&loss))
    {
        eprintln!("agentmux-adapter-pty: {cause}");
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
                "agentmux-adapter-pty: cannot spawn loss watcher: {cause}"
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
        eprintln!("agentmux-adapter-pty: teardown incomplete at exit");
        return ExitCode::from(2);
    }
    ExitCode::from(code as u8)
}
