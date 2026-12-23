//! Process-local structured inscription logging.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;

use super::error::RuntimeError;

static PROCESS_INSCRIPTIONS_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Resolves the relay inscription file path. One log per relay instance,
/// rooted at the inscriptions directory.
#[must_use]
pub fn relay_inscriptions_path(inscriptions_root: &Path) -> PathBuf {
    inscriptions_root.join("relay.log")
}

/// Resolves MCP inscription file path for one bundle/session process.
#[must_use]
pub fn mcp_inscriptions_path(
    inscriptions_root: &Path,
    bundle_name: &str,
    session_name: &str,
) -> PathBuf {
    inscriptions_root
        .join("bundles")
        .join(safe_segment(bundle_name))
        .join("sessions")
        .join(safe_segment(session_name))
        .join("mcp.log")
}

/// Resolves MCP inscription file path for an unassociated MCP process.
#[must_use]
pub fn mcp_unassociated_inscriptions_path(
    inscriptions_root: &Path,
) -> PathBuf {
    inscriptions_root.join("mcp").join("unassociated.log")
}

/// Configures process-local inscription sink path.
///
/// # Errors
///
/// Returns `RuntimeError` when parent directory cannot be created or when a
/// conflicting path is already configured.
pub fn configure_process_inscriptions(
    path: &Path,
) -> Result<(), RuntimeError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| {
            RuntimeError::io(format!("create {}", parent.display()), source)
        })?;
    }
    if let Some(existing) = PROCESS_INSCRIPTIONS_PATH.get() {
        if existing == path {
            return Ok(());
        }
        return Err(RuntimeError::InvalidArgument {
            argument: "--inscriptions-directory".to_string(),
            message: format!(
                "conflicting inscriptions path: {} is already configured",
                existing.display()
            ),
        });
    }
    PROCESS_INSCRIPTIONS_PATH
        .set(path.to_path_buf())
        .map_err(|_| RuntimeError::InvalidArgument {
            argument: "--inscriptions-directory".to_string(),
            message: "failed to configure inscriptions path".to_string(),
        })
}

/// Reports the configured process inscription sink, or `None` before one is set.
///
/// The counterpart to [`configure_process_inscriptions`]: the path is process-wide
/// and set once, so where inscriptions land is a property of the process rather
/// than of any caller, and nothing else can answer where a given emission went.
#[must_use]
pub fn process_inscriptions_path() -> Option<&'static Path> {
    PROCESS_INSCRIPTIONS_PATH.get().map(PathBuf::as_path)
}

/// Process-wide inscriptions path shared by in-crate tests.
///
/// The configured path is first-wins per process, so tests that each build a
/// fresh temporary path would fail configuration depending on run order. Tests
/// that need the global sink configured share this pid-scoped path instead;
/// assertions on emitted content scope to their own event names.
#[cfg(test)]
pub(crate) fn shared_test_inscriptions_path() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir()
            .join(format!("agentmux-test-inscriptions-{}", process::id()));
        fs::create_dir_all(&dir).expect("test inscriptions root");
        dir.join("relay.log")
    })
    .clone()
}

/// Emits one structured inscription line to the configured sink.
///
/// Inscriptions are authoritative: the file record always lands
/// first (when a path is configured), and startup-family events
/// (`relay.startup.*`) additionally mirror to the opt-in journal
/// sink when one is configured — the mirror exists so critical
/// startup outcomes survive environments that swallow stderr;
/// it never replaces or gates the durable record.
pub fn emit_inscription(event: &str, details: &Value) {
    let record = build_inscription_record(event, details);
    if let Some(path) = PROCESS_INSCRIPTIONS_PATH.get() {
        write_inscription_record(path, &record);
    }
    if event.starts_with("relay.startup.") {
        forward_journal(&record);
    }
}

/// Builds one structured inscription record (timestamped JSON
/// object plus trailing newline). Shared by the file sink and
/// the journal mirror so both carry identical bytes.
fn build_inscription_record(event: &str, details: &Value) -> String {
    let timestamp = time::OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string());
    let mut record = json!({
        "timestamp": timestamp,
        "pid": process::id(),
        "event": event,
        "details": details,
    })
    .to_string();
    record.push('\n');
    record
}

/// Appends one prebuilt record to `path` as a single atomic
/// write under `O_APPEND` (see [`append_inscription_record`]).
fn write_inscription_record(path: &Path, record: &str) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut file) =
        OpenOptions::new().create(true).append(true).open(path)
    {
        let _ = file.write_all(record.as_bytes());
    }
}

/// Appends one structured inscription record (timestamped JSON object plus a
/// trailing newline) to `path` as a single atomic write under `O_APPEND`.
///
/// Separated from the process-global [`emit_inscription`] sink so the append
/// behavior can be exercised directly against an explicit path; `emit_inscription`
/// delegates here with the configured path.
///
/// Inscriptions are emitted concurrently from many tasks with no shared lock,
/// relying on `O_APPEND` to append each write atomically. The record is built as a
/// single string (content plus its trailing newline) and committed with one
/// `write_all`: a `writeln!` would issue the content and the newline as two
/// separate writes, letting concurrent emitters interleave one record's content
/// with another's newline and corrupt both lines into non-JSON that downstream
/// readers drop. One write of the complete record keeps each line intact.
pub fn append_inscription_record(path: &Path, event: &str, details: &Value) {
    write_inscription_record(path, &build_inscription_record(event, details));
}

fn safe_segment(value: &str) -> String {
    let mut normalized = String::new();
    for character in value.chars() {
        if character.is_ascii_alphanumeric()
            || matches!(character, '-' | '_' | '.')
        {
            normalized.push(character);
        } else {
            normalized.push('_');
        }
    }
    if normalized.is_empty() {
        normalized.push_str("unknown");
    }
    normalized
}

/// Environment variable that enables transport-side delivery diagnostic
/// inscriptions (e.g. `delivery_prime_timeout`). Without this gate set to a
/// truthy value, [`emit_delivery_diagnostic`] is a no-op so production runs
/// do not write per-flush diagnostics by default. Originally surfaced on
/// the tmux side as `AGENTMUX_RELAY_DELIVERY_DIAGNOSTICS`; the canonical
/// name is the same string whether the caller sets it from a tmux-driven
/// or ACP-driven test (no `*_acp_*` / `*_tmux_*` split — the env var is
/// transport-neutral).
pub const DELIVERY_DIAGNOSTICS_ENVVAR: &str =
    "AGENTMUX_RELAY_DELIVERY_DIAGNOSTICS";

/// Emits one transport-side delivery diagnostic inscription line under the
/// `relay.<event>` namespace. Gated by [`DELIVERY_DIAGNOSTICS_ENVVAR`]; when
/// the env var is unset or not a truthy value, the call is a no-op. Used by
/// the Tmux and ACP transports' prime-timeout / wedge-classifier paths.
pub fn emit_delivery_diagnostic(event: &str, details: &serde_json::Value) {
    if !delivery_diagnostics_enabled() {
        return;
    }
    emit_inscription(format!("relay.{event}").as_str(), details);
}

fn delivery_diagnostics_enabled() -> bool {
    std::env::var(DELIVERY_DIAGNOSTICS_ENVVAR)
        .ok()
        .is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
}

/// Optional journal/syslog mirror for startup-family inscriptions
/// (issues/relay/105): a separate opt-in sink so critical startup
/// outcomes also land in the system journal when stderr is
/// swallowed (systemd units, containers). Inscriptions remain
/// authoritative; the mirror is best-effort with bounded,
/// reported failure — the first send failure (or a failed
/// configure probe) inscribes `relay.journal_sink.unhealthy`
/// into the durable log exactly once per failure run.
struct JournalSink {
    #[cfg(unix)]
    socket: std::os::unix::net::UnixDatagram,
}

static JOURNAL_SINK: OnceLock<Option<JournalSink>> = OnceLock::new();
static JOURNAL_SENDS: AtomicU64 = AtomicU64::new(0);
static JOURNAL_SEND_FAILURES: AtomicU64 = AtomicU64::new(0);

/// Configures the journal mirror at `socket_path` (the native
/// journald datagram socket by default). Returns whether a live
/// sink was installed. A failed probe inscribes the unhealthy
/// event into the durable log (when configured) and leaves the
/// relay unaffected: the mirror never gates startup.
pub fn configure_journal_sink(socket_path: &Path) -> bool {
    if let Some(existing) = JOURNAL_SINK.get() {
        return existing.is_some();
    }
    #[cfg(unix)]
    {
        let probe =
            // Nonblocking before installation: a synchronous send
            // to a slow or never-draining receiver would gate the
            // very startup this mirror exists to observe. WouldBlock
            // at send time is a counted, once-reported failure with
            // the datagram dropped — never a stall.
            std::os::unix::net::UnixDatagram::unbound().and_then(|socket| {
                socket.connect(socket_path)?;
                socket.set_nonblocking(true)?;
                Ok(socket)
            });
        match probe {
            Ok(socket) => {
                let _ = JOURNAL_SINK.set(Some(JournalSink { socket }));
                true
            },
            Err(cause) => {
                let _ = JOURNAL_SINK.set(None);
                emit_inscription(
                    "relay.journal_sink.unhealthy",
                    &json!({
                        "reason": format!(
                            "journal socket connect failed: {cause}"
                        ),
                        "path": socket_path.display().to_string(),
                        "send_failures": JOURNAL_SEND_FAILURES
                            .load(Ordering::Relaxed),
                    }),
                );
                false
            },
        }
    }
    #[cfg(not(unix))]
    {
        let _ = JOURNAL_SINK.set(None);
        emit_inscription(
            "relay.journal_sink.unhealthy",
            &json!({
                "reason": "journal sink is unsupported on this platform",
                "path": socket_path.display().to_string(),
                "send_failures": JOURNAL_SEND_FAILURES
                    .load(Ordering::Relaxed),
            }),
        );
        false
    }
}

/// Journal mirror send failures observed so far (sink health).
#[must_use]
pub fn journal_sink_failure_count() -> u64 {
    JOURNAL_SEND_FAILURES.load(Ordering::Relaxed)
}

/// Forwards one startup-family record to the journal sink when
/// configured. Send failures are counted and reported once into
/// the durable log; they never propagate back into emission.
fn forward_journal(record: &str) {
    #[cfg(unix)]
    {
        let Some(Some(sink)) = JOURNAL_SINK.get() else {
            return;
        };
        let datagram = format!(
            "PRIORITY=3\nSYSLOG_IDENTIFIER=agentmux\nMESSAGE={}\n",
            record.trim_end()
        );
        match sink.socket.send(datagram.as_bytes()) {
            Ok(_) => {
                JOURNAL_SENDS.fetch_add(1, Ordering::Relaxed);
            },
            Err(cause) => {
                let failures =
                    JOURNAL_SEND_FAILURES.fetch_add(1, Ordering::Relaxed) + 1;
                if failures == 1 {
                    emit_inscription(
                        "relay.journal_sink.unhealthy",
                        &json!({
                            "reason": format!(
                                "journal send failed: {cause}"
                            ),
                            "send_failures": failures,
                            "send_successes": JOURNAL_SENDS
                                .load(Ordering::Relaxed),
                        }),
                    );
                }
            },
        }
    }
    #[cfg(not(unix))]
    {
        let _ = record;
    }
}
