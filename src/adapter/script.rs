//! Fixture-script interpreter driving scripted turns.
//!
//! Turns follow a TOML fixture script: lifecycle events, scripted
//! `requestChoice` raises, acks per the trichotomy, snapshots for look
//! polls, and virtual-clock advances. Scripted `transport_ack` evidence
//! models a fake agent effect boundary and is not proof that any real
//! agent accepted input.

use serde::Deserialize;

use super::backend::{
    ChoiceOptionSpec, ChoiceRequestSpec, EffectBoundary, LiveEntry,
    SnapshotPoll, SubmitMember, SubmitTurn,
};
use super::submit::OutcomeLiteral;

/// Scripted ack selection per turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptedAck {
    Submitted,
    RefusedBusy,
    TransportUnavailable,
    SubmissionUnknown,
}

impl ScriptedAck {
    /// Maps the scripted selection to the contract outcome literal.
    #[must_use]
    pub fn as_outcome(&self) -> OutcomeLiteral {
        match self {
            Self::Submitted => OutcomeLiteral::Submitted,
            Self::RefusedBusy => OutcomeLiteral::RefusedBusy,
            Self::TransportUnavailable => OutcomeLiteral::TransportUnavailable,
            Self::SubmissionUnknown => OutcomeLiteral::SubmissionUnknown,
        }
    }
}

/// One scripted choice raised during a turn.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ScriptedOption {
    pub option_id: String,
    pub name: String,
    pub species: String,
}

/// One scripted choice raised during a turn.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ScriptedChoice {
    pub title: String,
    pub species: String,
    #[serde(default)]
    pub details: String,
    #[serde(default)]
    pub deciders: Vec<String>,
    pub options: Vec<ScriptedOption>,
}

/// One scripted turn, keyed by the correlation the supervisor sends.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ScriptedTurn {
    pub correlation: String,
    pub ack: ScriptedAck,
    #[serde(default)]
    pub choices: Vec<ScriptedChoice>,
}

/// One scripted snapshot answering look polls for a target.
/// Freshness is derived, never scripted: an available scripted
/// snapshot renders fresh; priming and absent snapshots render stale.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ScriptedSnapshot {
    pub target: String,
    #[serde(default)]
    pub entries: Vec<ScriptedEntry>,
    /// Milliseconds after the target's first poll when the snapshot
    /// becomes available. Zero (the default) answers fresh immediately;
    /// a nonzero delay answers stale-tagged priming until the delay
    /// elapses. Never blocks the run loop: fence, cancel, ack, and
    /// choice traffic keep flowing while a snapshot is priming, which
    /// a blocking prime-wait could not honor.
    #[serde(default)]
    pub delay_ms: u64,
}

/// One scripted snapshot entry; text is literal (base64 at render).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ScriptedEntry {
    pub kind: String,
    pub seq: u64,
    pub text: String,
    #[serde(default)]
    pub truncated: bool,
}

/// One scripted lifecycle event to emit.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ScriptedEvent {
    pub kind: String,
    pub code: String,
}

/// Virtual-clock schedule: advances applied to the injected clock in
/// trace order. Timeouts expire only on these events.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct ScriptedClock {
    #[serde(default)]
    pub advances_ms: Vec<u64>,
}

/// A parsed fixture script.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Script {
    #[serde(default)]
    pub turns: Vec<ScriptedTurn>,
    #[serde(default)]
    pub snapshots: Vec<ScriptedSnapshot>,
    #[serde(default)]
    pub events: Vec<ScriptedEvent>,
    #[serde(default)]
    pub clock: ScriptedClock,
}

/// Script parse or validation failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptError {
    Malformed { reason: String },
    EmptyChoiceOptions { title: String },
    UnknownSnapshotKind { kind: String },
    UnknownEventKind { kind: String },
}

impl std::fmt::Display for ScriptError {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        match self {
            Self::Malformed { reason } => {
                write!(formatter, "malformed script: {reason}")
            },
            Self::EmptyChoiceOptions { title } => {
                write!(formatter, "scripted choice {title:?} has no options")
            },
            Self::UnknownSnapshotKind { kind } => {
                write!(
                    formatter,
                    "scripted snapshot kind {kind:?} is not valid for this profile"
                )
            },
            Self::UnknownEventKind { kind } => {
                write!(
                    formatter,
                    "scripted lifecycle kind {kind:?} is outside the frozen domain"
                )
            },
        }
    }
}

impl std::error::Error for ScriptError {}

/// Parses and validates a TOML fixture script.
///
/// # Errors
///
/// Returns [`ScriptError::Malformed`] for unparseable TOML and
/// [`ScriptError::EmptyChoiceOptions`] for a choice without options
/// (empty options are a structural violation the wire refuses).
pub fn parse_script(text: &str) -> Result<Script, ScriptError> {
    let script: Script =
        toml::from_str(text).map_err(|source| ScriptError::Malformed {
            reason: source.to_string(),
        })?;
    for turn in &script.turns {
        for choice in &turn.choices {
            if choice.options.is_empty() {
                return Err(ScriptError::EmptyChoiceOptions {
                    title: choice.title.clone(),
                });
            }
        }
    }
    Ok(script)
}

impl Script {
    /// Finds the scripted turn for a submit correlation, if any.
    #[must_use]
    pub fn turn_for(&self, correlation_id: &str) -> Option<&ScriptedTurn> {
        self.turns
            .iter()
            .find(|turn| turn.correlation == correlation_id)
    }

    /// Validates scripted payload domains against the adapter
    /// profile before any wire traffic: snapshot entry kinds are
    /// closed per profile (generic admits only `text`; the ACP
    /// profile additionally admits the agent-surface kinds), and
    /// lifecycle event kinds are closed to the frozen domain
    /// regardless of profile. A trusted fixture is never permission
    /// to emit a non-conforming frame.
    ///
    /// # Errors
    ///
    /// Returns [`ScriptError::UnknownSnapshotKind`] for an entry kind
    /// outside the profile's closed set and
    /// [`ScriptError::UnknownEventKind`] for an event kind outside
    /// the frozen domain.
    pub fn validate_for_profile(
        &self,
        profile: &str,
    ) -> Result<(), ScriptError> {
        const GENERIC_KINDS: &[&str] = &["text"];
        const ACP_KINDS: &[&str] =
            &["text", "user", "agent", "cognition", "invocation", "update"];
        const EVENT_KINDS: &[&str] =
            &["ready", "degraded", "failed", "progress", "heartbeat"];
        let snapshot_kinds = if profile == "acp" {
            ACP_KINDS
        } else {
            GENERIC_KINDS
        };
        for snapshot in &self.snapshots {
            for entry in &snapshot.entries {
                if !snapshot_kinds.contains(&entry.kind.as_str()) {
                    return Err(ScriptError::UnknownSnapshotKind {
                        kind: entry.kind.clone(),
                    });
                }
            }
        }
        for event in &self.events {
            if !EVENT_KINDS.contains(&event.kind.as_str()) {
                return Err(ScriptError::UnknownEventKind {
                    kind: event.kind.clone(),
                });
            }
        }
        Ok(())
    }

    /// Finds the scripted snapshot for a look target, if any.
    #[must_use]
    pub fn snapshot_for(&self, target: &str) -> Option<&ScriptedSnapshot> {
        self.snapshots
            .iter()
            .find(|snapshot| snapshot.target == target)
    }

    /// Returns the virtual-clock schedule in trace order.
    #[must_use]
    pub fn clock_advances(&self) -> &[u64] {
        &self.clock.advances_ms
    }
}

impl EffectBoundary for Script {
    fn submit(
        &self,
        correlation_id: &str,
        _members: &[SubmitMember],
    ) -> SubmitTurn {
        let Some(turn) = self.turn_for(correlation_id) else {
            return SubmitTurn {
                ack: OutcomeLiteral::Submitted,
                choice: None,
            };
        };
        let choice = turn.choices.first().map(|choice| ChoiceRequestSpec {
            title: choice.title.clone(),
            species: choice.species.clone(),
            details: choice.details.clone(),
            deciders: choice.deciders.clone(),
            options: choice
                .options
                .iter()
                .map(|option| ChoiceOptionSpec {
                    option_id: option.option_id.clone(),
                    name: option.name.clone(),
                    species: option.species.clone(),
                })
                .collect(),
        });
        SubmitTurn {
            ack: turn.ack.as_outcome(),
            choice,
        }
    }

    fn poll_snapshot(
        &self,
        target: &str,
        anchor_ms: u64,
        now_ms: u64,
    ) -> SnapshotPoll {
        let Some(snapshot) = self.snapshot_for(target) else {
            return SnapshotPoll::Unavailable {
                reason: "no_snapshot_scripted",
            };
        };
        if now_ms >= anchor_ms.saturating_add(snapshot.delay_ms) {
            SnapshotPoll::Available(
                snapshot
                    .entries
                    .iter()
                    .map(|entry| LiveEntry {
                        kind: entry.kind.clone(),
                        seq: entry.seq,
                        text: entry.text.clone(),
                        truncated: entry.truncated,
                    })
                    .collect(),
            )
        } else {
            SnapshotPoll::NotYet
        }
    }
}
