use std::{
    io::{BufRead, BufReader, ErrorKind, Write},
    os::unix::net::UnixStream,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use super::super::*;

/// Opens a persistent stream connection, sends one Hello, and returns the live
/// stream, a buffered reader (with a read timeout so a missing frame fails the
/// test rather than hanging), and the first server frame. Held open so a
/// later watcher-driven eviction frame can be observed on the same connection.
pub(super) fn relay_hello_keepalive(
    state_root: &Path,
    principal_id: &str,
    identity_token: &str,
) -> (UnixStream, BufReader<UnixStream>, Value) {
    match hello_keepalive_attempt(state_root, principal_id, identity_token) {
        Ok(triple) => triple,
        Err(detail) => panic!("hello keepalive attempt: {detail}"),
    }
}

fn hello_keepalive_attempt(
    state_root: &Path,
    principal_id: &str,
    identity_token: &str,
) -> Result<(UnixStream, BufReader<UnixStream>, Value), String> {
    let socket =
        agentmux::runtime::paths::RelayRuntimePaths::resolve(state_root)
            .relay_socket;
    let mut stream = UnixStream::connect(&socket).map_err(|error| {
        format!(
            "connect relay socket: {} (os error {:?})",
            error.kind(),
            error.raw_os_error()
        )
    })?;
    let reader_stream = stream
        .try_clone()
        .map_err(|error| format!("clone relay stream: {error}"))?;
    reader_stream
        .set_read_timeout(Some(WATCHER_SIGNAL_WAIT_BUDGET))
        .map_err(|error| format!("set relay read timeout: {error}"))?;
    let hello = json!({
        "frame": "hello",
        "schema_version": "1",
        "principal_id": principal_id,
        "identity_token": identity_token,
    });
    let encoded = serde_json::to_string(&hello).expect("encode hello");
    stream
        .write_all(format!("{encoded}\n").as_bytes())
        .map_err(|error| format!("write hello: {error}"))?;
    stream
        .flush()
        .map_err(|error| format!("flush hello: {error}"))?;
    let mut reader = BufReader::new(reader_stream);
    let frame = read_next_frame(&mut reader)?;
    Ok((stream, reader, frame))
}

/// Reads the next newline-delimited frame, distinguishing EOF,
/// read timeout, and other read errors (with kind, errno, and
/// elapsed time) instead of collapsing them into one absence.
pub(super) fn read_next_frame(
    reader: &mut BufReader<UnixStream>,
) -> Result<Value, String> {
    let started = Instant::now();
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => Err(format!("EOF after {:?}", started.elapsed())),
        Ok(_) => serde_json::from_str(line.trim_end()).map_err(|error| {
            format!(
                "decode relay frame after {:?}: {error}; line={line:?}",
                started.elapsed()
            )
        }),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::WouldBlock | ErrorKind::TimedOut
            ) =>
        {
            Err(format!(
                "read timeout after {:?}: {error}",
                started.elapsed()
            ))
        },
        Err(error) => Err(format!(
            "read error {} (os error {:?}) after {:?}",
            error.kind(),
            error.raw_os_error(),
            started.elapsed()
        )),
    }
}

/// Opens Hello connections until `accept` matches, RETAINING
/// the successful connection (stream, reader, frame) for later
/// eviction observation. Dropping the successful claim and
/// immediately opening another Hello for the same identity
/// races the server's asynchronous unregister: the second
/// Hello can be refused as a duplicate while the first claim
/// is still tearing down. Retaining the accepted connection
/// eliminates that competing claim entirely.
///
/// Retry policy is narrow: only transport failures before any
/// frame arrives (connect/write/read errors while the server
/// transitions connections) retry until the deadline. Any
/// received first frame that `accept` rejects — including a
/// `runtime_identity_claim_conflict` refusal — surfaces
/// immediately with the frame verbatim, as do decode failures.
pub(super) fn poll_hello_keepalive(
    state_root: &Path,
    principal_id: &str,
    identity_token: &str,
    accept: impl Fn(&Value) -> bool,
) -> (UnixStream, BufReader<UnixStream>, Value) {
    let deadline = Instant::now() + WATCHER_SIGNAL_WAIT_BUDGET;
    loop {
        match hello_keepalive_attempt(state_root, principal_id, identity_token)
        {
            Ok(triple) => {
                if accept(&triple.2) {
                    return triple;
                }
                panic!(
                    "poll hello keepalive unexpected first frame: {}",
                    triple.2
                );
            },
            Err(detail) => {
                if detail.starts_with("decode relay frame") {
                    panic!("poll hello keepalive decode failure: {detail}");
                }
                if Instant::now() >= deadline {
                    panic!(
                        "poll hello keepalive never accepted within {:?}; \
                         last attempt: {detail}",
                        WATCHER_SIGNAL_WAIT_BUDGET
                    );
                }
            },
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Repeatedly opens a fresh Hello connection until `accept` matches the returned
/// frame or the deadline passes. Used to observe the watcher's eventual catalog
/// state (a newly loaded bundle accepting Hello, or an unloaded one rejecting).
pub(super) fn poll_hello_first_frame(
    state_root: &Path,
    principal_id: &str,
    identity_token: &str,
    accept: impl Fn(&Value) -> bool,
) -> Value {
    let deadline = Instant::now() + WATCHER_SIGNAL_WAIT_BUDGET;
    loop {
        let frame =
            relay_hello_first_frame(state_root, principal_id, identity_token);
        if accept(&frame) || Instant::now() >= deadline {
            return frame;
        }
        thread::sleep(Duration::from_millis(50));
    }
}
