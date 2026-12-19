//! `AdapterChannel` implementation over a bound generation.
//!
//! The wire transport speaks only the transports-layer channel
//! vocabulary; every mapping here is field-for-field between the
//! supervisor traffic types and the contract channel types, with
//! typed failures converted through the existing supervisor
//! failure shape. No semantics live in the mapping: deadlines,
//! bounded triggers, and routing are the traffic core's.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::transports::{
    AdapterChannel, ChannelChoiceHandler, ChannelChoiceOption,
    ChannelChoiceOutcome, ChannelChoiceRequest, ChannelLookEntry,
    ChannelLookFreshness, ChannelLookSnapshot, ChannelLookSource,
    ChannelSubmitMember, ChannelSubmitOutcome, TransportError,
};

use super::BoundAdapter;
use super::traffic::{
    ChoiceOutcome, ChoiceRequest, LookFreshness, LookSnapshot, LookSource,
    SubmitMember, SubmitOutcome, TrafficFailure,
};

/// Shared channel handle over one bound generation. The host
/// owns the `Arc<BoundAdapter>` for lifecycle (retire/admit);
/// the wire transport holds this wrapper for traffic. Both
/// reach the same interior-locked generation.
pub(crate) struct BoundChannel(pub(crate) Arc<BoundAdapter>);

impl AdapterChannel for BoundChannel {
    fn submit(
        &self,
        members: &[ChannelSubmitMember],
        correlation_id: &str,
        deadline: Option<Instant>,
    ) -> Result<ChannelSubmitOutcome, TransportError> {
        let mapped: Vec<SubmitMember> = members
            .iter()
            .map(|member| SubmitMember {
                message_id: member.message_id.clone(),
                content_type: member.content_type.clone(),
                payload: member.payload.clone(),
            })
            .collect();
        self.0
            .submit(&mapped, correlation_id, deadline)
            .map(map_submit_outcome)
            .map_err(|failure| failure.transport_error(&self.0.target))
    }

    fn look(
        &self,
        correlation_id: &str,
        lines: Option<u32>,
        offset: Option<u64>,
        prime_timeout_ms: u64,
        deadline: Instant,
    ) -> Result<ChannelLookSnapshot, TransportError> {
        self.0
            .look(correlation_id, lines, offset, prime_timeout_ms, deadline)
            .map(map_look_snapshot)
            .map_err(|failure| failure.transport_error(&self.0.target))
    }

    fn fence_generation(&self) {
        self.0.fence_generation();
    }

    fn terminate_generation(&self) {
        self.0.terminate();
    }

    fn generation_ceased(&self) -> bool {
        self.0.generation_ceased()
    }

    fn generation_exited(&self) -> bool {
        self.0.has_exited() == Some(true) && self.0.traffic.disconnected()
    }

    fn fenced(&self) -> bool {
        self.0.fence_handle().is_fenced()
    }

    fn reachable(&self) -> bool {
        self.0.traffic.started()
            && !self.0.traffic.disconnected()
            && self.0.has_exited() != Some(true)
    }

    fn content_types(&self) -> Vec<String> {
        self.0.traffic.declared_content_types()
    }

    fn look_window(&self) -> Duration {
        self.0.traffic.max_ack_window()
    }

    fn set_choice_handler(&self, handler: ChannelChoiceHandler) {
        self.0
            .set_choice_handler(Arc::new(move |request: ChoiceRequest| {
                let outcome = handler(ChannelChoiceRequest {
                    correlation_id: request.correlation_id.clone(),
                    message_id: request.message_id.clone(),
                    target_session: request.target_session.clone(),
                    decider_sessions: request.decider_sessions.clone(),
                    title: request.title.clone(),
                    species: request.species.clone(),
                    details: request.details.clone(),
                    options: request
                        .options
                        .iter()
                        .map(|option| ChannelChoiceOption {
                            option_id: option.option_id.clone(),
                            name: option.name.clone(),
                            species: option.species.clone(),
                        })
                        .collect(),
                });
                match outcome {
                    ChannelChoiceOutcome::Chosen {
                        option_id,
                        decided_by,
                    } => ChoiceOutcome::Chosen {
                        option_id,
                        decided_by,
                    },
                    ChannelChoiceOutcome::Cancelled {
                        decided_by,
                        reason_code,
                        reason,
                    } => ChoiceOutcome::Cancelled {
                        decided_by,
                        reason_code,
                        reason,
                    },
                }
            }));
    }
}

fn map_submit_outcome(outcome: SubmitOutcome) -> ChannelSubmitOutcome {
    match outcome {
        SubmitOutcome::Submitted => ChannelSubmitOutcome::Submitted,
        SubmitOutcome::RefusedBusy => ChannelSubmitOutcome::RefusedBusy,
        SubmitOutcome::TransportUnavailable => {
            ChannelSubmitOutcome::TransportUnavailable
        },
        SubmitOutcome::SubmissionUnknown { evidence_basis } => {
            ChannelSubmitOutcome::SubmissionUnknown { evidence_basis }
        },
    }
}

fn map_look_snapshot(snapshot: LookSnapshot) -> ChannelLookSnapshot {
    ChannelLookSnapshot {
        entries: snapshot
            .entries
            .into_iter()
            .map(|entry| ChannelLookEntry {
                kind: entry.kind,
                seq: entry.seq,
                text_base64: entry.text_base64,
                truncated: entry.truncated,
                entry_meta: entry.entry_meta,
            })
            .collect(),
        entries_total: snapshot.entries_total,
        returned_entries_count: snapshot.returned_entries_count,
        freshness: match snapshot.freshness {
            LookFreshness::Fresh => ChannelLookFreshness::Fresh,
            LookFreshness::Stale => ChannelLookFreshness::Stale,
            LookFreshness::Initializing => ChannelLookFreshness::Initializing,
        },
        source: match snapshot.source {
            LookSource::Live => ChannelLookSource::Live,
            LookSource::Cache => ChannelLookSource::Cache,
            LookSource::Synthetic => ChannelLookSource::Synthetic,
            LookSource::None => ChannelLookSource::None,
        },
        stale: snapshot.stale,
        discontinuity: snapshot.discontinuity,
        stale_reason_code: snapshot.stale_reason_code,
        snapshot_age_ms: snapshot.snapshot_age_ms,
    }
}

impl TrafficFailure {
    fn transport_error(&self, target: &str) -> TransportError {
        let failure = self.to_transport_failure(target);
        TransportError {
            code: failure.code,
            reason: failure.reason,
            details: failure.details,
        }
    }
}
