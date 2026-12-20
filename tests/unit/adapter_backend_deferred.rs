//! Engine-seam control for deferred persistence: a backend whose
//! completion reports lag its acks must still get exactly one
//! marker per completed turn, causally after its ack, and dead
//! turns must retire without marking or blocking later markers.

use std::{
    collections::{HashMap, VecDeque},
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

use serde_json::{Value, json};

use agentmux::adapter::backend::{
    EffectBoundary, SnapshotPoll, SubmitMember, SubmitTurn,
};
use agentmux::adapter::choice::DiagnosticEntry;
use agentmux::adapter::handshake::{LimitsProposal, VersionOffer};
use agentmux::adapter::lifecycle::SystemClock;
use agentmux::adapter::submit::OutcomeLiteral;
use agentmux::adapter::{
    AdapterConfig, frame::TransportLoss, run_stdio_with_backend,
};

#[derive(Default)]
struct DelayedBackend {
    completed: Arc<Mutex<VecDeque<String>>>,
    dead: Arc<Mutex<VecDeque<String>>>,
}

impl EffectBoundary for DelayedBackend {
    fn submit(
        &self,
        _correlation: &str,
        _members: &[SubmitMember],
    ) -> SubmitTurn {
        SubmitTurn {
            ack: OutcomeLiteral::Submitted,
            choice: None,
        }
    }

    fn poll_snapshot(
        &self,
        _target: &str,
        _anchor_ms: u64,
        _now_ms: u64,
    ) -> SnapshotPoll {
        SnapshotPoll::Available(Vec::new())
    }

    fn persist_on_ack(&self, _correlation: &str) -> bool {
        false
    }

    fn take_completed_turns(&self) -> Vec<String> {
        self.completed
            .lock()
            .expect("completed mutex")
            .drain(..)
            .collect()
    }

    fn take_dead_turns(&self) -> Vec<String> {
        self.dead.lock().expect("dead mutex").drain(..).collect()
    }
}

struct Harness {
    writer: UnixStream,
    incoming: mpsc::Receiver<Value>,
    engine: Option<thread::JoinHandle<i32>>,
    backend: Arc<DelayedBackend>,
}

impl Harness {
    fn start() -> Self {
        let (test_end, engine_end) =
            UnixStream::pair().expect("unix stream pair");
        let engine_reader_end =
            engine_end.try_clone().expect("clone engine end");
        let test_reader_end = test_end.try_clone().expect("clone test end");
        let (tx, rx) = mpsc::channel::<Value>();
        thread::spawn(move || {
            for line in BufReader::new(test_reader_end)
                .lines()
                .map_while(Result::ok)
            {
                if let Ok(frame) = serde_json::from_str::<Value>(&line)
                    && tx.send(frame).is_err()
                {
                    break;
                }
            }
        });
        let backend = Arc::new(DelayedBackend::default());
        let engine_backend = Arc::clone(&backend);
        let script = agentmux::adapter::script::parse_script("")
            .expect("empty script parses");
        let config = AdapterConfig {
            executable: "test-engine-seam".to_string(),
            target_session: "alpha".to_string(),
            offer: VersionOffer::current(),
            proposal: LimitsProposal::negotiation_defaults(HashMap::from([(
                "default".to_string(),
                5_000_u64,
            )])),
            script,
            handshake_timeout_ms: 30_000,
            liveness_timeout_ms: 60_000,
        };
        let mut sink: Vec<DiagnosticEntry> = Vec::new();
        let engine = thread::spawn(move || {
            run_stdio_with_backend(
                &config,
                &SystemClock,
                BufReader::new(engine_reader_end),
                engine_end,
                &mut sink,
                engine_backend as Arc<dyn EffectBoundary + Send + Sync>,
                Arc::new(TransportLoss::new()),
            )
        });
        Self {
            writer: test_end,
            incoming: rx,
            engine: Some(engine),
            backend,
        }
    }

    fn send(&mut self, frame: Value) {
        let mut line = serde_json::to_string(&frame).expect("serializes");
        line.push('\n');
        self.writer.write_all(line.as_bytes()).expect("write frame");
    }

    fn next(&self, what: &str) -> Value {
        self.incoming
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| panic!("timed out awaiting {what}"))
    }

    fn next_ping_proof(&self) -> Value {
        let frame = self.next("pong");
        assert_eq!(frame["result"], json!({}));
        frame
    }

    fn bind(&mut self) {
        let hello = self.next("hello");
        assert_eq!(hello["method"], "adapter.handshakeHello");
        self.send(json!({
            "jsonrpc": "2.0",
            "id": hello["id"].clone(),
            "result": {
                "runtime_instance": "test-instance-1",
                "adapter_generation": 7,
                "selected_major": 2,
                "selected_minor": 0,
                "negotiated_limits": {
                    "max_frame_bytes": 1048576,
                    "queue_tx_bytes": 16777216,
                    "queue_rx_bytes": 16777216,
                    "max_control_pending": 32,
                    "max_events_per_second": 100,
                    "window_seconds": 1,
                    "max_submits_in_flight": 64,
                    "max_choices_in_flight": 16,
                    "max_looks_in_flight": 8,
                    "drain_wait_ms": 250,
                },
                "snapshot_b64": "",
            },
        }));
    }

    fn common() -> Value {
        json!({
            "protocol_major": 2,
            "protocol_minor": 0,
            "runtime_instance": "test-instance-1",
            "target_session": "alpha",
            "adapter_generation": 7,
        })
    }

    fn submit(&mut self, wire_id: &str, correlation: &str) {
        let mut params = Self::common();
        params["correlation_id"] = json!(correlation);
        params["members"] = json!([{
            "message_id": format!("m-{correlation}"),
            "target_session": "alpha",
            "adapter_generation": 7,
            "content_type": "default",
            "payload_b64": "aGVsbG8=",
        }]);
        self.send(json!({
            "jsonrpc": "2.0",
            "id": wire_id,
            "method": "adapter.submit",
            "params": params,
        }));
        let ack = self.next("submit ack");
        assert_eq!(ack["id"], wire_id);
        assert_eq!(ack["result"]["outcome"], "Submitted");
        assert_eq!(ack["result"]["correlation_id"], correlation);
    }

    fn ping(&mut self, wire_id: &str) {
        let mut params = Self::common();
        params["correlation_id"] = json!(format!("ping-{wire_id}"));
        self.send(json!({
            "jsonrpc": "2.0",
            "id": wire_id,
            "method": "relay.ping",
            "params": params,
        }));
        let pong = self.next_ping_proof();
        assert_eq!(pong["id"], wire_id);
    }

    fn expect_persist(&mut self, correlation: &str) {
        let frame = self.next("persistState");
        assert_eq!(frame["method"], "adapter.persistState");
        assert_eq!(frame["params"]["write_id"], correlation);
        self.send(json!({
            "jsonrpc": "2.0",
            "id": frame["id"].clone(),
            "result": {
                "correlation_id": frame["params"]["correlation_id"].clone(),
                "persisted": true,
            },
        }));
    }

    fn finish(mut self) {
        // Shut the socket down rather than dropping our end: the
        // forwarder thread holds a dup of the read end, and only a
        // shutdown delivers EOF to the engine's reader promptly.
        let _ = self.writer.shutdown(std::net::Shutdown::Both);
        if let Some(engine) = self.engine.take() {
            let code = engine.join().expect("engine thread joins");
            assert_eq!(code, 0);
        }
    }
}

/// Delayed completion reports: B acks while A's report is still
/// staged; both markers then appear once, behind their own acks.
#[test]
fn delayed_completions_mark_once_behind_their_acks() {
    let mut harness = Harness::start();
    harness.bind();
    harness.submit("11", "c-1");
    harness.submit("12", "c-2");
    // No completion reported yet: pings answer, no marker may emit.
    harness.ping("20");
    assert!(
        harness.incoming.try_recv().is_err(),
        "no frame may arrive before any completion report"
    );
    harness
        .backend
        .completed
        .lock()
        .expect("completed mutex")
        .extend(["c-1".to_string(), "c-2".to_string()]);
    harness.ping("21");
    harness.expect_persist("c-1");
    harness.expect_persist("c-2");
    harness.finish();
}

/// Dead-turn evidence retires bookkeeping: no marker for the dead
/// correlation, and later completions are not blocked behind it.
#[test]
fn dead_turn_retires_without_marker_or_stall() {
    let mut harness = Harness::start();
    harness.bind();
    harness.submit("11", "c-dead");
    harness.submit("12", "c-live");
    harness
        .backend
        .dead
        .lock()
        .expect("dead mutex")
        .push_back("c-dead".to_string());
    harness
        .backend
        .completed
        .lock()
        .expect("completed mutex")
        .push_back("c-live".to_string());
    harness.ping("20");
    harness.expect_persist("c-live");
    harness.ping("21");
    assert!(
        harness.incoming.try_recv().is_err(),
        "dead turn must never mark"
    );
    harness.finish();
}
