//! Transient (non-claiming) Hello for one-shot CLI commands.
//!
//! A persistent holder (standing in for the TUI) claims an identity with
//! an ordinary claiming Hello; a CLI one-shot for the same principal must
//! still succeed because its Hello asks for transient delivery instead of
//! registering a competing live claim. A second *claiming* Hello for the
//! held identity is still refused, proving the claim path itself is
//! unchanged and the transient flag is what removes the conflict.

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::{Value, json};
use tempfile::TempDir;

use super::super::support::process;
use super::helpers::{
    wait_for_relay_ready, write_bundle_configuration_with_options,
    write_tui_configuration,
};
use agentmux::runtime::paths::RelayRuntimePaths;

/// Parks a claiming (non-transient) connection on `principal_id`,
/// returning the holder thread plus a release channel. The handshake
/// completes synchronously before returning, so the claim is live
/// when the caller proceeds — no race with whatever dials next.
/// Dropping the sender lets the holder exit so the test can join it.
fn spawn_claim_holder(
    socket_path: &Path,
    principal_id: &str,
) -> (thread::JoinHandle<()>, mpsc::Sender<()>) {
    let mut stream =
        UnixStream::connect(socket_path).expect("connect relay socket");
    let hello = serde_json::json!({
        "frame": "hello",
        "schema_version": "1",
        "principal_id": principal_id,
        "identity_token": "socket-trust",
    });
    stream
        .write_all(format!("{hello}\n").as_bytes())
        .expect("write claiming hello");
    stream.flush().expect("flush hello");
    let mut reader =
        BufReader::new(stream.try_clone().expect("clone holder stream"));
    let mut line = String::new();
    reader.read_line(&mut line).expect("read hello ack");
    assert!(
        line.contains("hello_ack"),
        "holder hello must be acknowledged, got: {line}"
    );
    let (tx, rx) = mpsc::channel::<()>();
    let handle = thread::spawn(move || {
        let _stream = stream;
        let _ = rx.recv();
    });
    (handle, tx)
}

fn fixture() -> (TempDir, PathBuf, PathBuf, PathBuf) {
    let temporary = TempDir::new().expect("temporary");
    let config_root = temporary.path().join("config");
    let state_root = temporary.path().join("state");
    let inscriptions_root = temporary.path().join("inscriptions");
    fs::create_dir_all(&config_root).expect("create config root");
    fs::create_dir_all(&state_root).expect("create state root");
    fs::create_dir_all(&inscriptions_root).expect("create inscriptions root");
    write_bundle_configuration_with_options(
        &config_root,
        "bundlex",
        None,
        &["t"],
        Some(false),
    );
    write_tui_configuration(
        &config_root,
        None,
        Some("user"),
        &[("user", "operator", Some("Operator"))],
    );
    // The operator preset needs grants the default preset omits
    // (updown for bundle transitions, new/changed peer and credential
    // administration); the shared bundle helper does not declare them.
    fs::write(
        config_root.join("policies.toml"),
        r#"
format-version = 1
default = "default"

[[policies]]
id = "default"

[policies.controls]
list = "all"
look = "self"
send = "home"

[[policies]]
id = "operator"

[policies.controls]
choose = "home"
list = "all"
look = "all"
raww = "home"
send = "all"
updown = "all"

[policies.controls.new]
peer = "all"

[policies.controls.change]
psk = "all"
"#,
    )
    .expect("write policies with operator grants");
    (temporary, config_root, state_root, inscriptions_root)
}

fn boot_host(
    config_root: &Path,
    state_root: &Path,
    inscriptions_root: &Path,
) -> process::RelayChildGuard {
    let child = Command::new(env!("CARGO_BIN_EXE_agentmux"))
        .args([
            "host",
            "relay",
            "--no-autostart",
            "--configuration-directory",
            &config_root.to_string_lossy(),
            "--state-directory",
            &state_root.to_string_lossy(),
            "--inscriptions-directory",
            &inscriptions_root.to_string_lossy(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn agentmux host relay");
    wait_for_relay_ready(state_root, "bundlex");
    process::RelayChildGuard::new(child)
}

fn run_down(
    config_root: &Path,
    state_root: &Path,
    inscriptions_root: &Path,
) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_agentmux"))
        .args([
            "down",
            "bundlex",
            "--configuration-directory",
            &config_root.to_string_lossy(),
            "--state-directory",
            &state_root.to_string_lossy(),
            "--inscriptions-directory",
            &inscriptions_root.to_string_lossy(),
        ])
        .output()
        .expect("run agentmux down bundlex")
}

/// A CLI one-shot for a TUI-held identity succeeds: its transient Hello
/// claims nothing, so the persistent holder's live claim never conflicts.
#[test]
fn cli_one_shot_succeeds_while_tui_holds_the_claim() {
    let (_temporary, config_root, state_root, inscriptions_root) = fixture();
    let host_child = boot_host(&config_root, &state_root, &inscriptions_root);
    let relay_socket = RelayRuntimePaths::resolve(&state_root).relay_socket;
    let (holder, release) = spawn_claim_holder(&relay_socket, "user@GLOBAL");
    let output = run_down(&config_root, &state_root, &inscriptions_root);
    assert!(
        output.status.success(),
        "one-shot down must succeed under a held claim; stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    drop(release);
    holder.join().expect("join claim holder");
    drop(host_child);
}

/// A second *claiming* Hello for a held identity is still refused with a
/// named conflict: the transient bypass changes one-shots, not the claim
/// invariant itself.
#[test]
fn claiming_hello_still_conflicts_with_live_holder() {
    let (_temporary, config_root, state_root, inscriptions_root) = fixture();
    let host_child = boot_host(&config_root, &state_root, &inscriptions_root);
    let relay_socket = RelayRuntimePaths::resolve(&state_root).relay_socket;
    let (holder, release) = spawn_claim_holder(&relay_socket, "user@GLOBAL");

    let mut stream =
        UnixStream::connect(&relay_socket).expect("connect relay socket");
    let hello = serde_json::json!({
        "frame": "hello",
        "schema_version": "1",
        "principal_id": "user@GLOBAL",
        "identity_token": "socket-trust",
    });
    stream
        .write_all(format!("{hello}\n").as_bytes())
        .expect("write claiming hello");
    stream.flush().expect("flush hello");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set read timeout");
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).expect("read conflict response");
    let response: Value =
        serde_json::from_str(line.trim_end()).expect("decode response");
    assert_eq!(
        response
            .get("response")
            .and_then(|value| value.get("error"))
            .and_then(|value| value.get("code"))
            .and_then(|value| value.as_str()),
        Some("runtime_identity_claim_conflict"),
        "a claiming hello must name the conflict: {response:?}"
    );

    drop(release);
    holder.join().expect("join claim holder");
    drop(host_child);
}

/// Runs an agentmux CLI command with `--json` and returns the parsed
/// stdout payload, asserting success.
fn run_json(
    config_root: &Path,
    state_root: &Path,
    inscriptions_root: &Path,
    args: &[&str],
) -> Value {
    let mut full_args: Vec<String> =
        args.iter().map(|item| (*item).to_string()).collect();
    full_args.extend_from_slice(&[
        "--configuration-directory".to_string(),
        config_root.to_string_lossy().into_owned(),
        "--state-directory".to_string(),
        state_root.to_string_lossy().into_owned(),
        "--inscriptions-directory".to_string(),
        inscriptions_root.to_string_lossy().into_owned(),
        "--json".to_string(),
    ]);
    let output = Command::new(env!("CARGO_BIN_EXE_agentmux"))
        .args(&full_args)
        .output()
        .expect("run agentmux command");
    assert!(
        output.status.success(),
        "command {args:?} failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    serde_json::from_slice(&output.stdout).expect("decode json output")
}

/// Sends one framed JSON line and flushes.
fn write_frame(stream: &mut UnixStream, value: &Value) {
    stream
        .write_all(format!("{value}\n").as_bytes())
        .expect("write frame");
    stream.flush().expect("flush frame");
}

/// Reads one framed JSON line with a bound so a missing reply fails
/// the test instead of hanging it.
fn read_frame(reader: &mut BufReader<UnixStream>) -> Value {
    reader
        .get_mut()
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set read timeout");
    let mut line = String::new();
    reader.read_line(&mut line).expect("read frame");
    serde_json::from_str(line.trim_end()).expect("decode frame")
}

/// Reads frames until a non-event frame arrives, skipping the
/// spontaneous event frames a hello can queue behind the ack (e.g.
/// the choices snapshot for Ui sessions). Bounded so a missing reply
/// fails loudly instead of hanging.
fn read_response_skipping_events(reader: &mut BufReader<UnixStream>) -> Value {
    for _ in 0..16 {
        let value = read_frame(reader);
        match value.get("frame").and_then(|frame| frame.as_str()) {
            Some("event") => continue,
            _ => return value,
        }
    }
    panic!("no response frame arrived among event frames")
}

/// A transient connection that outlives its credential is stopped at
/// the next request: provisioning, hello, rotation, then request must
/// fail the re-verification instead of dispatching on a superseded
/// credential.
#[test]
fn transient_request_after_rotation_is_rejected() {
    let (_temporary, config_root, state_root, inscriptions_root) = fixture();
    let host_child = boot_host(&config_root, &state_root, &inscriptions_root);
    let relay_socket = RelayRuntimePaths::resolve(&state_root).relay_socket;

    let provisioned = run_json(
        &config_root,
        &state_root,
        &inscriptions_root,
        &[
            "new",
            "peer",
            "user@GLOBAL",
            "--scope",
            "all",
            "--bundle",
            "bundlex",
            "--as-session",
            "user@GLOBAL",
        ],
    );
    let psk = provisioned
        .get("psk")
        .and_then(|value| value.as_str())
        .expect("provisioning returns the raw psk")
        .to_string();

    // Hello transiently with the fresh credential, then rotate it out
    // from under the held connection.
    let mut stream =
        UnixStream::connect(&relay_socket).expect("connect relay socket");
    write_frame(
        &mut stream,
        &json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": "user@GLOBAL",
            "identity_token": psk,
            "transient": true,
        }),
    );
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let ack = read_frame(&mut reader);
    assert_eq!(
        ack.get("frame").and_then(|value| value.as_str()),
        Some("hello_ack"),
        "transient hello must be acknowledged: {ack:?}"
    );
    let rotated = run_json(
        &config_root,
        &state_root,
        &inscriptions_root,
        &[
            "change",
            "psk",
            "user@GLOBAL",
            "--bundle",
            "bundlex",
            "--as-session",
            "user@GLOBAL",
        ],
    );
    let rotated_psk = rotated
        .get("psk")
        .and_then(|value| value.as_str())
        .expect("rotation returns the raw psk");
    assert_ne!(rotated_psk, psk, "rotation must mint a new credential");

    // The held connection's next request fails closed instead of
    // dispatching on the superseded credential.
    write_frame(
        &mut stream,
        &json!({
            "frame": "request",
            "request_id": "r1",
            "namespace": "GLOBAL",
            "request": { "operation": "list" },
        }),
    );
    let response = read_frame(&mut reader);
    let code = response
        .get("response")
        .and_then(|value| value.get("error"))
        .and_then(|value| value.get("code"))
        .and_then(|value| value.as_str());
    assert_eq!(
        code,
        Some("validation_identity_binding_mismatch"),
        "rotated credential must fail re-verification: {response:?}"
    );

    // A fresh hello with the rotated credential works: the store is
    // consistent and only the stale connection was refused.
    let mut fresh =
        UnixStream::connect(&relay_socket).expect("connect relay socket");
    write_frame(
        &mut fresh,
        &json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": "user@GLOBAL",
            "identity_token": rotated_psk,
            "transient": true,
        }),
    );
    let mut fresh_reader =
        BufReader::new(fresh.try_clone().expect("clone fresh stream"));
    let fresh_ack = read_frame(&mut fresh_reader);
    assert_eq!(
        fresh_ack.get("frame").and_then(|value| value.as_str()),
        Some("hello_ack"),
        "fresh credential must be acknowledged: {fresh_ack:?}"
    );
    drop(host_child);
}

/// A transient connection that never sends a request is reaped after
/// the idle timeout instead of parking a worker forever; a claiming
/// connection under the same timeout stays open, proving the bound
/// applies to transient connections only.
#[test]
fn transient_idle_connection_is_reaped_while_claiming_persists() {
    let (_temporary, config_root, state_root, inscriptions_root) = fixture();
    let child = Command::new(env!("CARGO_BIN_EXE_agentmux"))
        .args([
            "host",
            "relay",
            "--no-autostart",
            "--configuration-directory",
            &config_root.to_string_lossy(),
            "--state-directory",
            &state_root.to_string_lossy(),
            "--inscriptions-directory",
            &inscriptions_root.to_string_lossy(),
        ])
        .env("AGENTMUX_RELAY_PRE_HELLO_IDLE_TIMEOUT_MS", "500")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn agentmux host relay");
    let host = process::RelayChildGuard::new(child);
    wait_for_relay_ready(&state_root, "bundlex");
    let relay_socket = RelayRuntimePaths::resolve(&state_root).relay_socket;

    // Transient hello, then silence: the server must close the
    // connection once the idle bound lapses.
    let mut idle = UnixStream::connect(&relay_socket).expect("connect");
    write_frame(
        &mut idle,
        &json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": "user@GLOBAL",
            "identity_token": "socket-trust",
            "transient": true,
        }),
    );
    let mut idle_reader =
        BufReader::new(idle.try_clone().expect("clone idle stream"));
    assert_eq!(
        read_frame(&mut idle_reader)
            .get("frame")
            .and_then(|value| value.as_str()),
        Some("hello_ack"),
        "transient hello is acknowledged"
    );
    idle_reader
        .get_mut()
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set read timeout");
    let mut line = String::new();
    match idle_reader.read_line(&mut line) {
        Ok(0) => {},
        Ok(_) => panic!("idle transient connection must close, got: {line}"),
        Err(source) => {
            panic!("idle transient connection must close cleanly: {source:?}")
        },
    }

    // A claiming connection under the same timeout stays parked: the
    // bound applies to transient connections, not live claims.
    let mut persistent =
        UnixStream::connect(&relay_socket).expect("connect relay socket");
    write_frame(
        &mut persistent,
        &json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": "user@GLOBAL",
            "identity_token": "socket-trust",
        }),
    );
    let mut persistent_reader =
        BufReader::new(persistent.try_clone().expect("clone stream"));
    let ack = read_frame(&mut persistent_reader);
    assert_eq!(
        ack.get("frame").and_then(|value| value.as_str()),
        Some("hello_ack"),
        "claiming hello must be acknowledged: {ack:?}"
    );
    persistent_reader
        .get_mut()
        .set_read_timeout(Some(Duration::from_secs(3)))
        .expect("set read timeout");
    // Drain spontaneous frames (the claiming hello earns its choices
    // snapshot event); the connection proves it stays parked when the
    // read then times out instead of hitting EOF.
    loop {
        let mut parked = String::new();
        match persistent_reader.read_line(&mut parked) {
            Err(source)
                if source.kind() == std::io::ErrorKind::TimedOut
                    || source.kind() == std::io::ErrorKind::WouldBlock =>
            {
                break;
            },
            Ok(0) => panic!("claiming connection must stay open"),
            Ok(_) => continue,
            Err(source) => {
                panic!("claiming connection must stay parked: {source:?}")
            },
        }
    }
    drop(host);
}

/// A transient connection serves exactly one request: a second request
/// frame is refused with validation_transient_complete and the
/// connection closes. Both requests are written back-to-back before
/// reading either response, so pipelining cannot slip a second
/// dispatch through.
#[test]
fn transient_connection_refuses_second_request() {
    let (_temporary, config_root, state_root, inscriptions_root) = fixture();
    let host_child = boot_host(&config_root, &state_root, &inscriptions_root);
    let relay_socket = RelayRuntimePaths::resolve(&state_root).relay_socket;

    let mut stream =
        UnixStream::connect(&relay_socket).expect("connect relay socket");
    write_frame(
        &mut stream,
        &json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": "user@GLOBAL",
            "identity_token": "socket-trust",
            "transient": true,
        }),
    );
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let ack = read_frame(&mut reader);
    assert_eq!(
        ack.get("frame").and_then(|value| value.as_str()),
        Some("hello_ack"),
        "transient hello must be acknowledged: {ack:?}"
    );
    // Pipeline two requests before reading: the first must succeed.
    for request_id in ["r1", "r2"] {
        write_frame(
            &mut stream,
            &json!({
                "frame": "request",
                "request_id": request_id,
                "namespace": "GLOBAL",
                "request": { "operation": "list" },
            }),
        );
    }
    let first = read_frame(&mut reader);
    assert_eq!(
        first.get("response").and_then(|value| value.get("kind")),
        Some(&serde_json::Value::String("list".to_string())),
        "first request must dispatch: {first:?}"
    );
    let second = read_frame(&mut reader);
    assert_eq!(
        second
            .get("response")
            .and_then(|value| value.get("error"))
            .and_then(|value| value.get("code"))
            .and_then(|value| value.as_str()),
        Some("validation_transient_complete"),
        "second request must be refused: {second:?}"
    );
    // The refusal closes the connection: a one-request contract leaves
    // nothing parked.
    let mut closed = String::new();
    reader
        .get_mut()
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set read timeout");
    match reader.read_line(&mut closed) {
        Ok(0) => {},
        other => panic!("connection must close after refusal: {other:?}"),
    }
    drop(host_child);
}

/// A claiming hello followed by a transient hello for the same
/// principal is refused as a duplicate: the mode change is rejected,
/// the original claim is untouched, and closing the connection
/// releases it normally — proven by a fresh claiming hello succeeding
/// afterward.
#[test]
fn claimed_then_transient_hello_is_refused_and_claim_survives() {
    let (_temporary, config_root, state_root, inscriptions_root) = fixture();
    let host_child = boot_host(&config_root, &state_root, &inscriptions_root);
    let relay_socket = RelayRuntimePaths::resolve(&state_root).relay_socket;

    let mut stream =
        UnixStream::connect(&relay_socket).expect("connect relay socket");
    write_frame(
        &mut stream,
        &json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": "user@GLOBAL",
            "identity_token": "socket-trust",
        }),
    );
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let ack = read_frame(&mut reader);
    assert_eq!(
        ack.get("frame").and_then(|value| value.as_str()),
        Some("hello_ack"),
        "claiming hello must be acknowledged: {ack:?}"
    );
    write_frame(
        &mut stream,
        &json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": "user@GLOBAL",
            "identity_token": "socket-trust",
            "transient": true,
        }),
    );
    let refused = read_response_skipping_events(&mut reader);
    assert_eq!(
        refused
            .get("response")
            .and_then(|value| value.get("error"))
            .and_then(|value| value.get("code"))
            .and_then(|value| value.as_str()),
        Some("validation_duplicate_hello"),
        "mode-changing re-hello must be refused: {refused:?}"
    );
    drop(stream);

    // The original claim was released normally on close: a fresh
    // claiming hello succeeds instead of conflicting with a leak.
    let mut fresh =
        UnixStream::connect(&relay_socket).expect("connect relay socket");
    write_frame(
        &mut fresh,
        &json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": "user@GLOBAL",
            "identity_token": "socket-trust",
        }),
    );
    let mut fresh_reader =
        BufReader::new(fresh.try_clone().expect("clone fresh stream"));
    let fresh_ack = read_frame(&mut fresh_reader);
    assert_eq!(
        fresh_ack.get("frame").and_then(|value| value.as_str()),
        Some("hello_ack"),
        "fresh claim after close must succeed: {fresh_ack:?}"
    );
    drop(host_child);
}

/// A transient hello followed by a claiming hello is refused the same
/// way: the transient registration is never promoted, and nothing is
/// retained once the connection closes.
#[test]
fn transient_then_claiming_hello_is_refused_without_retention() {
    let (_temporary, config_root, state_root, inscriptions_root) = fixture();
    let host_child = boot_host(&config_root, &state_root, &inscriptions_root);
    let relay_socket = RelayRuntimePaths::resolve(&state_root).relay_socket;

    let mut stream =
        UnixStream::connect(&relay_socket).expect("connect relay socket");
    write_frame(
        &mut stream,
        &json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": "user@GLOBAL",
            "identity_token": "socket-trust",
            "transient": true,
        }),
    );
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let ack = read_frame(&mut reader);
    assert_eq!(
        ack.get("frame").and_then(|value| value.as_str()),
        Some("hello_ack"),
        "transient hello must be acknowledged: {ack:?}"
    );
    write_frame(
        &mut stream,
        &json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": "user@GLOBAL",
            "identity_token": "socket-trust",
        }),
    );
    let refused = read_response_skipping_events(&mut reader);
    assert_eq!(
        refused
            .get("response")
            .and_then(|value| value.get("error"))
            .and_then(|value| value.get("code"))
            .and_then(|value| value.as_str()),
        Some("validation_duplicate_hello"),
        "re-hello on a transient connection must be refused: {refused:?}"
    );
    drop(stream);

    // Nothing was ever registered: a fresh claiming hello succeeds.
    let mut fresh =
        UnixStream::connect(&relay_socket).expect("connect relay socket");
    write_frame(
        &mut fresh,
        &json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": "user@GLOBAL",
            "identity_token": "socket-trust",
        }),
    );
    let mut fresh_reader =
        BufReader::new(fresh.try_clone().expect("clone fresh stream"));
    let fresh_ack = read_frame(&mut fresh_reader);
    assert_eq!(
        fresh_ack.get("frame").and_then(|value| value.as_str()),
        Some("hello_ack"),
        "fresh claim after transient close must succeed: {fresh_ack:?}"
    );
    drop(host_child);
}

/// A second claiming hello on one connection keeps the legacy
/// behavior: the live entry (the connection itself) conflicts rather
/// than reporting a duplicate hello, proving the lock-in changed
/// nothing for claiming-only flows.
#[test]
fn claiming_rehello_keeps_legacy_conflict() {
    let (_temporary, config_root, state_root, inscriptions_root) = fixture();
    let host_child = boot_host(&config_root, &state_root, &inscriptions_root);
    let relay_socket = RelayRuntimePaths::resolve(&state_root).relay_socket;

    let mut stream =
        UnixStream::connect(&relay_socket).expect("connect relay socket");
    let hello = json!({
        "frame": "hello",
        "schema_version": "1",
        "principal_id": "user@GLOBAL",
        "identity_token": "socket-trust",
    });
    write_frame(&mut stream, &hello);
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let ack = read_frame(&mut reader);
    assert_eq!(
        ack.get("frame").and_then(|value| value.as_str()),
        Some("hello_ack"),
        "first claiming hello must be acknowledged: {ack:?}"
    );
    write_frame(&mut stream, &hello);
    let second = read_response_skipping_events(&mut reader);
    assert_eq!(
        second
            .get("response")
            .and_then(|value| value.get("error"))
            .and_then(|value| value.get("code"))
            .and_then(|value| value.as_str()),
        Some("runtime_identity_claim_conflict"),
        "claiming re-hello keeps legacy conflict behavior: {second:?}"
    );
    drop(host_child);
}
