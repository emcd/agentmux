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
        forward_journal_datagram(
            &sink.socket,
            record,
            &JOURNAL_SENDS,
            &JOURNAL_SEND_FAILURES,
            &emit_inscription,
        );
    }
    #[cfg(not(unix))]
    {
        let _ = record;
    }
}

/// Sends one mirror datagram over `socket`, counting the outcome in
/// the given counters and reporting through `report` on the first
/// failure only. Production passes the process counters and the
/// durable inscription emitter; tests pass local counters and a
/// collector so the accounting is exercised without shared state.
#[cfg(unix)]
fn forward_journal_datagram(
    socket: &std::os::unix::net::UnixDatagram,
    record: &str,
    sends: &AtomicU64,
    failures: &AtomicU64,
    report: &dyn Fn(&str, &Value),
) {
    let datagram = format!(
        "PRIORITY=3\nSYSLOG_IDENTIFIER=agentmux\nMESSAGE={}\n",
        record.trim_end()
    );
    match socket.send(datagram.as_bytes()) {
        Ok(_) => {
            sends.fetch_add(1, Ordering::Relaxed);
        },
        Err(cause) => {
            let failures = failures.fetch_add(1, Ordering::Relaxed) + 1;
            if failures == 1 {
                report(
                    "relay.journal_sink.unhealthy",
                    &json!({
                        "reason": format!("journal send failed: {cause}"),
                        "send_failures": failures,
                        "send_successes": sends.load(Ordering::Relaxed),
                    }),
                );
            }
        },
    }
}

/// Journal-health tests: one test function by the inline-test rule.
/// The sink seam is crate-private by design, so the pin lives here.
#[cfg(all(test, unix))]
mod journal_health_tests {
    use std::io;
    use std::os::unix::net::UnixDatagram;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    use serde_json::Value;

    use super::forward_journal_datagram;

    type Reports = Arc<Mutex<Vec<(String, Value)>>>;

    fn collector() -> (Reports, impl Fn(&str, &Value)) {
        let reports: Reports = Arc::new(Mutex::new(Vec::new()));
        let captured = reports.clone();
        (reports, move |event: &str, details: &Value| {
            captured
                .lock()
                .expect("reports lock")
                .push((event.to_string(), details.clone()));
        })
    }

    fn sink_socket(path: &std::path::Path) -> UnixDatagram {
        let socket = UnixDatagram::unbound().expect("sink socket");
        socket.connect(path).expect("sink connects");
        socket.set_nonblocking(true).expect("sink nonblocking");
        socket
    }

    /// Send failures are counted per attempt and reported exactly
    /// once, on any kernel: an unconnected socket fails every send
    /// by construction, a socket filled until its own sends refuse
    /// with WouldBlock fails a same-size record against the same
    /// exhausted sender accounting, and a drained receiver sends
    /// cleanly with no report. Actual send errors are asserted at
    /// each step rather than assumed from queue state.
    #[test]
    fn first_send_failure_reports_unhealthy_once() {
        let temporary = tempfile::tempdir().expect("tempdir");
        let record = "{\"event\":\"relay.startup.member_held\"}\n";
        // Guaranteed send error: an unconnected socket has no peer.
        let unconnected = UnixDatagram::unbound().expect("unconnected socket");
        unconnected
            .set_nonblocking(true)
            .expect("unconnected nonblocking");
        assert!(
            unconnected.send(record.as_bytes()).is_err(),
            "unconnected send must fail by construction",
        );
        let sends = AtomicU64::new(0);
        let failures = AtomicU64::new(0);
        let (reports, report) = collector();
        forward_journal_datagram(
            &unconnected,
            record,
            &sends,
            &failures,
            &report,
        );
        forward_journal_datagram(
            &unconnected,
            record,
            &sends,
            &failures,
            &report,
        );
        assert_eq!(sends.load(Ordering::Relaxed), 0, "no send succeeds");
        assert_eq!(
            failures.load(Ordering::Relaxed),
            2,
            "both failures counted",
        );
        let reports = reports.lock().expect("reports lock");
        assert_eq!(reports.len(), 1, "reported exactly once: {reports:?}");
        assert_eq!(reports[0].0, "relay.journal_sink.unhealthy");
        assert_eq!(reports[0].1["send_failures"], 1);
        assert!(
            reports[0].1["reason"].as_str().is_some_and(
                |reason| reason.starts_with("journal send failed:")
            ),
            "report carries the send failure cause: {:?}",
            reports[0].1["reason"],
        );
        drop(reports);
        // Pressure control: fill from the sink socket itself until
        // its own sends refuse, then a record at least the filler
        // size cannot fit the same exhausted accounting.
        let journal_path = temporary.path().join("journal.sock");
        let _receiver =
            UnixDatagram::bind(&journal_path).expect("bind receiver");
        let socket = sink_socket(&journal_path);
        let filler = vec![b'x'; 1400];
        let mut filled = 0usize;
        loop {
            match socket.send(&filler) {
                Ok(_) => filled += 1,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    break;
                },
                Err(error) => panic!("fill send failed unexpectedly: {error}"),
            }
            assert!(filled <= 20_000, "receiver queue must saturate");
        }
        assert!(filled > 0, "fill queued at least one datagram");
        let padded = format!(
            "{{\"event\":\"relay.startup.member_held\",\"pad\":\"{}\"}}\n",
            "y".repeat(1400),
        );
        let probe = socket.send(
            format!(
                "PRIORITY=3\nSYSLOG_IDENTIFIER=agentmux\nMESSAGE={}",
                padded.trim_end(),
            )
            .as_bytes(),
        );
        assert!(
            matches!(
                probe,
                Err(ref error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    )
            ),
            "same-size record must fail against the exhausted sender: {probe:?}",
        );
        let sends = AtomicU64::new(0);
        let failures = AtomicU64::new(0);
        let (reports, report) = collector();
        forward_journal_datagram(&socket, &padded, &sends, &failures, &report);
        assert_eq!(sends.load(Ordering::Relaxed), 0, "no send succeeds");
        assert_eq!(
            failures.load(Ordering::Relaxed),
            1,
            "pressure failure counted",
        );
        assert_eq!(
            reports.lock().expect("reports lock").len(),
            1,
            "pressure failure reported once",
        );
        // Success control: a drained receiver sends cleanly.
        let drained_path = temporary.path().join("drained.sock");
        let _drained_receiver =
            UnixDatagram::bind(&drained_path).expect("bind drained receiver");
        let drained_socket = sink_socket(&drained_path);
        let sends = AtomicU64::new(0);
        let failures = AtomicU64::new(0);
        let (control_reports, control_report) = collector();
        forward_journal_datagram(
            &drained_socket,
            record,
            &sends,
            &failures,
            &control_report,
        );
        assert_eq!(sends.load(Ordering::Relaxed), 1, "control send succeeds");
        assert_eq!(failures.load(Ordering::Relaxed), 0, "no failure counted");
        assert!(
            control_reports.lock().expect("reports lock").is_empty(),
            "success reports nothing",
        );
    }
}
