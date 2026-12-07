//! Executable round-trip checks: P1 (submit/send) and P3 (look/look).
//!
//! Each case drives both legs — the wire leg through the harness-side
//! supervisor double against the reference adapter binary, and the
//! direct leg through the canonical operation on the public runtime
//! handle plus relay-verified principal context.
//!
//! Scope of proof, stated exactly: P1 is receipt-to-rendered-frame
//! plus adapter ack coverage. The contract mapping under test lives in
//! `render_submit_member`; the adapter independently verifies the
//! rendered frame (target, generation, content type, payload bytes — a
//! structural refusal otherwise) and the ack terminal is asserted.
//! What this does NOT prove: the production supervisor's own rendering
//! (the relay-to-supervisor handoff), or the trichotomy paths beyond
//! Submitted (covered by transcript fixtures). P3 is a normalized
//! fresh full-window projection: user-line linkage, exact agent chunk,
//! totals, and selected metadata — not whole-entry equality, and not
//! generation, prime-wait, dependency, or production-mapping coverage.
//!
//! The choice round-trip case is deliberately NOT executable here: the
//! canonical decide operation has no body yet, so its direct leg cannot
//! run. The registry pins that exclusion.
//!
//! Compiled only under `experimental-public-send`, matching the gated
//! operations exercised. Run with
//! `cargo nextest run --config-file .auxiliary/configuration/nextest.toml
//! --features experimental-public-send`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use agentmux::operations::{
    BundleScope, LookInput, LookTool, SendInput, SendTool,
};
use agentmux::relay::{
    CredentialSource, DeliveryConfiguration, DispatchWiring,
    IdentityDescriptor, LookSnapshotPayload, ProvisionParams, RelayRuntime,
    VerifiedPrincipal, provision_principal, startup_bundle, verify_identity,
};
use agentmux::runtime::paths::BundleRuntimePaths;
use agentmux::transports::{LookFreshness, LookSnapshotSource};

use super::harness::{ReadOutcome, SupervisorDouble};
use crate::acp::helpers::{
    AcpStubOptions, GuardedTempDir, write_configuration,
};

/// Fixed operation input message for P1. Its base64 (`aGVsbG8=`,
/// independently derived) is asserted on the wire member, matching the
/// existing transcript fixtures.
const P1_MESSAGE: &str = "hello";
/// Caller-supplied correlation for the P1 operation request: one
/// authority (the caller), echoed by the operation output.
const P1_REQUEST_ID: &str = "p1-request";
/// Supervisor-minted correlation for the P1 wire submit: a different
/// authority from the caller request id. Never equated with it.
const P1_CORRELATION: &str = "p1-submit";
/// Fixed seed message for P3. The stub worker stores the prompt as the
/// User entry's line, and the wire script carries the same literal.
const P3_MESSAGE: &str = "P3 seed line";
/// Correlation for the P3 wire poll (wire-only; the direct poll takes no
/// correlation on its input surface).
const P3_CORRELATION: &str = "p3-round-trip";

/// Minimal relay runtime fixture mirroring `tests/unit/operations/support`
/// (party: alpha, bravo; other: carol; shell coder; send scope `all`).
/// Proven shape for direct sends; the wire leg binds its own target.
struct OperationFixture {
    _temporary: tempfile::TempDir,
    runtime: Arc<RelayRuntime>,
}

fn operation_fixture() -> OperationFixture {
    let temporary = tempfile::TempDir::new().expect("temporary directory");
    let configuration_root = temporary.path().join("conf");
    let bundles = configuration_root.join("bundles");
    std::fs::create_dir_all(&bundles).expect("create bundles directory");
    std::fs::write(
        configuration_root.join("policies.toml"),
        r#"
format-version = 1
default = "default"

[[policies]]
id = "default"

[policies.controls]
list = "home"
look = "self"
send = "all"
raww = "self"
"#,
    )
    .expect("write policies file");
    for (bundle, members) in
        [("party", vec!["alpha", "bravo"]), ("other", vec!["carol"])]
    {
        let sessions: Vec<String> = members
            .iter()
            .map(|id| {
                format!(
                    r#"
[[sessions]]
id = "{id}"
name = "{id}"
directory = "/tmp"
coder = "shell"
"#
                )
            })
            .collect();
        std::fs::write(
            bundles.join(format!("{bundle}.toml")),
            format!(
                "format-version = 1\nautostart = true\n{}",
                sessions.join("")
            ),
        )
        .expect("write bundle configuration");
    }
    std::fs::write(
        configuration_root.join("coders.toml"),
        r#"
format-version = 1

[[coders]]
id = "shell"

[coders.tmux]
initial-command = "sh -lc 'exec sleep 45'"
resume-command = "sh -lc 'exec sleep 45'"
"#,
    )
    .expect("write coders file");
    let runtime = Arc::new(
        RelayRuntime::init(
            configuration_root,
            temporary.path().join("state"),
            DeliveryConfiguration::default(),
        )
        .expect("runtime init"),
    );
    OperationFixture {
        _temporary: temporary,
        runtime,
    }
}

fn verified_context(
    runtime: &RelayRuntime,
    principal_id: &str,
) -> VerifiedPrincipal {
    let psk = provision_principal(
        runtime,
        ProvisionParams::new(principal_id.to_string()),
    )
    .expect("provision principal")
    .psk
    .expect("one-time raw PSK");
    verify_identity(
        runtime,
        &IdentityDescriptor::new(
            principal_id.to_string(),
            CredentialSource::DirectPsk(psk),
        ),
    )
    .expect("verify identity")
}

/// Standard-base64 encoder for the short ASCII literals asserted here.
/// Independent of the `base64` crate the adapter uses, so the wire
/// text assertions are independently derived, not same-codec echoes.
fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let mut word: u32 = 0;
        for (index, byte) in chunk.iter().enumerate() {
            word |= (*byte as u32) << (16 - 8 * index);
        }
        let digits = match chunk.len() {
            1 => 2,
            2 => 3,
            _ => 4,
        };
        for position in 0..4 {
            if position < digits {
                let sextet = (word >> (18 - 6 * position)) & 0x3f;
                out.push(ALPHABET[sextet as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Binds one adapter child: spawns the in-tree binary, admits only the
/// expected profile/target hello, and answers it with the supervisor
/// binding triple on the frozen major. Returns the double plus the
/// issued binding fields the wire params must carry.
fn bind_adapter(
    target: &str,
    profile: &str,
    script: &str,
    runtime_instance: &str,
    generation: u64,
) -> (SupervisorDouble, Value) {
    let binary = env!("CARGO_BIN_EXE_agentmux-adapter");
    let mut double = if profile == "acp" {
        SupervisorDouble::spawn(
            binary,
            &["--target", target, "--script", script, "--profile", "acp"],
        )
    } else {
        SupervisorDouble::spawn(
            binary,
            &["--target", target, "--script", script],
        )
    }
    .expect("spawn reference adapter");
    let hello = double
        .expect_hello(Duration::from_secs(10))
        .expect("adapter hello arrives");
    assert_eq!(
        hello.params["adapter_profile"],
        json!(profile),
        "bound adapter speaks the arranged profile",
    );
    assert_eq!(
        hello.params["target_session"],
        json!(target),
        "bound adapter reports the launched target",
    );
    double.answer_hello(
        &hello,
        json!({
            "runtime_instance": runtime_instance,
            "adapter_generation": generation,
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
        }),
    );
    let binding = json!({
        "runtime_instance": runtime_instance,
        "adapter_generation": generation,
        "target_session": target,
    });
    (double, binding)
}

/// Reads until the JSON-RPC reply (result or error) for `wire_id`
/// arrives, skipping unrelated traffic (lifecycle notifications,
/// unrelated raises). A closed or failed pipe, or an overall timeout,
/// fails loudly — quiet never stands in for the awaited terminal.
fn read_reply(
    double: &mut SupervisorDouble,
    wire_id: &str,
    timeout: Duration,
) -> Value {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!("timed out awaiting wire reply {wire_id}");
        }
        match double.read_frame_deadline(remaining) {
            ReadOutcome::Frame(frame) => {
                if frame["id"] == json!(wire_id)
                    && (frame.get("result").is_some()
                        || frame.get("error").is_some())
                {
                    return frame;
                }
            },
            ReadOutcome::Closed => {
                panic!("pipe closed awaiting wire reply {wire_id}")
            },
            ReadOutcome::ReadFailed(reason) => {
                panic!("pipe failed awaiting wire reply {wire_id}: {reason}")
            },
            ReadOutcome::Timeout => {
                panic!("timed out awaiting wire reply {wire_id}")
            },
            _ => {},
        }
    }
}

/// The contract mapping under test for P1: renders the supervisor's
/// submit member from the relay-admitted dispatch outcome. Message id
/// and qualified target come from the operation result (the relay's
/// admission evidence — a denied dispatch returns Err and the case
/// cannot proceed); generation comes from the supervisor binding;
/// content type names the deployment's declared default class; the
/// payload carries the input message bytes. The wire correlation is
/// minted by the supervisor — a different authority from the caller
/// request id — and travels on params, never in the member, so it is
/// never equated with the request id.
fn render_submit_member(
    result: &agentmux::relay::SendResult,
    message: &str,
    binding: &Value,
) -> Value {
    json!({
        "message_id": result.message_id,
        "target_session": result.target_session,
        "adapter_generation": binding["adapter_generation"],
        "content_type": "default",
        "payload_b64": base64_encode(message.as_bytes()),
    })
}

/// P1: the supervisor's `adapter.submit` frame renders the authorized
/// dispatch the canonical `send` operation admitted, and the adapter
/// acks it per the submission-evidence trichotomy.
///
/// Receipt-to-rendered-frame plus adapter ack coverage: the mapping is
/// pinned in `render_submit_member`; the adapter independently
/// verifies the rendered frame (wrong target, generation, content
/// type, or payload bytes are structural refusals, never acks) and the
/// ack terminal is asserted. NOT covered: the production supervisor's
/// own rendering (the relay-to-supervisor handoff) and the trichotomy
/// paths beyond Submitted (covered by transcript fixtures).
///
/// Requirement: Adapter submit replies preserve the
/// submission-evidence trichotomy; supervisor generates
/// SubmissionUnknown on bounded triggers only (Submitted iff the
/// framed write reached the outbox; RefusedBusy is single-flight
/// positive no-effect; TransportUnavailable is provable no-effect
/// only; otherwise SubmissionUnknown with evidence_basis REQUIRED).
#[tokio::test]
async fn round_trip_submit_carries_authorized_dispatch_outcome() {
    let fixture = operation_fixture();
    let wiring = DispatchWiring::mirrored(&fixture.runtime, &[], true)
        .expect("mirrored wiring installs");
    let tool = SendTool::new(Arc::clone(&fixture.runtime), wiring);
    let context = verified_context(&fixture.runtime, "alpha@party");
    let output = tool
        .invoke(
            &context,
            SendInput {
                targets: vec!["bravo".to_string()],
                broadcast: false,
                message: P1_MESSAGE.to_string(),
                request_id: Some(P1_REQUEST_ID.to_string()),
                bundle: BundleScope::Home,
            },
        )
        .await
        .expect("direct send succeeds");
    assert_eq!(output.results.len(), 1, "one authorized target");
    let result = &output.results[0];
    // Relay qualification is part of the authorized dispatch the wire
    // must carry: the bare input target resolves against the home
    // bundle, and the member must name exactly that qualified target
    // or the adapter refuses it as unbound.
    assert_eq!(result.target_session, "bravo@party");
    assert!(
        !result.message_id.is_empty(),
        "submit member needs a message id",
    );
    assert_eq!(
        output.request_id.as_deref(),
        Some(P1_REQUEST_ID),
        "operation echoes the caller correlation under its own authority",
    );

    let (mut double, binding) = bind_adapter(
        "bravo@party",
        "generic",
        "tests/fixtures/adapter/example.toml",
        "test-instance-1",
        7,
    );
    // P1_CORRELATION is unscripted in example.toml (whose only turn is
    // c-1 with a choice raise): no held turn, so the write reaches the
    // outbox and the trichotomy resolves Submitted.
    let member = render_submit_member(result, P1_MESSAGE, &binding);
    // The mapping pin: the rendered member carries exactly the
    // operation outcome's content. The adapter's admission verdict
    // below is the independent check on this rendering.
    assert_eq!(
        member["message_id"],
        json!(result.message_id),
        "wire member carries the operation outcome's message id",
    );
    assert_eq!(
        member["target_session"],
        json!(result.target_session),
        "wire member carries the qualified dispatch target",
    );
    assert_eq!(
        member["payload_b64"],
        json!("aGVsbG8="),
        "wire member carries the input message bytes as base64",
    );
    let params = json!({
        "protocol_major": 2,
        "protocol_minor": 0,
        "runtime_instance": binding["runtime_instance"],
        "target_session": binding["target_session"],
        "adapter_generation": binding["adapter_generation"],
        "correlation_id": P1_CORRELATION,
        "members": [member],
    });
    let wire_id = double.request("adapter.submit", params);
    let reply = read_reply(&mut double, &wire_id, Duration::from_secs(10));
    assert!(
        reply.get("result").is_some(),
        "well-formed submit gets a result, not an error: {reply:?}",
    );
    // Trichotomy terminal: Submitted for a write that left the
    // outbox; Submitted prohibits evidence_basis.
    assert_eq!(
        reply["result"]["outcome"],
        json!("Submitted"),
        "unscripted write resolves Submitted, not unknown",
    );
    assert_eq!(
        reply["result"]["correlation_id"],
        json!(P1_CORRELATION),
        "ack echoes the supervisor-minted correlation",
    );
    assert!(
        reply["result"].get("evidence_basis").is_none(),
        "Submitted carries no evidence basis: {:?}",
        reply["result"],
    );
    // The reply's generation is the binding's, not the operation's:
    // generation is wire context, asserted here as binding echo.
    assert_eq!(
        reply["result"]
            .get("adapter_generation")
            .and_then(Value::as_u64),
        None,
        "submit acks carry no generation field",
    );

    // Byte validation is real, so the Submitted above means the bytes
    // were good: the same member with a corrupted payload is a
    // structural refusal, never an ack. The refusal echoes the fresh
    // supervisor correlation it arrived with.
    let mut bad_member = render_submit_member(result, P1_MESSAGE, &binding);
    bad_member["payload_b64"] = json!("!!!not-base64!!!");
    let bad_id = double.request(
        "adapter.submit",
        json!({
            "protocol_major": 2,
            "protocol_minor": 0,
            "runtime_instance": binding["runtime_instance"],
            "target_session": binding["target_session"],
            "adapter_generation": binding["adapter_generation"],
            "correlation_id": "p1-submit-bad-bytes",
            "members": [bad_member],
        }),
    );
    let refusal = read_reply(&mut double, &bad_id, Duration::from_secs(10));
    assert!(
        refusal.get("error").is_some(),
        "corrupt payload gets an error, never an ack: {refusal:?}",
    );
    assert_eq!(
        refusal["error"]["code"],
        json!(-32000),
        "contract failure code for the structural refusal",
    );
    assert_eq!(
        refusal["error"]["data"]["code"],
        json!("validation_structural"),
        "structural refusal names its class",
    );
    assert_eq!(
        refusal["error"]["data"]["correlation_id"],
        json!("p1-submit-bad-bytes"),
        "refusal echoes the correlation it arrived with",
    );
    drop(double);
}

/// P3: the `relay.look` poll reply matches the direct canonical `look`
/// call as a normalized fresh full-window projection.
///
/// The claim is explicitly limited: user-line linkage, exact agent
/// chunk, totals, and selected metadata (freshness, source, stale and
/// discontinuity flags). NOT claimed: whole-entry equality (the
/// relay-side user entry records the delivery envelope; the wire
/// carries the bare message), generation echo beyond the binding read,
/// prime-wait behavior beyond the zero timeout, dependency cases, or
/// the production adapter mapping.
///
/// The multi-thread runtime is load-bearing: bundle startup and the
/// settle poll block the test thread on synchronous sleeps while the
/// stub workers they await are driven by tasks on this same runtime.
/// A current-thread runtime would starve those tasks and time the
/// workers out; separate worker threads let both sides progress.
///
/// Requirement: Relay reads adapter output through a poll look RPC;
/// look replies carry freshness and generation (scripted snapshots
/// carry the availability latch on the injected clock; zero prime
/// timeout means no wait; prime timeout and handle/generation binding
/// are wire context, never operation input).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn look_poll_full_window_projection_matches_direct_look() {
    let root = GuardedTempDir::new();
    let (configuration_roots, _log_path) = write_configuration(
        root.path(),
        &AcpStubOptions {
            update_count: 1,
            ..Default::default()
        },
    );
    // The stub bundle carries no autostart flag, so the mirrored wiring
    // would seed it Held and refuse dispatch. The directory is the
    // test's own: opt into autostart (host behavior for running
    // bundles), keeping the stub sessions and policies untouched.
    let party_toml = root
        .path()
        .join("config")
        .join("bundles")
        .join("party.toml");
    let mut party = std::fs::read_to_string(&party_toml)
        .expect("stub party bundle readable");
    party = party.replacen(
        "format-version = 1\n",
        "format-version = 1\nautostart = true\n",
        1,
    );
    std::fs::write(&party_toml, party).expect("stub party autostart");
    let configuration_root = configuration_roots.base_layer().to_path_buf();
    // State root is the test root itself (not a `state` leaf): the
    // startup paths below must share the runtime's store, mirroring the
    // acp helper flat layout (session state under `<root>/sessions`).
    let state_root = root.path().to_path_buf();
    let runtime = Arc::new(
        RelayRuntime::init(
            configuration_root,
            state_root.clone(),
            DeliveryConfiguration::default(),
        )
        .expect("runtime init"),
    );
    // The stub bundle carries no autostart flag, so a wiring built now
    // would snapshot it as held: start the workers first, then build the
    // wiring over the running catalog (host prepare order).
    // Startup paths must match the wiring catalog's: mirrored() builds
    // bundle paths with BundleRuntimePaths::resolve, so the workers
    // must register under that same runtime directory (worker lookup
    // is keyed by it). Create the directory first: the tmux
    // reconciliation in startup needs an existing working directory.
    let bundle_paths = BundleRuntimePaths::resolve(&state_root, "party")
        .expect("bundle paths resolve");
    std::fs::create_dir_all(&bundle_paths.runtime_directory)
        .expect("bundle runtime directory exists");
    let startup_report = startup_bundle(
        runtime.delivery_context(),
        &configuration_roots,
        &bundle_paths,
    )
    .expect("stub workers start");
    assert!(
        startup_report.failed_startups.is_empty(),
        "stub workers must boot before the direct leg runs: {:?}",
        startup_report.failed_startups,
    );
    let alpha = verified_context(&runtime, "alpha@party");
    let bravo = verified_context(&runtime, "bravo@party");
    let wiring = DispatchWiring::mirrored(&runtime, &[], true)
        .expect("mirrored wiring installs");
    SendTool::new(Arc::clone(&runtime), wiring.clone())
        .invoke(
            &alpha,
            SendInput {
                targets: vec!["bravo".to_string()],
                broadcast: false,
                message: P3_MESSAGE.to_string(),
                request_id: Some("p3-seed".to_string()),
                bundle: BundleScope::Home,
            },
        )
        .await
        .expect("seed send succeeds");
    // Settle: poll the direct leg until the stub worker's prompt plus
    // its single update land in the replay buffer as the arranged two
    // entries. Bounded throughout; the panic names the last snapshot
    // so a shape drift is diagnosable, not silent.
    let look_tool = LookTool::new(Arc::clone(&runtime), wiring);
    let deadline = Instant::now() + Duration::from_secs(30);
    let direct = loop {
        let output = look_tool
            .invoke(
                &bravo,
                LookInput {
                    target: "bravo".to_string(),
                    lines: None,
                    offset: None,
                },
            )
            .await
            .expect("direct look succeeds");
        if let LookSnapshotPayload::StructuredEntriesV1 {
            entries_total: 2,
            returned_entries_count: 2,
            freshness: LookFreshness::Fresh,
            ..
        } = &output.snapshot
        {
            break output.snapshot.clone();
        }
        if Instant::now() > deadline {
            panic!(
                "direct look never settled to the arranged entries: {:?}",
                output.snapshot
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let LookSnapshotPayload::StructuredEntriesV1 {
        snapshot_entries,
        entries_total,
        returned_entries_count,
        freshness,
        snapshot_source,
        stale_reason_code,
        ..
    } = &direct
    else {
        panic!("settled snapshot keeps its arranged shape: {direct:?}");
    };
    assert_eq!(*freshness, LookFreshness::Fresh);
    assert_eq!(*snapshot_source, LookSnapshotSource::LiveBuffer);
    assert!(
        stale_reason_code.is_none(),
        "settled fresh snapshot carries no stale reason",
    );
    assert_eq!(snapshot_entries.len(), 2);

    let (mut double, binding) = bind_adapter(
        "bravo@party",
        "acp",
        "tests/fixtures/adapter/round-trip-look-seed.toml",
        "test-instance-1",
        7,
    );
    // Full-window poll with a zero prime timeout: the scripted
    // snapshot is available, so the first poll answers fresh at once
    // with no wait. Handle and prime timeout are wire context.
    let wire_id = double.request(
        "relay.look",
        json!({
            "protocol_major": 2,
            "protocol_minor": 0,
            "runtime_instance": binding["runtime_instance"],
            "look_handle_id": "p3-direct",
            "adapter_generation": binding["adapter_generation"],
            "correlation_id": P3_CORRELATION,
            "target_session": binding["target_session"],
            "prime_timeout_ms": 0,
        }),
    );
    let reply = read_reply(&mut double, &wire_id, Duration::from_secs(10));
    assert!(
        reply.get("result").is_some(),
        "scripted look poll gets a result, not an error: {reply:?}",
    );
    let result = &reply["result"];
    assert_eq!(
        result["entries"],
        json!([
            {"kind": "user", "seq": 1, "text_b64": "UDMgc2VlZCBsaW5l", "truncated": false},
            {"kind": "agent", "seq": 2, "text_b64": "QUNQLUxJTkUtMQ==", "truncated": false},
        ]),
        "poll renders the arranged scripted entries verbatim",
    );
    assert_eq!(result["entries_total"], json!(2));
    assert_eq!(result["returned_entries_count"], json!(2));
    assert_eq!(result["freshness"], json!("fresh"));
    assert_eq!(result["snapshot_source"], json!("live"));
    assert_eq!(result["stale"], json!(false));
    assert_eq!(result["discontinuity"], json!(false));
    assert_eq!(
        result["correlation_id"],
        json!(P3_CORRELATION),
        "poll reply echoes the originator correlation",
    );
    assert_eq!(
        result["adapter_generation"], binding["adapter_generation"],
        "poll reply names the generation it was read from",
    );
    assert!(
        result.get("stale_reason_code").is_none(),
        "fresh poll carries no stale reason: {result:?}",
    );

    // Adapted-is-direct, entry by entry in window order: same count,
    // same kind words, same text (wire base64 decodes to the direct
    // entry's line, machine-checked through the local encoder), same
    // totals, same freshness/source mapping. Volatile fields
    // (captured_at, snapshot_age_ms) and wire-only keys (seq ordering,
    // stale/discontinuity literals, generation binding) are asserted
    // on their own side only, never equated across the legs.
    assert_eq!(
        *entries_total as u64, result["entries_total"],
        "totals count the whole snapshot on both legs",
    );
    assert_eq!(
        *returned_entries_count as u64, result["returned_entries_count"],
        "returned counts the window on both legs",
    );
    let wire_entries =
        result["entries"].as_array().expect("wire entries array");
    assert_eq!(wire_entries.len(), snapshot_entries.len());
    for (direct_entry, wire_entry) in
        snapshot_entries.iter().zip(wire_entries.iter())
    {
        let direct_value =
            serde_json::to_value(direct_entry).expect("entry serializes");
        assert_eq!(
            wire_entry["kind"], direct_value["kind"],
            "kind word matches per entry",
        );
        let lines = direct_value["lines"]
            .as_array()
            .expect("text entries carry lines");
        match direct_value["kind"].as_str() {
            // The supervisor submits the bare prompt message; the
            // relay-side buffer records the delivery envelope
            // containing it. The cross-leg link is exact line
            // membership, not whole-entry equality: the wire text is
            // exactly the submitted message, and that message is
            // exactly one line of the direct entry.
            Some("user") => {
                assert_eq!(
                    wire_entry["text_b64"],
                    json!(base64_encode(P3_MESSAGE.as_bytes())),
                    "wire user text carries the submitted message",
                );
                assert_eq!(
                    lines.iter().filter(|line| *line == P3_MESSAGE).count(),
                    1,
                    "the submitted message is exactly one direct line (no loss, no duplication): {direct_value:?}",
                );
            },
            // Agent chunks land verbatim on both legs: exact equality.
            Some("agent") => {
                assert_eq!(
                    lines,
                    &vec![json!("ACP-LINE-1")],
                    "direct agent entry carries the stub chunk: {direct_value:?}",
                );
                assert_eq!(
                    wire_entry["text_b64"],
                    json!("QUNQLUxJTkUtMQ=="),
                    "wire agent text carries the stub chunk",
                );
            },
            other => {
                panic!(
                    "arranged snapshot holds only user/agent entries, got {other:?}"
                )
            },
        }
        assert_eq!(
            wire_entry["truncated"],
            json!(false),
            "arranged entries are untruncated on the wire",
        );
    }
    drop(double);
}

/// The local base64 encoder is pinned against independently derived
/// vectors, so the wire-text pairings above rest on it soundly.
#[test]
fn local_base64_encoder_matches_known_vectors() {
    assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
    assert_eq!(base64_encode(b"P3 seed line"), "UDMgc2VlZCBsaW5l");
    assert_eq!(base64_encode(b"ACP-LINE-1"), "QUNQLUxJTkUtMQ==");
    assert_eq!(base64_encode(b""), "");
    assert_eq!(base64_encode(b"f"), "Zg==");
    assert_eq!(base64_encode(b"fo"), "Zm8=");
}
