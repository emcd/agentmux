use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use super::super::handshake::{LimitsProposal, VersionOffer};
use super::super::lifecycle::ManualClock;
use super::super::script::parse_script;
use super::super::writer::{spawn_writer, spawn_writer_with_hook};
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

/// Counting gate: each write consumes one permit, then parks
/// until the test adds more. Lets the test stage exact channel
/// occupancy — parked mid-write with N queued behind — before
/// releasing the writer a step at a time.
struct GateWriter {
    permits: Arc<(Mutex<usize>, Condvar)>,
    entered: Arc<AtomicUsize>,
    out: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl std::io::Write for GateWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.entered.fetch_add(1, Ordering::Release);
        let (lock, cvar) = &*self.permits;
        let mut open = lock.lock().unwrap();
        while *open == 0 {
            open = cvar.wait(open).unwrap();
        }
        *open -= 1;
        self.out.lock().unwrap().push(bytes.to_vec());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn open_gate(gate: &Arc<(Mutex<usize>, Condvar)>, permits: usize) {
    let (lock, cvar) = &**gate;
    *lock.lock().unwrap() += permits;
    cvar.notify_all();
}

fn wait_for(entered: &Arc<AtomicUsize>, count: usize, what: &str) {
    let start = std::time::Instant::now();
    while entered.load(Ordering::Acquire) < count {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{what} must start"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A new enqueue appends behind a nonempty same-lane deferred
/// backlog even when the channel momentarily has room: D0 is
/// held in the write, D1..D16 fill the sixteen-deep channel,
/// D17 defers, D1 completes and frees one slot, and only then
/// D18 arrives — it must queue behind D17, not jump it.
/// Skipping the backlog on a transiently free slot would emit
/// [..., D16, D18, D17].
#[test]
fn deferred_lane_keeps_fifo_across_free_slots() {
    let config = test_config();
    let clock = ManualClock::new(1_000);
    let (event_tx, event_rx) = std::sync::mpsc::channel();
    let gate = Arc::new((Mutex::new(0_usize), Condvar::new()));
    let entered = Arc::new(AtomicUsize::new(0));
    let out = Arc::new(Mutex::new(Vec::new()));
    let mut sink: Vec<super::super::choice::DiagnosticEntry> = Vec::new();
    let mut adapter = Adapter::new(
        &config,
        &clock,
        spawn_writer(
            GateWriter {
                permits: gate.clone(),
                entered: entered.clone(),
                out: out.clone(),
            },
            event_tx,
        ),
        event_rx,
        &mut sink,
    );
    let send = |adapter: &mut Adapter<'_>, n: u32| {
        let frame = format!("D{n}").into_bytes();
        adapter
            .enqueue(super::super::writer::Lane::Data, frame)
            .expect("admitted");
        // The run loop notifies on every successful enqueue.
        if let Some(queues) = &adapter.queues {
            queues.notify();
        }
    };
    send(&mut adapter, 0);
    wait_for(&entered, 1, "D0 write");
    for n in 1..=16 {
        send(&mut adapter, n);
    }
    // Channel full (16 queued behind the held D0); this one
    // must wait its turn in the deferred queue.
    send(&mut adapter, 17);
    assert_eq!(adapter.deferred_data.len(), 1);
    // Free exactly one slot by completing D0 and starting D1.
    // Each frame costs two writes (payload plus newline), so the
    // third write start is D1's payload: D1 is taken and parked,
    // and the channel holds exactly fifteen behind it.
    open_gate(&gate, 2);
    wait_for(&entered, 3, "D1 write");
    // A fresh enqueue now sees room in the channel but a
    // nonempty backlog: it must append behind D17.
    send(&mut adapter, 18);
    assert_eq!(adapter.deferred_data.len(), 2);
    open_gate(&gate, 100);
    // Drain completions until all nineteen frames land; the
    // writer is live, so a stall here means lost wakeups, not
    // backpressure. Each turn flushes the deferred backlog
    // first, exactly like the run loop does.
    let start = std::time::Instant::now();
    let frames: Vec<Vec<u8>> = loop {
        adapter.flush_deferred();
        adapter.drain_writer_events();
        let payloads = out.lock().unwrap();
        let frames: Vec<Vec<u8>> = payloads
            .iter()
            .filter(|chunk| chunk.as_slice() != b"\n")
            .cloned()
            .collect();
        if frames.len() >= 19 {
            break frames;
        }
        drop(payloads);
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "writer must drain everything"
        );
        std::thread::sleep(Duration::from_millis(1));
    };
    drop(adapter);
    let expected: Vec<Vec<u8>> =
        (0..=18).map(|n| format!("D{n}").into_bytes()).collect();
    assert_eq!(frames, expected, "deferred D17 precedes D18");
    saturation_dispatch_phase();
}

/// Saturation split phase: drives the actual dispatcher (look
/// and ping routing) against a writer parked on the first
/// control write (ping 1, ahead of every look id so inbound
/// wire ids stay monotonic), establishing overflow
/// deterministically — sixteen look replies fill the data
/// channel, the seventeenth (id 36) defers, and ping 40 still
/// enqueues on the control lane — before any shutdown is
/// invoked. Shutdown
/// then records the deferred drop, and opening the gate shows
/// the captured wire: ping results served, sixteen looks
/// drained, id 36 absent. Wall-clock watchdog behaviour is
/// covered separately; no elapsed time decides anything here.
fn saturation_dispatch_phase() {
    use serde_json::Value;

    use super::super::EXIT_REFUSAL;
    use super::super::binding::Binding;

    /// Panic-safe gate release: a failed establishment assert
    /// must not strand the parked writer thread.
    struct ReleaseOnDrop(Arc<(Mutex<usize>, Condvar)>);

    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            open_gate(&self.0, 1_000);
        }
    }

    let mut config = test_config();
    config.script = parse_script(
            "[[snapshots]]\ntarget = \"seat-1\"\n\n[[snapshots.entries]]\nkind = \"text\"\nseq = 1\ntext = \"x\"\n",
        )
        .expect("snapshot script parses");
    let clock = ManualClock::new(1_000);
    let (event_tx, event_rx) = std::sync::mpsc::channel();
    let gate = Arc::new((Mutex::new(0_usize), Condvar::new()));
    let entered = Arc::new(AtomicUsize::new(0));
    let out = Arc::new(Mutex::new(Vec::new()));
    let mut sink: Vec<super::super::choice::DiagnosticEntry> = Vec::new();
    let mut adapter = Adapter::new(
        &config,
        &clock,
        spawn_writer(
            GateWriter {
                permits: gate.clone(),
                entered: entered.clone(),
                out: out.clone(),
            },
            event_tx,
        ),
        event_rx,
        &mut sink,
    );
    adapter.binding = Some(Binding {
        runtime_instance: "rt-9".to_string(),
        target_session: "seat-1".to_string(),
        adapter_generation: 3,
    });
    adapter.selected_major = 2;
    adapter.selected_minor = 1;
    let _release = ReleaseOnDrop(gate.clone());
    let dispatch_frame = |adapter: &mut Adapter<'_>, frame: &Value| {
        let bytes = serde_json::to_vec(frame).expect("frame serializes");
        let code = adapter.dispatch(&bytes);
        assert!(code.is_none(), "frame must not end the session: {code:?}",);
        adapter.flush_deferred();
        adapter.drain_writer_events();
    };
    let binding_params = json!({
        "protocol_major": 2,
        "protocol_minor": 1,
        "runtime_instance": "rt-9",
        "target_session": "seat-1",
        "adapter_generation": 3,
    });
    let ping = |id: &str| {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "relay.ping",
            "params": binding_params.clone(),
        })
    };
    let look = |n: u32| {
        let mut params = binding_params.clone();
        let object = params.as_object_mut().expect("params object");
        object.insert(
            "correlation_id".to_string(),
            Value::String(format!("look-{n}")),
        );
        object.insert(
            "look_handle_id".to_string(),
            Value::String(format!("h-{n}")),
        );
        object.insert("prime_timeout_ms".to_string(), json!(0));
        json!({
            "jsonrpc": "2.0",
            "id": n.to_string(),
            "method": "relay.look",
            "params": params,
        })
    };
    dispatch_frame(&mut adapter, &ping("1"));
    wait_for(&entered, 1, "ping1 write");
    for n in 20..=36 {
        dispatch_frame(&mut adapter, &look(n));
    }
    assert_eq!(
        adapter.deferred_data.len(),
        1,
        "seventeenth look reply defers behind the full channel",
    );
    let deferred: Value = serde_json::from_slice(
        adapter.deferred_data.front().expect("deferred head"),
    )
    .expect("deferred reply parses");
    assert_eq!(
        deferred.get("id"),
        Some(&Value::String("36".to_string())),
        "the deferred reply is look 36: {deferred}",
    );
    assert!(
        deferred.get("result").is_some(),
        "deferred look 36 reply is a successful result: {deferred}",
    );
    dispatch_frame(&mut adapter, &ping("40"));
    assert!(
        adapter.deferred_ctrl.is_empty(),
        "ping40 enqueues on the control lane during saturation",
    );
    let code = adapter.shutdown_writer(EXIT_REFUSAL);
    assert_eq!(code, EXIT_REFUSAL);
    drop(adapter);
    assert!(
        sink.iter().any(|entry| entry.code == "deferred_unwritten"),
        "shutdown records the deferred drop: {:?}",
        sink.iter()
            .map(|entry| entry.code.as_str())
            .collect::<Vec<_>>(),
    );
    open_gate(&gate, 1_000);
    let start = std::time::Instant::now();
    let frames: Vec<Value> = loop {
        let payloads = out.lock().unwrap();
        let frames: Vec<Value> = payloads
            .iter()
            .filter(|chunk| chunk.as_slice() != b"\n")
            .map(|chunk| serde_json::from_slice(chunk).expect("frame parses"))
            .collect();
        if frames.len() >= 18 {
            break frames;
        }
        drop(payloads);
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "writer must drain buffered frames after gate opens",
        );
        std::thread::sleep(Duration::from_millis(1));
    };
    let id_of = |frame: &Value| {
        frame
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let result_of = |id: &str| {
        frames
            .iter()
            .find(|frame| id_of(frame) == id)
            .and_then(|frame| frame.get("result"))
            .cloned()
    };
    assert_eq!(result_of("1"), Some(json!({})), "parked ping1 served");
    assert_eq!(result_of("40"), Some(json!({})), "ping40 served");
    for n in 20..=35 {
        assert!(
            result_of(&n.to_string()).is_some(),
            "look {n} drained on the wire",
        );
    }
    assert!(
        result_of("36").is_none(),
        "deferred look 36 dropped at shutdown, never on the wire",
    );
}

/// Deferred control stays ahead of already-queued data: the
/// control allowance (32) exceeds the sixteen-deep channel, so
/// twenty admitted controls leave a genuine four-frame deferred
/// tail while data is already held and queued. The writer drains
/// every channel-visible frame between run-loop turns, then must
/// park its held data until the deferred tail flushes — ready
/// control includes admitted-but-unflushed control. Removing only
/// the deferred-visibility guard emits D1 ahead of C17..C20 and
/// fails the order assertion (eighteen payloads instead of
/// seventeen at the park point, D1 before the tail at the end).
#[test]
fn deferred_control_tail_precedes_held_data() {
    let config = test_config();
    let clock = ManualClock::new(1_000);
    let (event_tx, event_rx) = std::sync::mpsc::channel();
    let gate = Arc::new((Mutex::new(0_usize), Condvar::new()));
    let entered = Arc::new(AtomicUsize::new(0));
    let out = Arc::new(Mutex::new(Vec::new()));
    let mut sink: Vec<super::super::choice::DiagnosticEntry> = Vec::new();
    let mut adapter = Adapter::new(
        &config,
        &clock,
        spawn_writer(
            GateWriter {
                permits: gate.clone(),
                entered: entered.clone(),
                out: out.clone(),
            },
            event_tx,
        ),
        event_rx,
        &mut sink,
    );
    let data_frame = |n: u32| json!({"data": n});
    let ctrl_frame = |n: u32| json!({"control": n});
    adapter.write_value(&data_frame(0)).expect("D0 admitted");
    wait_for(&entered, 1, "D0 write");
    for n in 1..=4 {
        adapter.write_value(&data_frame(n)).expect("data queues");
    }
    for n in 1..=16 {
        adapter
            .write_control(&ctrl_frame(n))
            .expect("control queues");
    }
    // Allowance 32 admits all twenty controls; the sixteen-deep
    // channel holds the first sixteen, so the last four wait in
    // the deferred queue: a genuine tail, not a cap refusal.
    for n in 17..=20 {
        adapter
            .write_control(&ctrl_frame(n))
            .expect("tail admitted");
    }
    assert_eq!(adapter.deferred_ctrl.len(), 4, "four controls defer");
    assert_eq!(
        adapter
            .queues
            .as_ref()
            .expect("writer live")
            .deferred_ctrl
            .load(Ordering::Acquire),
        4,
        "the writer sees the deferred tail"
    );
    // Drain the writer between run-loop turns without flushing:
    // every channel-visible frame (D0 plus C1..C16) can complete,
    // but the held data must wait for the deferred tail.
    open_gate(&gate, 100);
    let start = std::time::Instant::now();
    loop {
        let payloads = out.lock().unwrap();
        let count = payloads
            .iter()
            .filter(|chunk| chunk.as_slice() != b"\n")
            .count();
        if count >= 17 {
            break;
        }
        drop(payloads);
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "writer must drain the visible lanes"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    // Settle: a writer blind to the deferred tail would take and
    // emit D1 now (permits are open); the guarded writer parks.
    let parked = entered.load(Ordering::Acquire);
    let settle = std::time::Instant::now();
    while settle.elapsed() < Duration::from_millis(300) {
        assert_eq!(
            entered.load(Ordering::Acquire),
            parked,
            "held data waits for the deferred tail"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let payloads = out.lock().unwrap();
    let frames: Vec<Vec<u8>> = payloads
        .iter()
        .filter(|chunk| chunk.as_slice() != b"\n")
        .cloned()
        .collect();
    drop(payloads);
    assert_eq!(frames.len(), 17, "no data jumps the deferred tail");
    // Run-loop turns from here: each turn flushes deferred
    // control first, exactly like the live loop.
    let start = std::time::Instant::now();
    let frames: Vec<Vec<u8>> = loop {
        adapter.flush_deferred();
        adapter.drain_writer_events();
        let payloads = out.lock().unwrap();
        let frames: Vec<Vec<u8>> = payloads
            .iter()
            .filter(|chunk| chunk.as_slice() != b"\n")
            .cloned()
            .collect();
        if frames.len() >= 25 {
            break frames;
        }
        drop(payloads);
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "writer must drain everything"
        );
        std::thread::sleep(Duration::from_millis(1));
    };
    drop(adapter);
    let mut expected = vec![serde_json::to_vec(&data_frame(0)).unwrap()];
    for n in 1..=20 {
        expected.push(serde_json::to_vec(&ctrl_frame(n)).unwrap());
    }
    for n in 1..=4 {
        expected.push(serde_json::to_vec(&data_frame(n)).unwrap());
    }
    assert_eq!(
        frames, expected,
        "D0 finishes in progress, then every ready control, then held data"
    );
}

/// Deferred-to-channel transfer during the priority observation
/// still serves the tail first: the writer is paused after an
/// observed-empty control-channel check and before its backlog
/// load (the staging hook stands in for debugger-driven
/// scheduling and changes no scheduling semantics), the test
/// thread flushes C17..C20 and publishes count 0, then resumes
/// the writer. The pre-emit coherence recheck must serve the
/// transferred tail before the held D1. Without that recheck the
/// writer loads 0, skips parking, and commits D1 first — the
/// staged trace fails with D1 ahead of C17. The hook is
/// per-writer-instance (no shared staging state across tests),
/// armed only after the fixture is fully admitted while the
/// writer is frozen in its gated transport (so only the intended
/// post-drain observation can rendezvous), fires at most once,
/// and clears on drop even on panic.
#[test]
fn deferred_transfer_during_observation_serves_tail_first() {
    struct Disarm<'a> {
        flag: &'a AtomicBool,
    }
    impl Drop for Disarm<'_> {
        fn drop(&mut self) {
            self.flag.store(false, Ordering::Release);
        }
    }
    let config = test_config();
    let clock = ManualClock::new(1_000);
    let (event_tx, event_rx) = std::sync::mpsc::channel();
    let gate = Arc::new((Mutex::new(0_usize), Condvar::new()));
    let entered = Arc::new(AtomicUsize::new(0));
    let out = Arc::new(Mutex::new(Vec::new()));
    let armed = Arc::new(AtomicBool::new(false));
    let fired = Arc::new(AtomicBool::new(false));
    let (paused_tx, paused_rx) = std::sync::mpsc::channel::<()>();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel::<()>();
    let resume_rx = Mutex::new(resume_rx);
    let hook = {
        let armed = armed.clone();
        let fired = fired.clone();
        std::sync::Arc::new(move || {
            if !armed.load(Ordering::Acquire)
                || fired.swap(true, Ordering::AcqRel)
            {
                return;
            }
            let _ = paused_tx.send(());
            // Fail-open: a test-side panic before resume must not
            // wedge the writer past the test timeout.
            let _ = resume_rx
                .lock()
                .expect("resume mutex")
                .recv_timeout(Duration::from_secs(10));
        })
    };
    let mut sink: Vec<super::super::choice::DiagnosticEntry> = Vec::new();
    let mut adapter = Adapter::new(
        &config,
        &clock,
        spawn_writer_with_hook(
            GateWriter {
                permits: gate.clone(),
                entered: entered.clone(),
                out: out.clone(),
            },
            event_tx,
            Some(hook),
        ),
        event_rx,
        &mut sink,
    );
    let _disarm = Disarm { flag: &armed };
    let data_frame = |n: u32| json!({"data": n});
    let ctrl_frame = |n: u32| json!({"control": n});
    // The writer is frozen in its gated transport (zero permits)
    // from its first write, so nothing drains before arming:
    // only the intended post-drain observation rendezvouses. The
    // entry barrier establishes the in-progress D0 precondition
    // rather than inferring it from zero permits: without it a
    // late-starting writer would correctly serve C1..C16 before
    // its held D0 and reach the hook with sixteen payloads.
    adapter.write_value(&data_frame(0)).expect("D0 admitted");
    wait_for(&entered, 1, "D0 write");
    for n in 1..=4 {
        adapter.write_value(&data_frame(n)).expect("data queues");
    }
    for n in 1..=16 {
        adapter
            .write_control(&ctrl_frame(n))
            .expect("control queues");
    }
    for n in 17..=20 {
        adapter
            .write_control(&ctrl_frame(n))
            .expect("tail admitted");
    }
    assert_eq!(adapter.deferred_ctrl.len(), 4, "four controls defer");
    armed.store(true, Ordering::Release);
    open_gate(&gate, 100);
    paused_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("writer must reach the staged observation");
    // Seventeen payloads visible, tail still deferred: the writer
    // observed an empty control channel with count 4.
    let payloads = out.lock().unwrap();
    let staged: Vec<Vec<u8>> = payloads
        .iter()
        .filter(|chunk| chunk.as_slice() != b"\n")
        .cloned()
        .collect();
    drop(payloads);
    assert_eq!(staged.len(), 17, "visible lanes drained, tail pending");
    assert_eq!(adapter.deferred_ctrl.len(), 4, "tail still deferred");
    // The transfer under test: the whole tail moves to the
    // channel and the count publishes 0 while the writer is
    // paused between its channel check and its backlog load.
    adapter.flush_deferred();
    adapter.drain_writer_events();
    assert_eq!(
        adapter
            .queues
            .as_ref()
            .expect("writer live")
            .deferred_ctrl
            .load(Ordering::Acquire),
        0,
        "transferred tail publishes zero backlog"
    );
    resume_tx.send(()).expect("writer resumes");
    let start = std::time::Instant::now();
    let frames: Vec<Vec<u8>> = loop {
        adapter.flush_deferred();
        adapter.drain_writer_events();
        let payloads = out.lock().unwrap();
        let frames: Vec<Vec<u8>> = payloads
            .iter()
            .filter(|chunk| chunk.as_slice() != b"\n")
            .cloned()
            .collect();
        if frames.len() >= 25 {
            break frames;
        }
        drop(payloads);
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "writer must drain everything"
        );
        std::thread::sleep(Duration::from_millis(1));
    };
    drop(adapter);
    let mut expected = vec![serde_json::to_vec(&data_frame(0)).unwrap()];
    for n in 1..=20 {
        expected.push(serde_json::to_vec(&ctrl_frame(n)).unwrap());
    }
    for n in 1..=4 {
        expected.push(serde_json::to_vec(&data_frame(n)).unwrap());
    }
    assert_eq!(
        frames, expected,
        "transferred tail precedes held data despite the mid-observation move"
    );
}
