//! Handshake bind: validating the adapter hello and computing the
//! negotiated selection.
//!
//! The adapter initiates with `adapter.handshakeHello`; the supervisor
//! validates every REQUIRED field, enforces the binding triple, checks
//! major equality and minor overlap, validates latency declarations
//! (strict, no silent defaults), resolves limits down, and answers
//! with the assigned instance, generation, selected versions,
//! negotiated limits, and the hydrate snapshot. Any refusal is a
//! typed failure before any operation traffic; a wrong-target hello
//! additionally terminates the child.
//!
//! Pure logic over owned values: no I/O here, so the pipe tests can
//! drive the real adapter binary through these exact functions.

use serde::{Deserialize, Serialize};

use super::config::{
    AdapterProfile, AdapterSupervisorConfig, SUPERVISOR_MINOR_MAX,
    SUPERVISOR_MINOR_MIN, SUPERVISOR_PROTOCOL_MAJOR,
};
use super::failures::TransportFailure;

/// Bootstrap frame bound: until negotiation completes there is no
/// selected limit, so the frozen contract's conservative default
/// applies — 64 KiB. The hello itself must fit inside it; only
/// post-selection traffic may use the negotiated bound.
pub(crate) const BOOTSTRAP_MAX_FRAME_BYTES: u64 = 65_536;

/// The adapter's hello, as the supervisor reads it.
#[derive(Clone, Debug, Deserialize)]
pub struct HelloProposal {
    pub adapter_executable: Option<String>,
    pub adapter_profile: Option<String>,
    pub target_session: Option<String>,
    pub protocol_major: Option<u32>,
    pub supported_minor: Option<MinorWindow>,
    pub limits_proposal: Option<LimitsProposal>,
    pub latency_declarations: Option<std::collections::HashMap<String, u64>>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct MinorWindow {
    pub min_minor: u16,
    pub max_minor: u16,
}

/// The adapter's proposed limits. `None` means the field was absent
/// (default applies per the negotiation table); `Some(0)` is invalid
/// except for `drain_wait_ms`, where 0 means fail immediately.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct LimitsProposal {
    pub max_frame_bytes: Option<u64>,
    pub queue_tx_bytes: Option<u64>,
    pub queue_rx_bytes: Option<u64>,
    pub max_control_pending: Option<u32>,
    pub max_events_per_second: Option<u32>,
    pub window_seconds: Option<u32>,
    pub max_submits_in_flight: Option<u32>,
    pub max_choices_in_flight: Option<u32>,
    pub max_looks_in_flight: Option<u32>,
    pub drain_wait_ms: Option<u64>,
}

/// Post-resolution limits: the single source of truth both sides
/// enforce. Directions follow the perspective rule: each side
/// declares its own TX/RX; the effective supervisor→adapter cap is
/// min(supervisor TX, adapter RX), and conversely.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SelectedLimits {
    pub max_frame_bytes: u64,
    pub queue_tx_bytes: u64,
    pub queue_rx_bytes: u64,
    pub max_control_pending: u32,
    pub max_events_per_second: u32,
    pub window_seconds: u32,
    pub max_submits_in_flight: u32,
    pub max_choices_in_flight: u32,
    pub max_looks_in_flight: u32,
    pub drain_wait_ms: u64,
}

/// The negotiated bind the hello result carries.
#[derive(Clone, Debug)]
pub struct HandshakeSelection {
    pub selected_major: u32,
    pub selected_minor: u16,
    pub negotiated_limits: SelectedLimits,
    /// Per-content-type ack deadlines: declared + margin, checked.
    pub ack_deadlines_ms: std::collections::HashMap<String, u64>,
}

/// Bind decision: either the negotiated selection, or a typed
/// refusal. `terminate_child` is set for wrong-target hellos: the
/// binding is refused AND the process is terminated.
#[derive(Clone, Debug)]
pub enum BindOutcome {
    Bound(HandshakeSelection),
    Refused {
        failure: TransportFailure,
        terminate_child: bool,
    },
}

/// Validates the hello against the supervisor config and the bound
/// target, and computes the negotiated selection. `bound_target` is
/// the target the supervisor launched this instance for — traffic
/// naming any other target is a scope failure with termination.
pub fn evaluate_hello(
    config: &AdapterSupervisorConfig,
    bound_target: &str,
    hello: &HelloProposal,
) -> BindOutcome {
    if let Err(failure) = config.validate() {
        return BindOutcome::Refused {
            failure,
            terminate_child: false,
        };
    }
    // Target first: a wrong-target hello is refused with
    // termination even when every other field also fails. The
    // owner always passes the actually spawned target here, never
    // a caller-supplied string.
    let Some(target) = hello.target_session.as_deref() else {
        return refused(TransportFailure::framing(
            "hello missing target_session",
            None,
        ));
    };
    if target != bound_target {
        return BindOutcome::Refused {
            failure: TransportFailure::scope(
                format!(
                    "hello for target {target:?} through instance bound to {bound_target:?}"
                ),
                None,
            ),
            terminate_child: true,
        };
    }
    let Some(profile_text) = hello.adapter_profile.as_deref() else {
        return refused(TransportFailure::framing(
            "hello missing adapter_profile",
            None,
        ));
    };
    let Some(profile) = AdapterProfile::parse(profile_text) else {
        return refused(TransportFailure::negotiation(
            format!("unknown adapter profile {profile_text:?}"),
            None,
        ));
    };
    if profile != config.profile {
        return refused(TransportFailure::negotiation(
            format!(
                "profile {:?} does not match supervised {:?}",
                profile.name(),
                config.profile.name()
            ),
            None,
        ));
    }
    if hello
        .adapter_executable
        .as_deref()
        .is_none_or(str::is_empty)
    {
        return refused(TransportFailure::framing(
            "hello missing adapter_executable",
            None,
        ));
    }
    let Some(offered_major) = hello.protocol_major else {
        return refused(TransportFailure::framing(
            "hello missing protocol_major",
            None,
        ));
    };
    if offered_major != SUPERVISOR_PROTOCOL_MAJOR {
        return refused(TransportFailure::version_skew(
            format!(
                "major mismatch: offered {offered_major}, supported {}",
                SUPERVISOR_PROTOCOL_MAJOR
            ),
            None,
        ));
    }
    let Some(window) = hello.supported_minor else {
        return refused(TransportFailure::framing(
            "hello missing supported_minor window",
            None,
        ));
    };
    let selected_minor = window.max_minor.min(SUPERVISOR_MINOR_MAX);
    // Contract overlap rule: min of maxes within the overlap. The
    // floor max() is identity while the supervisor floor is 0; kept
    // explicit so a future floor change cannot silently narrow it.
    #[allow(clippy::unnecessary_min_or_max)]
    let floor = window.min_minor.max(SUPERVISOR_MINOR_MIN);
    if selected_minor < floor {
        return refused(TransportFailure::version_skew(
            "minor windows do not overlap; refusing rather than degrading",
            None,
        ));
    }
    let Some(proposal) = hello.limits_proposal.as_ref() else {
        return refused(TransportFailure::framing(
            "hello missing limits_proposal",
            None,
        ));
    };
    let Some(declarations) = hello.latency_declarations.as_ref() else {
        return refused(TransportFailure::latency_declaration(
            "hello missing latency_declarations",
            None,
        ));
    };
    if declarations.is_empty()
        || declarations.values().any(|value| *value == 0)
    {
        return refused(TransportFailure::latency_declaration(
            "latency declarations must be a non-empty map of finite values > 0",
            None,
        ));
    }
    let mut ack_deadlines_ms = std::collections::HashMap::new();
    for (content, declared) in declarations {
        if *declared > config.max_acceptable_latency_ms {
            return refused(TransportFailure::latency_declaration(
                format!(
                    "declared latency {declared}ms for {content:?} exceeds maximum {}ms",
                    config.max_acceptable_latency_ms
                ),
                None,
            ));
        }
        let Some(deadline) = declared.checked_add(config.watchdog_margin_ms)
        else {
            return refused(TransportFailure::latency_declaration(
                format!("deadline overflow for {content:?}"),
                None,
            ));
        };
        ack_deadlines_ms.insert(content.clone(), deadline);
    }
    let negotiated_limits = match resolve_limits(config, proposal) {
        Ok(limits) => limits,
        Err(failure) => return refused(failure),
    };
    BindOutcome::Bound(HandshakeSelection {
        selected_major: SUPERVISOR_PROTOCOL_MAJOR,
        selected_minor,
        negotiated_limits,
        ack_deadlines_ms,
    })
}

fn refused(failure: TransportFailure) -> BindOutcome {
    BindOutcome::Refused {
        failure,
        terminate_child: false,
    }
}

/// Resolves each limit down to the lesser of both sides, applying
/// contract defaults for absent fields and refusing invalid values.
/// Zero is invalid everywhere except `drain_wait_ms`, where 0 means
/// fail immediately.
fn resolve_limits(
    config: &AdapterSupervisorConfig,
    proposal: &LimitsProposal,
) -> Result<SelectedLimits, TransportFailure> {
    let invalid = |field: &str| {
        TransportFailure::negotiation(format!("{field} is invalid"), None)
    };
    let max_frame = proposal.max_frame_bytes.unwrap_or(1_048_576);
    if !(4096..=67_108_864).contains(&max_frame) {
        return Err(invalid("max_frame_bytes"));
    }
    let adapter_tx = proposal.queue_tx_bytes.unwrap_or(16_777_216);
    let adapter_rx = proposal.queue_rx_bytes.unwrap_or(16_777_216);
    if adapter_tx == 0 || adapter_rx == 0 {
        return Err(invalid("queue_tx_bytes/queue_rx_bytes"));
    }
    if adapter_tx > 67_108_864 || adapter_rx > 67_108_864 {
        return Err(invalid("queue_tx_bytes/queue_rx_bytes"));
    }
    let control = proposal.max_control_pending.unwrap_or(32);
    if !(1..=1024).contains(&control) {
        return Err(invalid("max_control_pending"));
    }
    let events = proposal.max_events_per_second.unwrap_or(100);
    if !(1..=10_000).contains(&events) {
        return Err(invalid("max_events_per_second"));
    }
    let window = proposal.window_seconds.unwrap_or(1);
    if !(1..=60).contains(&window) {
        return Err(invalid("window_seconds"));
    }
    let submits = proposal.max_submits_in_flight.unwrap_or(64);
    let choices = proposal.max_choices_in_flight.unwrap_or(16);
    let looks = proposal.max_looks_in_flight.unwrap_or(8);
    if submits == 0 || choices == 0 || looks == 0 {
        return Err(invalid("in-flight caps"));
    }
    let drain = proposal.drain_wait_ms.unwrap_or(config.drain_wait_ms);
    if drain > 10_000 {
        return Err(invalid("drain_wait_ms"));
    }
    Ok(SelectedLimits {
        max_frame_bytes: max_frame.min(config.max_frame_bytes),
        // Perspective rule: effective supervisor→adapter is
        // min(supervisor TX, adapter RX), and conversely.
        queue_tx_bytes: config.queue_tx_bytes.min(adapter_rx),
        queue_rx_bytes: config.queue_rx_bytes.min(adapter_tx),
        max_control_pending: control.min(config.max_control_pending),
        max_events_per_second: events.min(config.max_events_per_second),
        window_seconds: window.min(config.event_window_seconds),
        max_submits_in_flight: submits.min(config.max_submits_in_flight),
        max_choices_in_flight: choices.min(config.max_choices_in_flight),
        max_looks_in_flight: looks.min(config.max_looks_in_flight),
        drain_wait_ms: drain.min(config.drain_wait_ms),
    })
}

/// Validates the hello is the actual handshake request before any
/// field is trusted: JSON-RPC 2.0, the exact handshake method, and
/// a present correlation id. Anything else is a framing refusal,
/// never a proposal.
pub(crate) fn validate_hello_envelope(
    hello: &serde_json::Value,
) -> Result<(), TransportFailure> {
    let version_ok = hello.get("jsonrpc").and_then(|version| version.as_str())
        == Some("2.0");
    let method_ok = hello.get("method").and_then(|method| method.as_str())
        == Some("adapter.handshakeHello");
    let id_ok = hello.get("id").is_some();
    if version_ok && method_ok && id_ok {
        Ok(())
    } else {
        Err(TransportFailure::framing(
            "frame is not the handshake request envelope",
            None,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::super::config::AdapterProfile;
    use super::*;

    fn config() -> AdapterSupervisorConfig {
        AdapterSupervisorConfig::minimal(
            "/bin/agentmux-adapter",
            "alpha",
            AdapterProfile::Acp,
        )
    }

    fn hello() -> HelloProposal {
        HelloProposal {
            adapter_executable: Some("/bin/agentmux-adapter".to_string()),
            adapter_profile: Some("acp".to_string()),
            target_session: Some("alpha".to_string()),
            protocol_major: Some(2),
            supported_minor: Some(MinorWindow {
                min_minor: 0,
                max_minor: 2,
            }),
            limits_proposal: Some(LimitsProposal::default()),
            latency_declarations: Some(
                [("default".to_string(), 5_000)].into_iter().collect(),
            ),
        }
    }

    fn bound(config: &AdapterSupervisorConfig) -> HandshakeSelection {
        match evaluate_hello(config, "alpha", &hello()) {
            BindOutcome::Bound(selection) => selection,
            BindOutcome::Refused { failure, .. } => {
                panic!("hello must bind: {}", failure.reason)
            },
        }
    }

    #[test]
    fn healthy_hello_binds_with_resolved_limits() {
        let selection = bound(&config());
        assert_eq!(selection.selected_major, 2);
        assert_eq!(selection.selected_minor, 2);
        assert_eq!(selection.negotiated_limits.max_submits_in_flight, 64);
        assert_eq!(
            selection.ack_deadlines_ms.get("default"),
            Some(&6_000),
            "deadline is declared + margin",
        );
    }

    #[test]
    fn minor_overlap_selects_min_of_maxes() {
        let mut hello = hello();
        hello.supported_minor = Some(MinorWindow {
            min_minor: 1,
            max_minor: 3,
        });
        match evaluate_hello(&config(), "alpha", &hello) {
            BindOutcome::Bound(selection) => {
                assert_eq!(selection.selected_minor, 2)
            },
            BindOutcome::Refused { failure, .. } => {
                panic!("overlap must bind: {}", failure.reason)
            },
        }
    }

    #[test]
    fn disjoint_minor_refuses_with_skew() {
        let mut hello = hello();
        hello.supported_minor = Some(MinorWindow {
            min_minor: 9,
            max_minor: 9,
        });
        match evaluate_hello(&config(), "alpha", &hello) {
            BindOutcome::Refused {
                failure,
                terminate_child,
            } => {
                assert_eq!(failure.code, "relay.version_skew");
                assert!(failure.is_permanent());
                assert!(!terminate_child);
            },
            BindOutcome::Bound(_) => panic!("disjoint minor must refuse"),
        }
    }

    #[test]
    fn major_mismatch_refuses() {
        let mut hello = hello();
        hello.protocol_major = Some(9);
        match evaluate_hello(&config(), "alpha", &hello) {
            BindOutcome::Refused { failure, .. } => {
                assert_eq!(failure.code, "relay.version_skew")
            },
            BindOutcome::Bound(_) => panic!("major 9 must refuse"),
        }
    }

    #[test]
    fn wrong_target_refuses_and_terminates() {
        let mut hello = hello();
        hello.target_session = Some("beta".to_string());
        match evaluate_hello(&config(), "alpha", &hello) {
            BindOutcome::Refused {
                failure,
                terminate_child,
            } => {
                assert_eq!(failure.code, "relay.scope");
                assert!(terminate_child);
            },
            BindOutcome::Bound(_) => panic!("wrong target must refuse"),
        }
    }

    #[test]
    fn wrong_target_wins_over_bad_profile() {
        // Target is checked first: even a simultaneously broken
        // hello still refuses as scope with termination.
        let mut hello = hello();
        hello.target_session = Some("beta".to_string());
        hello.adapter_profile = Some("tmux".to_string());
        match evaluate_hello(&config(), "alpha", &hello) {
            BindOutcome::Refused {
                failure,
                terminate_child,
            } => {
                assert_eq!(failure.code, "relay.scope");
                assert!(terminate_child);
            },
            BindOutcome::Bound(_) => panic!("wrong target must refuse"),
        }
    }

    #[test]
    fn missing_executable_refuses() {
        let mut hello = hello();
        hello.adapter_executable = None;
        match evaluate_hello(&config(), "alpha", &hello) {
            BindOutcome::Refused { failure, .. } => {
                assert_eq!(failure.code, "relay.framing");
            },
            BindOutcome::Bound(_) => {
                panic!("missing executable must refuse")
            },
        }
    }

    #[test]
    fn unknown_profile_refuses() {
        let mut hello = hello();
        hello.adapter_profile = Some("tmux".to_string());
        match evaluate_hello(&config(), "alpha", &hello) {
            BindOutcome::Refused { failure, .. } => {
                assert_eq!(failure.code, "relay.negotiation")
            },
            BindOutcome::Bound(_) => panic!("unknown profile must refuse"),
        }
    }

    #[test]
    fn missing_latency_declarations_refuse() {
        let mut hello = hello();
        hello.latency_declarations = Some(Default::default());
        match evaluate_hello(&config(), "alpha", &hello) {
            BindOutcome::Refused { failure, .. } => {
                assert_eq!(
                    failure.code,
                    "relay.validation_latency_declaration"
                )
            },
            BindOutcome::Bound(_) => panic!("empty declarations refuse"),
        }
    }

    #[test]
    fn excessive_latency_refuses() {
        let mut hello = hello();
        hello.latency_declarations =
            Some([("default".to_string(), u64::MAX)].into_iter().collect());
        match evaluate_hello(&config(), "alpha", &hello) {
            BindOutcome::Refused { failure, .. } => {
                assert_eq!(
                    failure.code,
                    "relay.validation_latency_declaration"
                )
            },
            BindOutcome::Bound(_) => panic!("excessive latency refuses"),
        }
    }

    #[test]
    fn limits_resolve_down_per_side() {
        let mut hello = hello();
        hello.limits_proposal = Some(LimitsProposal {
            max_submits_in_flight: Some(8),
            ..LimitsProposal::default()
        });
        let selection = match evaluate_hello(&config(), "alpha", &hello) {
            BindOutcome::Bound(selection) => selection,
            BindOutcome::Refused { failure, .. } => {
                panic!("must bind: {}", failure.reason)
            },
        };
        assert_eq!(selection.negotiated_limits.max_submits_in_flight, 8);
    }

    #[test]
    fn zero_inflight_cap_in_proposal_refuses() {
        let mut hello = hello();
        hello.limits_proposal = Some(LimitsProposal {
            max_choices_in_flight: Some(0),
            ..LimitsProposal::default()
        });
        match evaluate_hello(&config(), "alpha", &hello) {
            BindOutcome::Refused { failure, .. } => {
                assert_eq!(failure.code, "relay.negotiation")
            },
            BindOutcome::Bound(_) => panic!("zero cap must refuse"),
        }
    }
}
