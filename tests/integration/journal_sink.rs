//! Journal-sink pins (issues/relay/105): with `--journal-sink`,
//! startup-family inscriptions mirror as native journal datagrams
//! so critical outcomes survive swallowed stderr; with the sink
//! absent, the relay inscribes the unhealthy state into the
//! durable log and keeps serving (inscriptions stay
//! authoritative).

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use agentmux::relay::{RelayRequest, RelayResponse, request_relay};
use tempfile::TempDir;

use super::supervised_activation::{
    counter_runs, resolve_tmux, write_activation_config,
};
use crate::support::relay_delivery::{
    spawn_relay_with_fake_tmux_and_env_and_args, tmux_available,
};

fn wait_for_sentinel(state_root: &Path, relay_socket: &Path) {
    let sentinel = state_root.join("relay.ready");
    let deadline = Instant::now() + Duration::from_secs(25);
    while !(sentinel.exists() && relay_socket.exists()) {
        assert!(
            Instant::now() < deadline,
            "relay ready sentinel never appeared"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn journal_sink_receives_startup_inscriptions() {
    if !tmux_available() {
        return;
    }
    use std::os::unix::net::UnixDatagram;

    let temporary = TempDir::new().expect("tempdir");
    let config_root = temporary.path().join("config");
    let counter = temporary.path().join("initial-runs");
    let roots = write_activation_config(
        &config_root,
        &counter,
        env!("CARGO_BIN_EXE_agentmux-adapter-tmux"),
        "tmux",
        true,
    );
    let journal_path = temporary.path().join("journal.sock");
    let receiver =
        UnixDatagram::bind(&journal_path).expect("bind journal socket");
    receiver
        .set_read_timeout(Some(Duration::from_millis(250)))
        .expect("recv timeout sets");

    let state_root = temporary.path().join("state");
    let inscriptions_root = temporary.path().join("inscriptions");
    let relay_socket = state_root.join("relay.sock");
    let _child = spawn_relay_with_fake_tmux_and_env_and_args(
        "party",
        &roots,
        &state_root,
        &inscriptions_root,
        &resolve_tmux(),
        &[(
            "AGENTMUX_JOURNAL_SOCKET",
            journal_path.to_str().expect("utf8 socket path"),
        )],
        &["--journal-sink"],
    );
    wait_for_sentinel(&state_root, &relay_socket);
    assert!(
        counter_runs(&counter) >= 1,
        "supervised member elected at host (sink test precondition)"
    );

    // Startup-family records arrive as journal datagrams carrying
    // the same structured payload as the durable inscription.
    let deadline = Instant::now() + Duration::from_secs(25);
    let mut buffer = [0u8; 8192];
    loop {
        match receiver.recv(&mut buffer) {
            Ok(len) => {
                let datagram =
                    String::from_utf8_lossy(&buffer[..len]).into_owned();
                if datagram.contains("relay.startup.member")
                    && datagram.contains("\"target_session\":\"beta\"")
                {
                    break;
                }
            },
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                ) =>
            {
                assert!(
                    Instant::now() < deadline,
                    "no relay.startup.member datagram arrived; \
                     inscriptions tail: {}",
                    {
                        let log = fs::read_to_string(
                            inscriptions_root.join("relay.log"),
                        )
                        .unwrap_or_default();
                        log.lines()
                            .rev()
                            .take(6)
                            .collect::<Vec<_>>()
                            .join(" | ")
                    }
                );
            },
            Err(error) => panic!("journal recv failed: {error}"),
        }
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn absent_journal_sink_inscribes_unhealthy_and_keeps_serving() {
    if !tmux_available() {
        return;
    }
    let temporary = TempDir::new().expect("tempdir");
    let config_root = temporary.path().join("config");
    let counter = temporary.path().join("initial-runs");
    let roots = write_activation_config(
        &config_root,
        &counter,
        env!("CARGO_BIN_EXE_agentmux-adapter-tmux"),
        "tmux",
        true,
    );
    // No socket is bound at this path: the sink probe must fail
    // into the durable log without disturbing service.
    let missing = temporary.path().join("no-such-journal.sock");
    let state_root = temporary.path().join("state");
    let inscriptions_root = temporary.path().join("inscriptions");
    let relay_socket = state_root.join("relay.sock");
    let _child = spawn_relay_with_fake_tmux_and_env_and_args(
        "party",
        &roots,
        &state_root,
        &inscriptions_root,
        &resolve_tmux(),
        &[(
            "AGENTMUX_JOURNAL_SOCKET",
            missing.to_str().expect("utf8 socket path"),
        )],
        &["--journal-sink"],
    );
    wait_for_sentinel(&state_root, &relay_socket);

    let response = request_relay(
        &relay_socket,
        "party",
        "alpha",
        &RelayRequest::List {
            requester_session: Some("alpha".to_string()),
        },
    )
    .expect("relay keeps serving without a journal sink");
    assert!(
        matches!(response, RelayResponse::List { .. }),
        "list answers despite the absent sink: {response:?}"
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let log = fs::read_to_string(inscriptions_root.join("relay.log"))
            .unwrap_or_default();
        if log.contains("\"event\":\"relay.journal_sink.unhealthy\"") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "absent sink never inscribed unhealthy; tail: {}",
            log.lines().rev().take(6).collect::<Vec<_>>().join(" | ")
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Nonblocking pin (Tier-1 finding 1): a filled, never-draining
/// journal receiver must not gate startup. The receiver queue is
/// filled to WouldBlock before the relay spawns; host startup
/// (process-only registration emits startup-family records) must
/// still reach ready and answer list, with the dropped mirror
/// reported once as unhealthy in the durable log.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn filled_journal_receiver_never_gates_startup() {
    if !tmux_available() {
        return;
    }
    use std::os::unix::net::UnixDatagram;

    let temporary = TempDir::new().expect("tempdir");
    let config_root = temporary.path().join("config");
    let counter = temporary.path().join("initial-runs");
    let roots = write_activation_config(
        &config_root,
        &counter,
        env!("CARGO_BIN_EXE_agentmux-adapter-tmux"),
        "tmux",
        true,
    );
    let journal_path = temporary.path().join("journal.sock");
    let receiver =
        UnixDatagram::bind(&journal_path).expect("bind journal socket");
    // Fill the receiver queue until the kernel refuses more:
    // after this, any synchronous relay send would block forever
    // (nothing drains the socket during startup).
    let filler = UnixDatagram::unbound().expect("filler socket");
    filler.connect(&journal_path).expect("filler connects");
    filler.set_nonblocking(true).expect("filler nonblocking");
    let payload = vec![b'x'; 1400];
    let mut filled = 0usize;
    let mut blocked = false;
    for _ in 0..20_000 {
        match filler.send(&payload) {
            Ok(_) => filled += 1,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                ) =>
            {
                blocked = true;
                break;
            },
            Err(error) => panic!("filler send failed unexpectedly: {error}"),
        }
    }
    assert!(
        blocked,
        "receiver queue filled to WouldBlock after {filled} datagrams"
    );

    let state_root = temporary.path().join("state");
    let inscriptions_root = temporary.path().join("inscriptions");
    let relay_socket = state_root.join("relay.sock");
    let _child = spawn_relay_with_fake_tmux_and_env_and_args(
        "party",
        &roots,
        &state_root,
        &inscriptions_root,
        &resolve_tmux(),
        &[(
            "AGENTMUX_JOURNAL_SOCKET",
            journal_path.to_str().expect("utf8 socket path"),
        )],
        &["--journal-sink", "--no-autostart"],
    );
    // Startup completes despite the full receiver — the exact
    // stall the blocking send caused live.
    wait_for_sentinel(&state_root, &relay_socket);

    let response = request_relay(
        &relay_socket,
        "party",
        "alpha",
        &RelayRequest::List {
            requester_session: Some("alpha".to_string()),
        },
    )
    .expect("relay serves despite the filled journal receiver");
    assert!(
        matches!(response, RelayResponse::List { .. }),
        "list answers with a saturated journal sink: {response:?}"
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let log = fs::read_to_string(inscriptions_root.join("relay.log"))
            .unwrap_or_default();
        if log.contains("\"event\":\"relay.journal_sink.unhealthy\"") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "dropped mirror datagrams were never reported unhealthy; \
             tail: {}",
            log.lines().rev().take(6).collect::<Vec<_>>().join(" | ")
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop(receiver);
}
