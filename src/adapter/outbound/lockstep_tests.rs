use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::super::handshake::{LimitsProposal, VersionOffer};
use super::super::lifecycle::ManualClock;
use super::super::script::parse_script;
use super::super::writer::spawn_writer;
use super::super::{Adapter, AdapterConfig};
use serde_json::json;

fn test_config() -> AdapterConfig {
    let mut latency = HashMap::from([("default".to_string(), 5_000_u64)]);
    latency.insert("text".to_string(), 5_000);
    AdapterConfig {
        executable: "agentmux-adapter".to_string(),
        target_session: "seat-1".to_string(),
        offer: VersionOffer {
            major: 2,
            min_minor: 0,
            max_minor: 1,
        },
        proposal: LimitsProposal {
            max_frame_bytes: 65_536,
            queue_tx_bytes: 16_777_216,
            queue_rx_bytes: 16_777_216,
            max_control_pending: 32,
            max_events_per_second: 100,
            window_seconds: 1,
            max_submits_in_flight: 64,
            max_choices_in_flight: 16,
            max_looks_in_flight: 8,
            drain_wait_ms: 250,
            latency_declarations: latency,
        },
        script: parse_script("").expect("empty script parses"),
        handshake_timeout_ms: 30_000,
        liveness_timeout_ms: 60_000,
    }
}

/// A fixed 30ms transport write.
struct SlowWriter {
    out: Arc<Mutex<Vec<u8>>>,
}

impl Write for SlowWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        std::thread::sleep(Duration::from_millis(30));
        self.out.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// In lockstep replay, a direct enqueue returns only after its
/// frame is on the wire: with a 30ms transport, `write_value`
/// takes at least 25ms and the outbox is empty on return. The
/// bound is one-sided on purpose — scheduling can only add
/// latency, never remove the quiesced write.
#[test]
fn lockstep_enqueue_waits_for_completion() {
    let config = test_config();
    let clock = ManualClock::new(1_000);
    let (event_tx, event_rx) = std::sync::mpsc::channel();
    let queues = spawn_writer(
        SlowWriter {
            out: Arc::new(Mutex::new(Vec::new())),
        },
        event_tx,
    );
    let mut sink = Vec::new();
    let mut adapter =
        Adapter::new(&config, &clock, queues, event_rx, &mut sink);
    adapter.lockstep_replay = true;
    let start = Instant::now();
    adapter
        .write_value(&json!({"jsonrpc": "2.0", "id": "1"}))
        .expect(" admitted");
    assert!(
        start.elapsed() >= Duration::from_millis(25),
        "quiesce waits out the write"
    );
    assert!(
        adapter.outbox.is_empty(),
        "completion is accounted before return"
    );
}
