//! `agentmux-adapter-acp` — live ACP wire adapter.
//!
//! Speaks the frozen agent-adapter wire on stdin/stdout
//! (newline-delimited JSON-RPC 2.0) and drives one real ACP agent
//! child: ordered bootstrap inside the adapter, framed writes for
//! submit, replay-buffer looks, agent permissions raised as wire
//! choices. The wire carries no profile tag (re-frozen v2): this
//! binary is identified by its registration, not by hello text.
//!
//! Spawn argv mirrors the supervisor (`--target/--executable` plus
//! the mapping's agent flags): `--agent-command` names the agent
//! child (whitespace-split template, stub-swappable in tests),
//! `--agent-cwd` is its working directory, `--agent-session-id`
//! selects `session/load` over a fresh session, `--agent-env`
//! layers environment onto the child only. `--script` is
//! intentionally absent — this adapter is live, not scripted.
//! Diagnostics go to stderr; stdout carries frames only.
//!
//! Signal handling mirrors the other live adapters (see
//! `adapter_backends::supervise`): teardown kills and reaps the
//! agent child on every path, cooperative or signal-driven.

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
use agentmux::adapter_acp::agent::AgentLaunch;
use agentmux::adapter_acp::backend::AcpBackend;
use agentmux::adapter_acp::bootstrap::{
    BOOTSTRAP_REQUEST_TIMEOUT, SessionSelect,
};
use agentmux::adapter_backends::supervise;

fn usage() -> ! {
    eprintln!(
        "usage: agentmux-adapter-acp --target <session> --agent-command <template> --agent-cwd <path> [--agent-session-id <id>] [--agent-env <K=V>]... [--executable <path>] [--latency <type>=<ms>]... [--max-frame-bytes <n>] [--handshake-timeout-ms <n>] [--liveness-timeout-ms <n>] [--agent-bootstrap-timeout-ms <n>]"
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

/// Raw fd-0 reader: no `BufReader` and no `std::io::stdin()` (both
/// buffer beneath the run loop and would hide prefetched bytes from
/// loss detection), mirroring the other live binaries.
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

/// Ordered shutdown for the dedicated executable: terminate the
/// direct agent child, run the bounded descendant sweep (a helper
/// inheriting the agent's stdout holds the reader parked past the
/// direct child's death — the sweep is what unblocks it), then
/// join reader/pump through backend teardown. Library teardown
/// alone never sweeps; this sequencing is the executable's job.
fn shutdown_backend(backend: &AcpBackend) -> bool {
    let terminated = backend.terminate_child();
    let swept = supervise::reap_descendants(Duration::from_secs(2), &|| {
        backend.sweep_exclusions()
    });
    let joined = backend.teardown();
    terminated && swept && joined
}

fn main() -> ExitCode {
    // Ignore SIGPIPE so writes to a closed stdout surface as EPIPE
    // instead of killing the process (mirrors the reference binary):
    // local terminalization needs error delivery, not signal death.
    if unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) } == libc::SIG_ERR {
        eprintln!("agentmux-adapter-acp: cannot ignore SIGPIPE");
        return ExitCode::from(2);
    }
    let mut arguments = env::args().skip(1);
    let mut target: Option<String> = None;
    let mut agent_command: Option<String> = None;
    let mut agent_cwd: Option<String> = None;
    let mut agent_session_id: Option<String> = None;
    let mut agent_env: Vec<(String, String)> = Vec::new();
    let mut executable = "agentmux-adapter-acp".to_string();
    let mut max_frame_bytes = 1_048_576_u64;
    let mut handshake_timeout_ms: Option<String> = None;
    let mut liveness_timeout_ms: Option<String> = None;
    let mut bootstrap_timeout_ms: Option<String> = None;
    // The declared prompt latency covers the turn-signal wait (a
    // permission pre-empts completion and holds the ack), so the
    // default matches the backend bound; the supervisor's watchdog
    // deadline derives from this declaration plus its margin.
    let mut latency = HashMap::from([("default".to_string(), 120_000_u64)]);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--target" => target = arguments.next(),
            "--executable" => {
                executable = arguments.next().unwrap_or_default();
            },
            "--agent-command" => agent_command = arguments.next(),
            "--agent-cwd" => agent_cwd = arguments.next(),
            "--agent-session-id" => {
                agent_session_id = arguments.next();
            },
            "--agent-env" => {
                let Some(value) = arguments.next() else {
                    usage();
                };
                let Some((key, val)) = value.split_once('=') else {
                    usage();
                };
                agent_env.push((key.to_string(), val.to_string()));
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
            "--agent-bootstrap-timeout-ms" => {
                bootstrap_timeout_ms = arguments.next();
            },
            _ => usage(),
        }
    }
    let (Some(target), Some(agent_command), Some(agent_cwd)) =
        (target, agent_command, agent_cwd)
    else {
        usage()
    };
    if agent_command.trim().is_empty() {
        usage();
    }
    // Own every descendant from here on (see the tmux binary): the
    // agent child is tracked and reaped by the backend; the sweep
    // covers anything it might shed.
    if let Err(cause) = supervise::become_subreaper() {
        eprintln!("agentmux-adapter-acp: {cause}");
        return ExitCode::from(2);
    }
    let loss = std::sync::Arc::new(TransportLoss::new());
    let slot: std::sync::Arc<supervise::StartupSlot<AcpBackend>> =
        std::sync::Arc::new(supervise::StartupSlot::new());
    {
        let signal_slot = std::sync::Arc::clone(&slot);
        let exclude_slot = std::sync::Arc::clone(&slot);
        if let Err(cause) = supervise::install_signal_supervision(
            move || {
                signal_slot.request_abort();
                match signal_slot.wait_resolved() {
                    supervise::StartupWait::Backend(backend) => {
                        shutdown_backend(&backend)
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
            eprintln!("agentmux-adapter-acp: {cause}");
            return ExitCode::from(2);
        }
    }
    agent_env.extend(
        agentmux::adapter_backends::payload_environment()
            .iter()
            .cloned(),
    );
    let launch = AgentLaunch {
        command_template: agent_command,
        working_directory: PathBuf::from(agent_cwd),
        environment: agent_env,
        retry_on_text_busy: true,
    };
    let select = SessionSelect {
        configured_session_id: agent_session_id,
        hydrated_session_id: None,
    };
    let bootstrap_timeout = Duration::from_millis(parse_timeout(
        bootstrap_timeout_ms,
        BOOTSTRAP_REQUEST_TIMEOUT.as_millis() as u64,
    ));
    // Two-phase startup: custody is installed BEFORE bootstrap so a
    // fence signal arriving mid-initialize reaches the backend (and
    // through it the agent child) instead of parking on the slot.
    let backend =
        AcpBackend::spawn(target.clone(), launch, select, bootstrap_timeout);
    slot.install(std::sync::Arc::clone(&backend));
    if slot.aborted() {
        let _ = shutdown_backend(&backend);
        return ExitCode::from(2);
    }
    if let Err(error) = backend.bootstrap() {
        eprintln!(
            "agentmux-adapter-acp: agent bootstrap refused \
             [{}]: {}",
            error.code, error.reason
        );
        let _ = shutdown_backend(&backend);
        return ExitCode::from(2);
    }
    if slot.aborted() {
        let _ = shutdown_backend(&backend);
        return ExitCode::from(2);
    }
    let script_text = "";
    let script = match agentmux::adapter::script::parse_script(script_text) {
        Ok(script) => script,
        Err(error) => {
            eprintln!("agentmux-adapter-acp: invalid live script: {error}");
            return ExitCode::from(2);
        },
    };
    let config = AdapterConfig {
        executable,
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
    if let Err(cause) =
        supervise::watch_fd_hangup(std::sync::Arc::clone(&loss))
    {
        eprintln!("agentmux-adapter-acp: {cause}");
        let _ = shutdown_backend(&backend);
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
                        let _ = watcher_backend.terminate_child();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            })
        {
            eprintln!(
                "agentmux-adapter-acp: cannot spawn loss watcher: {cause}"
            );
            let _ = shutdown_backend(&backend);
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
    if !shutdown_backend(&backend) {
        eprintln!("agentmux-adapter-acp: teardown incomplete at exit");
        return ExitCode::from(2);
    }
    ExitCode::from(code as u8)
}
