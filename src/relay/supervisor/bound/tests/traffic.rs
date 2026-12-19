//! Pipe-traffic tests for bound adapters: real reference-adapter
//! round-trips (submit/look/choice) and fake-adapter persist /
//! disconnect controls over the supervisor pipe.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::super::super::{BoundAdapter, Supervisor};
use super::super::traffic::{
    ChoiceOutcome, ChoiceRequest, SubmitMember, SubmitOutcome, TrafficFailure,
};
use super::config_for;

fn reference_binary() -> PathBuf {
    let mut path = std::env::current_exe().expect("test executable path");
    path.pop();
    if path.file_name().and_then(|name| name.to_str()) == Some("deps") {
        path.pop();
    }
    path.join("agentmux-adapter")
}

fn script_supervisor(
    dir: &std::path::Path,
    script_name: &str,
    script_text: &str,
) -> (Supervisor, BoundAdapter) {
    let script = dir.join(script_name);
    std::fs::write(&script, script_text).expect("script writes");
    let config = config_for(
        &reference_binary().to_string_lossy(),
        vec![
            "--script".to_string(),
            script.to_string_lossy().into_owned(),
        ],
    );
    let supervisor = Supervisor::new(config).expect("config validates");
    let bound = supervisor
        .launch_and_bind()
        .expect("reference adapter binds");
    (supervisor, bound)
}

fn member(message_id: &str) -> SubmitMember {
    SubmitMember {
        message_id: message_id.to_string(),
        content_type: "default".to_string(),
        payload: b"hello".to_vec(),
    }
}

#[test]
fn look_round_trip_carries_entry_meta() {
    let _serial = super::super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::TempDir::new().expect("tempdir");
    let (_supervisor, bound) = script_supervisor(
        dir.path(),
        "look.toml",
        r#"
[[snapshots]]
target = "alpha"

[[snapshots.entries]]
kind = "agent"
seq = 7
text = "agent hello"

[snapshots.entries.entry_meta]
call_id = "call-9"
"#,
    );
    let snapshot = bound
        .look(
            "look-1",
            None,
            None,
            0,
            Instant::now() + Duration::from_secs(10),
        )
        .expect("look resolves");
    assert_eq!(snapshot.entries.len(), 1);
    assert_eq!(snapshot.entries[0].kind, "agent");
    assert_eq!(snapshot.entries[0].seq, 7);
    let meta = snapshot.entries[0]
        .entry_meta
        .as_ref()
        .expect("entry_meta passthrough");
    assert_eq!(meta["call_id"], "call-9");
}

#[test]
fn submit_round_trip_resolves_submitted() {
    let _serial = super::super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::TempDir::new().expect("tempdir");
    let (_supervisor, bound) = script_supervisor(
        dir.path(),
        "submit.toml",
        r#"
[[turns]]
correlation = "c-1"
ack = "submitted"
"#,
    );
    let outcome = bound
        .submit(&[member("m-1")], "c-1", None)
        .expect("submit resolves");
    assert_eq!(outcome, SubmitOutcome::Submitted);
}

#[test]
fn choice_mid_submit_does_not_block_look() {
    let _serial = super::super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::TempDir::new().expect("tempdir");
    let script = dir.path().join("choice.toml");
    std::fs::copy(
        "tests/fixtures/adapter/choice-raise-then-complete.toml",
        &script,
    )
    .expect("choice fixture copies");
    let config = config_for(
        &reference_binary().to_string_lossy(),
        vec![
            "--script".to_string(),
            script.to_string_lossy().into_owned(),
        ],
    );
    let supervisor = Supervisor::new(config).expect("config validates");
    let bound = supervisor.launch_and_bind().expect("binds");

    let seen: Arc<Mutex<Vec<ChoiceRequest>>> =
        Arc::new(Mutex::new(Vec::new()));
    let handler_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let seen = Arc::clone(&seen);
        let handler_done = Arc::clone(&handler_done);
        bound.set_choice_handler(Arc::new(move |request: ChoiceRequest| {
            std::thread::sleep(Duration::from_millis(300));
            seen.lock().expect("seen lock").push(request);
            handler_done.store(true, std::sync::atomic::Ordering::SeqCst);
            ChoiceOutcome::Chosen {
                option_id: "yes".to_string(),
                decided_by: "operator".to_string(),
            }
        }));
    }
    let bound = Arc::new(bound);
    let submit_bound = Arc::clone(&bound);
    let submitter = std::thread::spawn(move || {
        submit_bound.submit(&[member("m-2")], "c-2", None)
    });
    // The choice is pending (handler sleeping); a concurrent look
    // must still complete — no head-of-line blocking on the pipe.
    let snapshot = bound
        .look(
            "look-block",
            None,
            None,
            0,
            Instant::now() + Duration::from_secs(10),
        )
        .expect("look resolves while choice pending");
    assert!(
        !handler_done.load(std::sync::atomic::Ordering::SeqCst),
        "look completed before the choice decision landed: {snapshot:?}"
    );
    let outcome = submitter
        .join()
        .expect("submitter joins")
        .expect("submit resolves after choice");
    assert_eq!(outcome, SubmitOutcome::Submitted);
    let seen = seen.lock().expect("seen lock");
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].title, "Deploy?");
    assert_eq!(seen[0].correlation_id, "ch-2");
    assert_eq!(seen[0].options.len(), 2);
}

#[test]
fn submit_unknown_content_type_refuses_typed() {
    let _serial = super::super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::TempDir::new().expect("tempdir");
    let (_supervisor, bound) = script_supervisor(
        dir.path(),
        "submit.toml",
        r#"
[[turns]]
correlation = "c-1"
ack = "submitted"
"#,
    );
    let mut bogus = member("m-1");
    bogus.content_type = "bogus-type".to_string();
    let outcome = bound.submit(&[bogus], "c-1", None);
    assert!(
        matches!(outcome, Err(TrafficFailure::Refused { .. })),
        "undeclared content type refuses typed, got {outcome:?}"
    );
}

/// Fake adapter (python): hellos, pongs, then emits two
/// persistState requests (one valid, one superseded-tag) and
/// records both replies beside itself for assertions.
const FAKE_PERSIST_ADAPTER: &str = r#"#!/usr/bin/env python3
import sys, os, json, base64, pathlib
out_dir = pathlib.Path(os.environ["FAKE_OUT_DIR"])
def read():
    line = sys.stdin.readline()
    return json.loads(line) if line else None
def write(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()
write({"jsonrpc":"2.0","id":"7","method":"adapter.handshakeHello","params":{"adapter_executable":"fake","target_session":"alpha","protocol_major":2,"protocol_minor":0,"supported_minor":{"min_minor":0,"max_minor":2},"limits_proposal":{},"latency_declarations":{"default":5000}}})
res = read()
ping = read()
write({"jsonrpc":"2.0","id":ping["id"],"result":{}})
instance = res["result"]["runtime_instance"]
minor = res["result"]["selected_minor"]
def persist(wire_id, corr, generation, write_id, outer_target="alpha"):
    write({"jsonrpc":"2.0","id":wire_id,"method":"adapter.persistState","params":{"protocol_major":2,"protocol_minor":minor,"runtime_instance":instance,"target_session":outer_target,"adapter_generation":generation,"correlation_id":corr,"tag":{"runtime_instance":instance,"target_session":"alpha","adapter_generation":generation},"write_id":write_id,"blob_b64":base64.b64encode(b"blob-data").decode()}})
    return read()
reply1 = persist("77", "p-1", 1, "w-1")
(out_dir / "reply1.json").write_text(json.dumps(reply1))
reply2 = persist("78", "p-2", 1, "w-2", outer_target="other-session")
(out_dir / "reply2.json").write_text(json.dumps(reply2))
read()
"#;

fn make_executable(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .expect("fake chmod");
    }
}

fn write_fake(dir: &std::path::Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).expect("fake writes");
    path
}

fn wait_file(path: &std::path::Path) -> String {
    for _ in 0..200 {
        if let Ok(text) = std::fs::read_to_string(path) {
            return text;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("reply file {} never appeared", path.display());
}

#[test]
fn persist_replies_after_commit_and_refuses_outer_mismatch() {
    let _serial = super::super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::TempDir::new().expect("tempdir");
    let fake = write_fake(dir.path(), "fake_persist.py", FAKE_PERSIST_ADAPTER);
    make_executable(&fake);
    let mut config = config_for(&fake.to_string_lossy(), Vec::new());
    config.env.push((
        "FAKE_OUT_DIR".to_string(),
        dir.path().to_string_lossy().into_owned(),
    ));
    let supervisor = Supervisor::new(config).expect("config validates");
    let _bound = supervisor.launch_and_bind().expect("fake binds");

    let reply1: serde_json::Value =
        serde_json::from_str(&wait_file(&dir.path().join("reply1.json")))
            .expect("reply1 parses");
    assert_eq!(reply1["result"]["persisted"], true, "reply1: {reply1}");
    assert_eq!(reply1["result"]["correlation_id"], "p-1");

    let reply2: serde_json::Value =
        serde_json::from_str(&wait_file(&dir.path().join("reply2.json")))
            .expect("reply2 parses");
    // Outer params target mismatch is a validation failure
    // (wire error) even with a correct inner tag: the store is
    // never reached, so nothing persisted under w-2 either.
    assert_eq!(
        reply2["error"]["data"]["code"], "relay.framing",
        "reply2: {reply2}"
    );
    assert!(
        reply2["error"]["data"]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("target_session")),
        "reply2 names the outer mismatch: {reply2}"
    );
}

#[test]
fn submit_disconnect_resolves_unknown() {
    let _serial = super::super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::TempDir::new().expect("tempdir");
    let fake_text = r#"#!/usr/bin/env python3
import sys, json
def read():
    line = sys.stdin.readline()
    return json.loads(line) if line else None
def write(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()
write({"jsonrpc":"2.0","id":"7","method":"adapter.handshakeHello","params":{"adapter_executable":"fake","target_session":"alpha","protocol_major":2,"protocol_minor":0,"supported_minor":{"min_minor":0,"max_minor":2},"limits_proposal":{},"latency_declarations":{"default":5000}}})
read()
ping = read()
write({"jsonrpc":"2.0","id":ping["id"],"result":{}})
read()
sys.exit(0)
"#;
    let fake = write_fake(dir.path(), "fake_disconnect.py", fake_text);
    make_executable(&fake);
    let config = config_for(&fake.to_string_lossy(), Vec::new());
    let supervisor = Supervisor::new(config).expect("config validates");
    let bound = supervisor.launch_and_bind().expect("fake binds");
    let outcome = bound
        .submit(
            &[member("m-9")],
            "c-9",
            Some(Instant::now() + Duration::from_secs(10)),
        )
        .expect("disconnect resolves, never hangs");
    assert!(
        matches!(
            outcome,
            SubmitOutcome::SubmissionUnknown { evidence_basis: Some(ref basis) }
                if basis.contains("disconnect")
        ),
        "disconnect resolves unknown with evidence, got {outcome:?}"
    );
}

#[cfg(test)]
mod parse {
    use serde_json::json;

    use super::super::super::traffic::TrafficFailure;
    use super::super::super::traffic::ops::{
        parse_look_response, parse_submit_response,
    };

    #[test]
    fn unknown_kind_refuses_framing() {
        let frame = json!({
            "jsonrpc": "2.0",
            "id": "3",
            "result": {
                "correlation_id": "look-1",
                "adapter_generation": 1,
                "entries": [{
                    "kind": "bogus", "seq": 1, "text_b64": "aGk=",
                    "truncated": false,
                }],
                "entries_total": 1,
                "returned_entries_count": 1,
                "freshness": "fresh",
                "snapshot_source": "live",
                "stale": false,
                "discontinuity": false,
            },
        });
        let outcome = parse_look_response(&frame, "look-1", 1);
        assert!(
            matches!(outcome, Err(TrafficFailure::Framing(_))),
            "unknown kind refuses framing, got {outcome:?}"
        );
    }

    #[test]
    fn unknown_without_evidence_basis_refuses_framing() {
        let frame = json!({
            "jsonrpc": "2.0",
            "id": "4",
            "result": {
                "correlation_id": "c-1",
                "outcome": "SubmissionUnknown",
            },
        });
        let outcome = parse_submit_response(&frame, "c-1");
        assert!(
            matches!(outcome, Err(TrafficFailure::Framing(_))),
            "evidence-less unknown refuses framing, got {outcome:?}"
        );
    }

    #[test]
    fn correlation_mismatch_refuses_framing() {
        let frame = json!({
            "jsonrpc": "2.0",
            "id": "5",
            "result": {
                "correlation_id": "other",
                "outcome": "Submitted",
            },
        });
        let outcome = parse_submit_response(&frame, "c-1");
        assert!(
            matches!(outcome, Err(TrafficFailure::Framing(_))),
            "correlation mismatch refuses framing, got {outcome:?}"
        );
    }
}

/// Faulty-peer look admission (Tier-1 framing control): a reply
/// with an unknown wire id is dropped (never deposited), and a
/// reply missing the JSON-RPC envelope marker is never admitted
/// for the pending call — the op resolves on its deadline
/// instead of accepting the malformed frame.
#[test]
fn look_rejects_unknown_id_and_missing_envelope() {
    let _serial = super::super::super::GROUP_TEST_SERIALIZER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::TempDir::new().expect("tempdir");
    let fake_text = r#"#!/usr/bin/env python3
import sys, json
def read():
    line = sys.stdin.readline()
    return json.loads(line) if line else None
def write(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()
write({"jsonrpc":"2.0","id":"7","method":"adapter.handshakeHello","params":{"adapter_executable":"fake","target_session":"alpha","protocol_major":2,"protocol_minor":0,"supported_minor":{"min_minor":0,"max_minor":2},"limits_proposal":{},"latency_declarations":{"default":5000}}})
read()
ping = read()
write({"jsonrpc":"2.0","id":ping["id"],"result":{}})
def look_result(corr):
    return {"correlation_id":corr,"adapter_generation":1,"entries":[],"entries_total":0,"returned_entries_count":0,"freshness":"stale","snapshot_source":"none","stale":True,"discontinuity":False}
# First look: bogus unknown-id reply first, then the real one.
first = read()
write({"jsonrpc":"2.0","id":"999","result":look_result(first["params"]["correlation_id"])})
write({"jsonrpc":"2.0","id":first["id"],"result":look_result(first["params"]["correlation_id"])})
# Second look: reply WITHOUT the jsonrpc envelope marker.
second = read()
write({"id":second["id"],"result":look_result(second["params"]["correlation_id"])})
read()
"#;
    let fake = write_fake(dir.path(), "fake_look.py", fake_text);
    make_executable(&fake);
    let config = config_for(&fake.to_string_lossy(), Vec::new());
    let supervisor = Supervisor::new(config).expect("config validates");
    let bound = supervisor.launch_and_bind().expect("fake binds");

    let snapshot = bound
        .look(
            "look-ok",
            None,
            None,
            0,
            Instant::now() + Duration::from_secs(10),
        )
        .expect("valid reply admits after unknown-id drop");
    assert!(snapshot.entries.is_empty());

    let outcome = bound.look(
        "look-bad",
        None,
        None,
        0,
        Instant::now() + Duration::from_secs(2),
    );
    assert!(
        matches!(outcome, Err(TrafficFailure::Timeout)),
        "envelope-less reply never admits; got {outcome:?}"
    );
}
