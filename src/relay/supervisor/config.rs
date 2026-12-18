//! Executable adapter configuration and its validation.
//!
//! One supervised adapter is one config: the executable to launch,
//! the target session it serves, the adapter profile it speaks, and
//! every timeout and bound the supervisor enforces. Ranges and
//! defaults are the contract's negotiation table; validation rejects
//! out-of-range knobs with typed negotiation failures before any
//! child exists.

use super::failures::TransportFailure;

/// Which adapter profile the child speaks. Closed: extension needs a
/// contract revision, never a smuggled string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdapterProfile {
    Acp,
    Generic,
}

impl AdapterProfile {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text {
            "acp" => Some(Self::Acp),
            "generic" => Some(Self::Generic),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Acp => "acp",
            Self::Generic => "generic",
        }
    }
}

/// Supervisor protocol major this relay speaks. Binding requires
/// major equality; the number follows the frozen contract's current
/// revision as implemented by the reference adapter.
pub const SUPERVISOR_PROTOCOL_MAJOR: u32 = 2;
/// Supervisor-supported minor window (inclusive).
pub const SUPERVISOR_MINOR_MIN: u16 = 0;
pub const SUPERVISOR_MINOR_MAX: u16 = 2;

/// Everything the supervisor needs to launch and bound one adapter.
#[derive(Clone, Debug)]
pub struct AdapterSupervisorConfig {
    /// Adapter executable path, exactly as launched.
    pub executable: String,
    /// Extra argv after argv[0]; the target/session flags are added
    /// by the supervisor, never taken from here.
    pub args: Vec<String>,
    /// Extra environment for the child.
    pub env: Vec<(String, String)>,
    /// Target session this instance serves. Single-target scope:
    /// traffic naming any other target through this instance is a
    /// typed scope failure.
    pub target_session: String,
    /// Adapter profile the child speaks.
    pub profile: AdapterProfile,
    /// Whether Positive cessation additionally requires the
    /// payload sweep. Set for deployments whose payloads may
    /// daemonize out of the process group while shedding every
    /// inherited fd (tmux/pty transports): group signals cannot
    /// reach a pre-escaped payload, so the four conjuncts alone
    /// could certify a false Positive. Cooperative deployments
    /// leave this unset and keep the four-conjunct rule.
    pub payload_sweep_required: bool,
    /// Handshake deadline, ms. Contract: 1000..=120000, default 30000.
    pub handshake_timeout_ms: u64,
    /// Liveness expiry, ms. Contract: 5000..=600000, default 60000.
    /// Expiry routes to the fence path, never to silent continuation.
    pub peer_liveness_timeout_ms: u64,
    /// Watchdog margin added to declared ack latency, ms. Required
    /// > 0: a zero margin is a refusal, not a tight deadline.
    pub watchdog_margin_ms: u64,
    /// Refuse bindings whose declared latency exceeds this, ms.
    pub max_acceptable_latency_ms: u64,
    /// Operator-configured ceiling for human-paced choice waits, ms.
    /// `None` means waits resolve only by decision or invalidation.
    pub wait_ceiling_ms: Option<u64>,
    /// In-flight caps, resolved down against the adapter proposal.
    /// Zero is invalid, never unlimited.
    pub max_submits_in_flight: u32,
    pub max_choices_in_flight: u32,
    pub max_looks_in_flight: u32,
    /// Frame and queue caps. Queue zero is invalid, never unbounded.
    pub max_frame_bytes: u64,
    pub queue_tx_bytes: u64,
    pub queue_rx_bytes: u64,
    pub max_control_pending: u32,
    pub max_events_per_second: u32,
    pub event_window_seconds: u32,
    pub drain_wait_ms: u64,
    /// Retained persist write-ids per namespace; exhaustion refuses
    /// further persists, never evicts live ids silently.
    pub max_retained_write_ids: u32,
}

impl AdapterSupervisorConfig {
    /// Minimal config: executable + target + profile, every knob at
    /// its contract default. Callers tighten from here.
    pub fn minimal(
        executable: impl Into<String>,
        target_session: impl Into<String>,
        profile: AdapterProfile,
    ) -> Self {
        Self {
            executable: executable.into(),
            args: Vec::new(),
            env: Vec::new(),
            target_session: target_session.into(),
            profile,
            payload_sweep_required: false,
            handshake_timeout_ms: 30_000,
            peer_liveness_timeout_ms: 60_000,
            watchdog_margin_ms: 1_000,
            max_acceptable_latency_ms: 300_000,
            wait_ceiling_ms: None,
            max_submits_in_flight: 64,
            max_choices_in_flight: 16,
            max_looks_in_flight: 8,
            max_frame_bytes: 1_048_576,
            queue_tx_bytes: 16_777_216,
            queue_rx_bytes: 16_777_216,
            max_control_pending: 32,
            max_events_per_second: 100,
            event_window_seconds: 1,
            drain_wait_ms: 250,
            max_retained_write_ids: 1024,
        }
    }

    /// Profile parsed from the closed vocabulary, for callers holding
    /// the raw string.
    pub fn parse_profile(text: &str) -> Option<AdapterProfile> {
        AdapterProfile::parse(text)
    }

    pub fn profile_name(&self) -> &'static str {
        self.profile.name()
    }

    /// Rejects out-of-range knobs with typed negotiation failures
    /// before any child exists. Ranges are the contract table.
    pub fn validate(&self) -> Result<(), TransportFailure> {
        if self.executable.is_empty() {
            return Err(TransportFailure::launch_permanent(
                "adapter executable is empty",
                None,
            ));
        }
        if self.target_session.is_empty() {
            return Err(TransportFailure::binding(
                "target session is empty",
                None,
            ));
        }
        Self::check_range(
            "handshake_timeout_ms",
            self.handshake_timeout_ms as u128,
            1_000,
            120_000,
        )?;
        Self::check_range(
            "peer_liveness_timeout_ms",
            self.peer_liveness_timeout_ms as u128,
            5_000,
            600_000,
        )?;
        if self.watchdog_margin_ms == 0 {
            return Err(TransportFailure::negotiation(
                "watchdog_margin_ms of 0 is invalid; margin is required > 0",
                None,
            ));
        }
        for (name, value) in [
            ("max_submits_in_flight", self.max_submits_in_flight as u64),
            ("max_choices_in_flight", self.max_choices_in_flight as u64),
            ("max_looks_in_flight", self.max_looks_in_flight as u64),
        ] {
            if value == 0 {
                return Err(TransportFailure::negotiation(
                    format!("{name} of 0 is invalid, not unlimited"),
                    None,
                ));
            }
        }
        Self::check_range(
            "max_frame_bytes",
            self.max_frame_bytes as u128,
            4_096,
            67_108_864,
        )?;
        for name in ["queue_tx_bytes", "queue_rx_bytes"] {
            let value = if name == "queue_tx_bytes" {
                self.queue_tx_bytes
            } else {
                self.queue_rx_bytes
            };
            if value == 0 {
                return Err(TransportFailure::negotiation(
                    format!("{name} of 0 is invalid, never unbounded"),
                    None,
                ));
            }
        }
        Self::check_range(
            "max_control_pending",
            self.max_control_pending as u128,
            1,
            1024,
        )?;
        Self::check_range(
            "max_events_per_second",
            self.max_events_per_second as u128,
            1,
            10_000,
        )?;
        Self::check_range(
            "event_window_seconds",
            self.event_window_seconds as u128,
            1,
            60,
        )?;
        Self::check_range(
            "drain_wait_ms",
            self.drain_wait_ms as u128,
            0,
            10_000,
        )?;
        if self.max_retained_write_ids == 0 {
            return Err(TransportFailure::negotiation(
                "max_retained_write_ids of 0 would refuse every persist",
                None,
            ));
        }
        Ok(())
    }

    fn check_range(
        name: &str,
        value: u128,
        min: u128,
        max: u128,
    ) -> Result<(), TransportFailure> {
        if (min..=max).contains(&value) {
            Ok(())
        } else {
            Err(TransportFailure::negotiation(
                format!("{name} of {value} lies outside {min}..={max}"),
                None,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> AdapterSupervisorConfig {
        AdapterSupervisorConfig::minimal(
            "/bin/agentmux-adapter",
            "alpha",
            AdapterProfile::Acp,
        )
    }

    #[test]
    fn minimal_config_validates() {
        assert!(config().validate().is_ok());
    }

    #[test]
    fn empty_executable_is_launch_permanent() {
        let mut config = config();
        config.executable.clear();
        let failure = config.validate().expect_err("empty executable refuses");
        assert_eq!(failure.code, "relay.launch_permanent");
        assert!(failure.is_permanent());
    }

    #[test]
    fn empty_target_is_binding_failure() {
        let mut config = config();
        config.target_session.clear();
        let failure = config.validate().expect_err("empty target refuses");
        assert_eq!(failure.code, "relay.binding");
    }

    #[test]
    fn zero_margin_refuses() {
        let mut config = config();
        config.watchdog_margin_ms = 0;
        let failure = config.validate().expect_err("zero margin refuses");
        assert_eq!(failure.code, "relay.negotiation");
    }

    #[test]
    fn zero_inflight_cap_refuses() {
        let mut config = config();
        config.max_submits_in_flight = 0;
        assert!(config.validate().is_err());
    }

    #[test]
    fn zero_queue_cap_refuses() {
        let mut config = config();
        config.queue_tx_bytes = 0;
        assert!(config.validate().is_err());
    }

    #[test]
    fn handshake_timeout_out_of_range_refuses() {
        let mut low = config();
        low.handshake_timeout_ms = 999;
        assert!(low.validate().is_err());
        let mut high = config();
        high.handshake_timeout_ms = 120_001;
        assert!(high.validate().is_err());
    }

    #[test]
    fn profile_vocabulary_is_closed() {
        assert_eq!(
            AdapterSupervisorConfig::parse_profile("acp"),
            Some(AdapterProfile::Acp)
        );
        assert_eq!(
            AdapterSupervisorConfig::parse_profile("generic"),
            Some(AdapterProfile::Generic)
        );
        assert_eq!(
            AdapterSupervisorConfig::parse_profile("tmux"),
            None,
            "extension needs a contract revision",
        );
    }
}
