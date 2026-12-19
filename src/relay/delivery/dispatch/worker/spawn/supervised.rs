//! Supervised adapter lifecycle host for delivery workers:
//! one supervisor instance (one resume store) across a target's
//! generations — launch/bind once, then retire/admit per
//! generation, with the bound generation shared as the wire
//! transport's traffic channel.

use std::sync::Arc;
use std::time::Duration;

use crate::configuration::BundleMember;
use crate::relay::delivery::fence::FenceVerdict;
use crate::relay::supervisor::bound::channel::BoundChannel;
use crate::relay::supervisor::{
    BindRefusal, BoundAdapter, RetiredAdapter, Supervisor, TransportFailure,
};
use crate::relay::{RelayError, relay_error};
use crate::transports::{AdapterChannel, build_supervisor_config};

/// Lifecycle host for one target's supervised adapter generations:
/// one supervisor instance (one resume store) across the worker's
/// replacements — launch/bind once, then retire/admit per
/// generation. Traffic over the supervisor pipe is a named
/// follow-on; this host owns launch, bind, fence, and resume
/// continuity only, and delivery traffic keeps its existing
/// transport path until that follow-on lands.
///
/// Activated: generation build constructs this host (launch or
/// admit) and the wire transport over its channel — and never
/// the in-process transport for the same target. The exclusive
/// branch is the single-owner guarantee; the pre-activation
/// shadow-spawn shape (host beside in-process driver) is gone.
pub(crate) struct SupervisedHost {
    supervisor: Supervisor,
    pub(super) bound: Option<Arc<BoundAdapter>>,
    pub(super) retired: Option<RetiredAdapter>,
    grace: Duration,
}

/// Launch failure carrying the retained host on uncertain
/// cleanup: the handle (and its supervisor) survive so the
/// caller attempts a recovery retire before surfacing instead
/// of dropping the only recovery path into the void.
pub(crate) enum HostLaunchFailure {
    Relay(RelayError),
    Uncertain {
        host: Box<SupervisedHost>,
        error: RelayError,
    },
}

impl SupervisedHost {
    fn launch(member: &BundleMember) -> Result<Self, HostLaunchFailure> {
        let config = build_supervisor_config(member).map_err(|error| {
            HostLaunchFailure::Relay(relay_error(
                "runtime_transport_startup_failed",
                error.reason.as_str(),
                Some(serde_json::json!({
                    "target_session": member.id,
                    "code": error.code,
                    "details": error.details,
                })),
            ))
        })?;
        Self::launch_with_config(config)
    }

    pub(super) fn launch_with_config(
        config: crate::relay::AdapterSupervisorConfig,
    ) -> Result<Self, HostLaunchFailure> {
        let target = config.target_session.clone();
        let grace = Duration::from_millis(config.handshake_timeout_ms);
        let supervisor = Supervisor::new(config).map_err(|failure| {
            HostLaunchFailure::Relay(failure_to_relay(&target, &failure))
        })?;
        let bound = match supervisor.launch_and_bind() {
            Ok(bound) => bound,
            Err(BindRefusal::UncertainCleanup { reason, handle }) => {
                // Retain handle + supervisor for the caller's
                // recovery retire attempt.
                let host = Self {
                    supervisor,
                    bound: Some(Arc::new(*handle)),
                    retired: None,
                    grace,
                };
                return Err(HostLaunchFailure::Uncertain {
                    host: Box::new(host),
                    error: relay_error(
                        "relay.adapter_uncertain_cleanup",
                        reason.as_str(),
                        Some(serde_json::json!({
                            "target_session": target,
                        })),
                    ),
                });
            },
            Err(refusal) => {
                return Err(HostLaunchFailure::Relay(refusal_to_relay(
                    &target, refusal,
                )));
            },
        };
        Ok(Self {
            supervisor,
            bound: Some(Arc::new(bound)),
            retired: None,
            grace,
        })
    }

    pub(super) fn admit(&mut self) -> Result<(), BindRefusal> {
        let Some(proof) = self.retired.take() else {
            return Err(BindRefusal::Refused(TransportFailure::binding(
                "supervised host has no retired proof to admit on",
                None,
            )));
        };
        match self.supervisor.admit_replacement(&proof) {
            Ok(bound) => {
                self.bound = Some(Arc::new(bound));
                Ok(())
            },
            Err(BindRefusal::UncertainCleanup { reason, handle }) => {
                // Retain the uncertain handle for a recovery
                // retire (see launch_with_config); the proof
                // stays restored for the retry after recovery.
                self.bound = Some(Arc::new(*handle));
                self.retired = Some(proof);
                Err(BindRefusal::Refused(TransportFailure::shutdown(format!(
                    "uncertain cleanup during admit: {reason}"
                ))))
            },
            Err(refusal) => {
                self.retired = Some(proof);
                Err(refusal)
            },
        }
    }

    /// Retires the bound generation under its supervisor: fence,
    /// sweep where required, and the verdict. Positive only.
    pub(in crate::relay::delivery::dispatch::worker) fn retire(
        &mut self,
    ) -> bool {
        let Some(bound) = self.bound.take() else {
            return matches!(
                self.retired.as_ref().map(|proof| proof.verdict()),
                Some(FenceVerdict::Positive)
            );
        };
        let positive = match self.supervisor.retire(&bound, self.grace) {
            Ok(proof) => {
                let positive =
                    matches!(proof.verdict(), FenceVerdict::Positive);
                self.retired = Some(proof);
                positive
            },
            Err(_) => false,
        };
        self.bound = Some(bound);
        positive
    }

    pub(in crate::relay::delivery::dispatch::worker) fn unswept_payload_pids(
        &self,
    ) -> Vec<u32> {
        self.bound
            .as_ref()
            .map_or_else(Vec::new, |bound| bound.unswept_payload_pids())
    }

    /// The traffic channel over the currently bound generation.
    /// `None` between retire and admit (no live generation).
    pub(super) fn channel(&self) -> Option<Arc<dyn AdapterChannel>> {
        self.bound.as_ref().map(|bound| {
            Arc::new(BoundChannel(Arc::clone(bound)))
                as Arc<dyn AdapterChannel>
        })
    }
}

/// Retires a supervised host if one is present; absence is
/// positive (nothing to fence).
pub(crate) fn retire_supervised(host: &mut Option<SupervisedHost>) -> bool {
    match host.as_mut() {
        Some(host) => host.retire(),
        None => true,
    }
}

fn failure_to_relay(target: &str, failure: &TransportFailure) -> RelayError {
    relay_error(
        failure.code.as_str(),
        failure.reason.as_str(),
        Some(serde_json::json!({
            "target_session": target,
            "code": failure.code,
            "details": failure.details,
        })),
    )
}

fn refusal_to_relay(target: &str, refusal: BindRefusal) -> RelayError {
    match refusal {
        BindRefusal::Refused(failure) => failure_to_relay(target, &failure),
        BindRefusal::HelloTimeout => relay_error(
            "relay.adapter_hello_timeout",
            "supervised adapter did not complete its handshake",
            Some(serde_json::json!({ "target_session": target })),
        ),
        BindRefusal::Lost(reason) => relay_error(
            "relay.adapter_lost",
            reason.as_str(),
            Some(serde_json::json!({ "target_session": target })),
        ),
        BindRefusal::PingFailed(reason) => relay_error(
            "relay.adapter_ping_failed",
            reason.as_str(),
            Some(serde_json::json!({ "target_session": target })),
        ),
        BindRefusal::Occupied(reason) => relay_error(
            "relay.adapter_occupied",
            reason.as_str(),
            Some(serde_json::json!({ "target_session": target })),
        ),
        BindRefusal::UncertainCleanup { reason, handle } => {
            // Defensive: production launch/admit paths retain
            // the handle in the host and attempt a recovery
            // retire before mapping (see HostLaunchFailure), so
            // this arm should be unreachable there. Dropping
            // here still terminates the child best-effort via
            // the handle's Drop; the typed refusal reaches the
            // triggering task.
            drop(handle);
            relay_error(
                "relay.adapter_uncertain_cleanup",
                reason.as_str(),
                Some(serde_json::json!({ "target_session": target })),
            )
        },
    }
}

/// Outcome of one launch/admit attempt inside the blocking
/// closure. `Retained` carries the host back when its recovery
/// retire still ended unproven: the caller parks it in the
/// delivery context's recovery custody so the next election
/// re-enters through the same supervisor (FailedStop latch
/// intact) instead of starting a fresh one beside a possibly
/// live predecessor.
enum GateOutcome {
    Ready(SupervisedHost),
    FailedClean(RelayError),
    FailedRetained {
        host: SupervisedHost,
        error: RelayError,
    },
}

/// Launches (first generation) or admits (replacement) the
/// supervised host for `member`, off the async runtime: spawn and
/// handshake are blocking calls with their own bounds. On an
/// unproven-cessation outcome the host is retained in delivery
/// recovery custody under `key` before the typed error surfaces.
pub(crate) async fn launch_or_admit_supervised(
    existing: Option<SupervisedHost>,
    member: &BundleMember,
    delivery: &Arc<crate::relay::delivery::DeliveryContext>,
    key: &crate::relay::delivery::async_worker::AsyncWorkerKey,
) -> Result<Option<SupervisedHost>, RelayError> {
    if member.adapter.is_none() {
        return Ok(None);
    }
    // Reserve the target BEFORE any spawn: from here until a
    // proven cessation the ownership claim is visible to
    // lifecycle/startup decisions, so a profile change landing
    // mid-launch cannot create a legacy payload beside the
    // starting adapter. A legacy-held target refuses typed
    // here — spawning would dual-own it.
    let claim_token: Option<u64> =
        match delivery.claim_supervised_ownership(key) {
            crate::relay::delivery::context::OwnershipClaim::Attempt(token) => {
                Some(token)
            },
            crate::relay::delivery::context::OwnershipClaim::Committed => None,
            crate::relay::delivery::context::OwnershipClaim::AttemptOutstanding
            | crate::relay::delivery::context::OwnershipClaim::Denied => {
                return Err(relay_error(
                    "relay.supervised_ownership_conflict",
                    "target ownership is outstanding or legacy-held;                      supervised launch refused until custody ends",
                    Some(serde_json::json!({
                        "target_session": member.id,
                    })),
                ));
            },
        };
    let member = member.clone();
    let target = member.id.clone();
    let delivery_gate = Arc::clone(delivery);
    let key_gate = key.clone();
    let claim_token_gate = claim_token;
    let joined = tokio::task::spawn_blocking(move || match existing {
        Some(mut host) => match host.admit() {
            Ok(()) => GateOutcome::Ready(host),
            Err(refusal) => {
                let error = refusal_to_relay(&member.id, refusal);
                // Uncertain admit retains its handle in the
                // host (see admit): attempt the recovery retire
                // before surfacing instead of discarding it.
                // Proven cessation clears the ownership claim;
                // unproven retains custody (claim re-asserted by
                // the retain on the async side).
                if host.bound.is_some() {
                    if host.retire() {
                        if let Some(token) = claim_token_gate {
                            delivery_gate
                                .release_supervised_attempt(&key_gate, token);
                        }
                        return GateOutcome::FailedClean(error);
                    }
                    return GateOutcome::FailedRetained { host, error };
                }
                GateOutcome::FailedClean(error)
            },
        },
        None => match SupervisedHost::launch(&member) {
            Ok(host) => GateOutcome::Ready(host),
            Err(HostLaunchFailure::Uncertain { mut host, error }) => {
                // Recovery retire attempt on the retained
                // handle before surfacing (see launch).
                if host.retire() {
                    if let Some(token) = claim_token_gate {
                        delivery_gate
                            .release_supervised_attempt(&key_gate, token);
                    }
                    GateOutcome::FailedClean(error)
                } else {
                    GateOutcome::FailedRetained { host: *host, error }
                }
            },
            Err(HostLaunchFailure::Relay(error)) => {
                GateOutcome::FailedClean(error)
            },
        },
    })
    .await;
    match joined {
        Ok(GateOutcome::Ready(host)) => {
            // Commit this attempt to custody: from here the
            // claim clears only on proven cessation, never on a
            // stale attempt's cleanup.
            if let Some(token) = claim_token {
                delivery.commit_supervised_ownership(key, token);
            }
            Ok(Some(host))
        },
        Ok(GateOutcome::FailedClean(error)) => {
            // Proven-clean startup refusal (config error, or a
            // recovery retire that proved cessation inside the
            // closure): release THIS attempt's reservation so a
            // later election may re-claim — no payload was left
            // live, and a newer attempt's claim is untouched.
            if let Some(token) = claim_token {
                delivery.release_supervised_attempt(key, token);
            }
            Err(error)
        },
        Ok(GateOutcome::FailedRetained { host, error }) => {
            delivery.retain_supervised_host(key.clone(), host);
            Err(error)
        },
        Err(join_error) => Err(relay_error(
            "runtime_transport_startup_failed",
            "supervised adapter launch panicked",
            Some(serde_json::json!({
                "target_session": target,
                "details": join_error.to_string(),
            })),
        )),
    }
}
