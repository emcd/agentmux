//! Bounded look polling for live conformance transcripts.
//!
//! Owns the `expect_look_until` step mechanics extracted from
//! the replay driver: per-attempt fresh monotonic wire ids and
//! correlations, protocol validation on every reply, and
//! deadline failure reporting the last actual result.

use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

use super::harness::{ReadOutcome, SupervisorDouble};
use super::replay::subset_match;

/// Per-read deadline while polling (mirrors the replay step
/// deadline): one attempt never waits longer than this for its
/// reply frame.
const STEP_DEADLINE: Duration = Duration::from_secs(5);

/// Bounded look polling: resend the look frame with fresh
/// monotonic wire ids and matching correlations until the reply
/// matches `expect`, the deadline passes, or a reply is neither
/// the expected result nor a listed valid intermediate snapshot
/// (entry `text_b64` lists) — intermediate replies keep polling,
/// anything else fails at once with the reply recorded.
#[derive(Debug, Deserialize)]
pub(crate) struct LookUntil {
    pub timeout_ms: u64,
    pub poll_ms: u64,
    pub send: Value,
    pub expect: Value,
    pub valid_intermediate_b64: Vec<Vec<String>>,
    /// Opt-in: accept exact engine priming replies (stale,
    /// synthetic, reason priming, no entries, zero counts) as
    /// keep-polling intermediates. Default false keeps the
    /// step strict-fresh for backends that never prime.
    #[serde(default)]
    pub allow_priming: bool,
}

/// Monotonic inbound wire-id allocation shared by the replay
/// driver and polling. Only ids allocated by polling can force
/// a later template request id to be remapped; template ids
/// above every poll allocation go out verbatim, and
/// non-request frames (replies and errors, which carry no
/// method) are never counted or rewritten. Overflow is
/// rejected, never wrapped.
#[derive(Debug, Default)]
pub(crate) struct WireAlloc {
    request_max: u64,
    poll_max: u64,
}

impl WireAlloc {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Allocates the next poll attempt id, strictly above every
    /// request id sent so far.
    pub(crate) fn alloc_poll(&mut self) -> Result<u64, String> {
        let next = self
            .request_max
            .max(self.poll_max)
            .checked_add(1)
            .ok_or_else(|| "wire id overflow in look polling".to_string())?;
        self.poll_max = next;
        self.request_max = self.request_max.max(next);
        Ok(next)
    }

    /// Assigns a transcript-fixed numeric request id: verbatim
    /// unless polling has already overtaken it, in which case
    /// the next free id above all sent requests is assigned.
    pub(crate) fn template_request(
        &mut self,
        numeric: u64,
    ) -> Result<u64, String> {
        if self.poll_max == 0 || numeric > self.poll_max {
            self.request_max = self.request_max.max(numeric);
            return Ok(numeric);
        }
        let assigned = self
            .request_max
            .max(self.poll_max)
            .checked_add(1)
            .ok_or_else(|| "wire id overflow in look polling".to_string())?;
        self.poll_max = assigned;
        self.request_max = assigned;
        Ok(assigned)
    }
}

/// Bounded look polling for one `expect_look_until` step: each
/// attempt sends the look with a fresh monotonic wire id and a
/// matching correlation (stable logical handle from the
/// template), validates the reply protocol shape (correlation,
/// generation, freshness/source flags, count consistency), and
/// then either passes on an exact expected match, keeps polling
/// on a listed valid intermediate snapshot, or fails at once —
/// protocol errors, wrong text or order, and duplicates are
/// never polled through. Deadline failure reports the last
/// observed result verbatim. Steps may opt in with
/// `allow_priming` for lag-aware backends whose NotYet answer
/// surfaces as an exact engine priming reply (stale, synthetic,
/// reason priming, no entries, zero counts); such replies keep
/// polling, everything else stale-shaped fails at once.
pub(crate) fn run_look_until(
    double: &mut SupervisorDouble,
    until: &LookUntil,
    alloc: &mut WireAlloc,
) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_millis(until.timeout_ms);
    let mut last_result = "no reply observed".to_string();
    loop {
        if Instant::now() >= deadline {
            return Err(format!(
                "look never matched within {}ms; last result: {last_result}",
                until.timeout_ms,
            ));
        }
        let wire = alloc.alloc_poll()?;
        let correlation = format!("poll-{wire}");
        let mut send = until.send.clone();
        send["id"] = Value::String(wire.to_string());
        if let Some(params) =
            send.get_mut("params").and_then(Value::as_object_mut)
        {
            params.insert(
                "correlation_id".to_string(),
                Value::String(correlation.clone()),
            );
        }
        double.send_frame(&send);
        let frame = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(format!(
                    "look never matched within {}ms; last result: {last_result}",
                    until.timeout_ms,
                ));
            }
            match double.read_frame_deadline(remaining.min(STEP_DEADLINE)) {
                ReadOutcome::Frame(frame) => {
                    if frame.get("id").and_then(Value::as_str)
                        == Some(wire.to_string().as_str())
                    {
                        break frame;
                    }
                    return Err(format!(
                        "look poll unexpected frame                          (want id {wire}): {frame}",
                    ));
                },
                ReadOutcome::Timeout => {
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "look never matched within {}ms; \
                             last result: {last_result}",
                            until.timeout_ms,
                        ));
                    }
                },
                ReadOutcome::Closed => {
                    return Err(format!(
                        "pipe closed mid-poll; last result: {last_result}"
                    ));
                },
                ReadOutcome::Unparseable(raw) => {
                    return Err(format!(
                        "unparseable frame mid-poll: {raw:?}"
                    ));
                },
                ReadOutcome::Incomplete(raw) => {
                    return Err(format!(
                        "unterminated frame mid-poll: {raw:?}"
                    ));
                },
                ReadOutcome::ReadFailed(reason) => {
                    return Err(format!(
                        "read failed mid-poll: {reason}; \
                         last result: {last_result}"
                    ));
                },
            }
        };
        if frame.get("error").is_some() || frame.get("result").is_none() {
            return Err(format!(
                "look poll protocol error, no result: {frame}"
            ));
        }
        let result = frame.get("result").expect("result checked above");
        last_result = result.to_string();
        if result.get("correlation_id")
            != Some(&Value::String(correlation.clone()))
        {
            return Err(format!(
                "look poll correlation mismatch \
                 (sent {correlation}): {result}",
            ));
        }
        let expect_result =
            until.expect.get("result").cloned().unwrap_or(Value::Null);
        if frame.get("jsonrpc") != Some(&Value::String("2.0".to_string())) {
            return Err(format!("look poll envelope mismatch: {frame}",));
        }
        if let Some(want) = expect_result.get("adapter_generation")
            && result.get("adapter_generation") != Some(want)
        {
            return Err(format!(
                "look poll adapter_generation mismatch \
                 (want {want}): {result}",
            ));
        }
        let entries =
            result.get("entries").and_then(Value::as_array).ok_or_else(
                || format!("look poll result without entries: {result}"),
            )?;
        let mut entry_texts: Vec<String> = Vec::new();
        for entry in entries {
            match entry.get("text_b64").and_then(Value::as_str) {
                Some(text) => entry_texts.push(text.to_string()),
                None => {
                    return Err(format!(
                        "look poll entry without text_b64: {result}"
                    ));
                },
            }
        }
        for count_field in ["entries_total", "returned_entries_count"] {
            if result.get(count_field).and_then(Value::as_u64)
                != Some(entries.len() as u64)
            {
                return Err(format!(
                    "look poll {count_field} inconsistent                      with entries: {result}",
                ));
            }
        }
        // Exact engine priming shape (answer_priming_look):
        // keep-polling only when the step opted in; freshness
        // fields are then validated by the dynamic template
        // below instead of the strict fresh checks.
        let priming = until.allow_priming
            && result.get("freshness")
                == Some(&Value::String("stale".to_string()))
            && result.get("snapshot_source")
                == Some(&Value::String("synthetic".to_string()))
            && result.get("stale") == Some(&Value::Bool(true))
            && result.get("discontinuity") == Some(&Value::Bool(false))
            && result.get("stale_reason_code")
                == Some(&Value::String("priming".to_string()))
            && entries.is_empty();
        if !priming {
            for field in
                ["freshness", "snapshot_source", "stale", "discontinuity"]
            {
                if let Some(want) = expect_result.get(field)
                    && result.get(field) != Some(want)
                {
                    return Err(format!(
                        "look poll {field} mismatch \
                         (want {want}): {result}",
                    ));
                }
            }
        }
        let mut expect = until.expect.clone();
        expect["id"] = Value::String(wire.to_string());
        if let Some(expect_result) =
            expect.get_mut("result").and_then(Value::as_object_mut)
        {
            expect_result.insert(
                "correlation_id".to_string(),
                Value::String(correlation.clone()),
            );
        }
        if subset_match(&expect, &frame).is_ok() {
            return Ok(());
        }
        let prefix_len = entry_texts.len();
        if !priming
            && !until
                .valid_intermediate_b64
                .iter()
                .any(|valid| valid == &entry_texts)
        {
            return Err(format!(
                "look poll saw unexpected entries {entry_texts:?}; \
                 last result: {result}",
            ));
        }
        // Validate the intermediate against a dynamic template:
        // the full expected frame with entries shortened to the
        // allowed prefix and both counts set to its length (for
        // priming replies, freshness fields take the exact
        // priming values instead). Envelope, entry metadata,
        // and typed counts are all enforced by the subset match.
        let mut dynamic = expect.clone();
        let template_entries: Vec<Value> = until
            .expect
            .get("result")
            .and_then(|result| result.get("entries"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Some(dynamic_result) =
            dynamic.get_mut("result").and_then(Value::as_object_mut)
        {
            dynamic_result.insert(
                "entries".to_string(),
                Value::Array(
                    template_entries.into_iter().take(prefix_len).collect(),
                ),
            );
            dynamic_result.insert(
                "entries_total".to_string(),
                Value::from(prefix_len as u64),
            );
            dynamic_result.insert(
                "returned_entries_count".to_string(),
                Value::from(prefix_len as u64),
            );
            if priming {
                dynamic_result.insert(
                    "freshness".to_string(),
                    Value::String("stale".to_string()),
                );
                dynamic_result.insert(
                    "snapshot_source".to_string(),
                    Value::String("synthetic".to_string()),
                );
                dynamic_result.insert("stale".to_string(), Value::Bool(true));
                dynamic_result.insert(
                    "stale_reason_code".to_string(),
                    Value::String("priming".to_string()),
                );
            }
        }
        if let Err(detail) = subset_match(&dynamic, &frame) {
            return Err(format!(
                "look poll intermediate failed dynamic template: \
                 {detail}; last result: {result}",
            ));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "look never matched within {}ms; last result: {last_result}",
                until.timeout_ms,
            ));
        }
        std::thread::sleep(
            Duration::from_millis(until.poll_ms).min(remaining),
        );
    }
}

/// Committed pins for the polling primitive against stub
/// adapters: sparse-prefix convergence, priming classification,
/// strict frame handling, dynamic-template intermediate
/// validation, and verbatim nonpoll wire ids.
#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::super::replay::{Transcript, run_transcript};
    use super::WireAlloc;

    const S1: &str = "U0VFRC1UTVVYLTE=";
    const S2: &str = "U0VFRC1UTVVYLTI=";
    const S3: &str = "aGVsbG8gcGFuZQ==";

    fn seeded(seq: u64, text_b64: &str) -> Value {
        json!({"kind": "text", "seq": seq, "text_b64": text_b64, "truncated": false})
    }

    fn result_frame(
        id: &str,
        correlation: &str,
        entries: Vec<Value>,
        total: Value,
    ) -> String {
        let count = entries.len();
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "correlation_id": correlation,
                "adapter_generation": 7,
                "entries": entries,
                "entries_total": total,
                "returned_entries_count": count,
                "freshness": "fresh",
                "snapshot_source": "live",
                "stale": false,
                "discontinuity": false,
            },
        }))
        .expect("frame encodes")
    }

    fn priming_frame(id: &str, correlation: &str, reason: &str) -> String {
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "correlation_id": correlation,
                "adapter_generation": 7,
                "entries": [],
                "entries_total": 0,
                "returned_entries_count": 0,
                "freshness": "stale",
                "snapshot_source": "synthetic",
                "stale": true,
                "discontinuity": reason != "priming",
                "stale_reason_code": reason,
            },
        }))
        .expect("frame encodes")
    }

    fn stub_script(replies: &[String]) -> String {
        let mut script = "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":\"1\",\"method\":\"adapter.handshakeHello\",\"params\":{\"target_session\":\"seat-1\",\"protocol_major\":2,\"protocol_minor\":0}}'; read -r _init;".to_string();
        for reply in replies {
            script.push_str(&format!(
                "read -r _line; printf '%s\\n' '{reply}';"
            ));
        }
        script
    }

    fn look_send(id: &str) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "relay.look",
            "params": {
                "protocol_major": 2,
                "protocol_minor": 0,
                "runtime_instance": "test-instance-1",
                "target_session": "seat-1",
                "adapter_generation": 7,
                "correlation_id": "l-1",
                "look_handle_id": "h-1",
                "prime_timeout_ms": 0,
            },
        })
    }

    fn look_expect(id: &str, entries: Vec<Value>) -> Value {
        let total = entries.len();
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "correlation_id": "l-1",
                "adapter_generation": 7,
                "entries": entries,
                "entries_total": total,
                "returned_entries_count": total,
                "freshness": "fresh",
                "snapshot_source": "live",
                "stale": false,
                "discontinuity": false,
            },
        })
    }

    fn until_step(
        expect_entries: Vec<Value>,
        valid: Vec<Vec<String>>,
        allow_priming: bool,
    ) -> Value {
        let mut step = json!({
            "timeout_ms": 3000,
            "poll_ms": 5,
            "send": look_send("12"),
            "expect": look_expect("12", expect_entries),
            "valid_intermediate_b64": valid,
        });
        if allow_priming {
            step.as_object_mut()
                .expect("step object")
                .insert("allow_priming".to_string(), json!(true));
        }
        json!({"expect_look_until": step})
    }

    fn transcript(script: String, frames: Vec<Value>) -> Transcript {
        serde_json::from_value(json!({
            "requirement": "Relay reads adapter output through a poll look RPC",
            "capability": "adapter-look-poll",
            "limit": null,
            "description": "look polling pins",
            "adapter_script": "no-op.toml",
            "spawn": {"args": ["-c", script], "env": {}},
            "bind": {
                "expect_hello_subset": {"target_session": "seat-1", "protocol_major": 2, "protocol_minor": 0},
                "hello_result": {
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
                "hello_result_raw": null,
            },
            "frames": frames,
        }))
        .expect("inline transcript parses")
    }

    #[test]
    fn look_poll_strict_cases() {
        // Allocator: zero and above-poll template ids verbatim;
        // only poll-overtaken ids remap, above every prior id.
        let mut alloc = WireAlloc::new();
        assert_eq!(alloc.template_request(0).unwrap(), 0);
        assert_eq!(alloc.template_request(99).unwrap(), 99);
        assert_eq!(alloc.template_request(11).unwrap(), 11);
        assert_eq!(alloc.alloc_poll().unwrap(), 100);
        assert_eq!(alloc.template_request(11).unwrap(), 101);

        let s1 = || seeded(1, S1);
        let s2 = || seeded(2, S2);
        let s3 = || seeded(3, S3);
        let seeds = |id: &str, corr: &str| {
            result_frame(id, corr, vec![s1(), s2()], json!(2))
        };
        let full = |id: &str, corr: &str| {
            result_frame(id, corr, vec![s1(), s2(), s3()], json!(3))
        };
        let run = |script: String, frames: Vec<Value>| {
            run_transcript("sh", &transcript(script, frames))
        };

        // Sparse post-submit prefix at allowlist index 0 converges
        // to the final snapshot (prefix length, not index).
        let detail = run(
            stub_script(&[seeds("1", "poll-1"), full("2", "poll-2")]),
            vec![until_step(
                vec![s1(), s2(), s3()],
                vec![vec![S1.to_string(), S2.to_string()]],
                false,
            )],
        );
        assert!(detail.is_ok(), "sparse prefix must converge: {detail:?}");

        // Priming alone (empty allowlist) keeps polling when opted in.
        let detail = run(
            stub_script(&[
                priming_frame("1", "poll-1", "priming"),
                seeds("2", "poll-2"),
            ]),
            vec![until_step(vec![s1(), s2()], vec![], true)],
        );
        assert!(detail.is_ok(), "priming opt-in must converge: {detail:?}");

        // Priming without opt-in fails on freshness immediately.
        let detail = run(
            stub_script(&[
                priming_frame("1", "poll-1", "priming"),
                seeds("2", "poll-2"),
            ]),
            vec![until_step(vec![s1(), s2()], vec![vec![]], false)],
        )
        .expect_err("priming without opt-in must fail");
        assert!(detail.contains("freshness mismatch"), "detail was {detail}");

        // Fence-shaped stale reply is not priming and fails.
        let detail = run(
            stub_script(&[
                priming_frame("1", "poll-1", "fence_terminalized"),
                seeds("2", "poll-2"),
            ]),
            vec![until_step(vec![s1(), s2()], vec![vec![]], true)],
        )
        .expect_err("fence-shaped reply must fail");
        assert!(detail.contains("freshness mismatch"), "detail was {detail}");

        // Stray frame with a foreign id fails at once, reported.
        let stray = "{\"jsonrpc\":\"2.0\",\"id\":\"999\",\"error\":{\"code\":-32600,\"message\":\"stray\"}}".to_string();
        let detail = run(
            stub_script(&[stray, seeds("1", "poll-1")]),
            vec![until_step(
                vec![s1(), s2()],
                vec![vec![], vec![S1.to_string()]],
                false,
            )],
        )
        .expect_err("stray frame must fail");
        assert!(
            detail.contains("unexpected frame") && detail.contains("999"),
            "detail was {detail}"
        );

        // Typed counts are required on intermediates.
        let bad_count =
            result_frame("1", "poll-1", vec![s1()], json!("invalid"));
        let detail = run(
            stub_script(&[bad_count, seeds("2", "poll-2")]),
            vec![until_step(
                vec![s1(), s2()],
                vec![vec![], vec![S1.to_string()]],
                false,
            )],
        )
        .expect_err("invalid typed count must fail");
        assert!(detail.contains("inconsistent"), "detail was {detail}");

        // Envelope and entry metadata are validated on intermediates.
        let bogus = serde_json::to_string(&json!({
            "jsonrpc": "1.0",
            "id": "1",
            "result": {
                "correlation_id": "poll-1",
                "adapter_generation": 7,
                "entries": [{"kind": "bogus", "seq": 99, "text_b64": S1, "truncated": true}],
                "entries_total": 1,
                "returned_entries_count": 1,
                "freshness": "fresh",
                "snapshot_source": "live",
                "stale": false,
                "discontinuity": false,
            },
        }))
        .expect("frame encodes");
        let detail = run(
            stub_script(&[bogus, seeds("2", "poll-2")]),
            vec![until_step(
                vec![s1(), s2()],
                vec![vec![], vec![S1.to_string()]],
                false,
            )],
        )
        .expect_err("bogus envelope/metadata must fail");
        assert!(detail.contains("envelope mismatch"), "detail was {detail}");
    }
}
