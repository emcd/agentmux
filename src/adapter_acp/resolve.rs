//! Adapter-owned choice resolution for the ACP profile.
//!
//! The in-process ACP client resolves agent permissions through the
//! relay-provided `Chooser`, a type this tree must never import
//! (no-back-edge). This module carries the same outcome taxonomy on
//! adapter-owned types: the wire `outcome` object parses into
//! [`ResolvedChoice`], whose two variants are field-for-field the
//! frozen `Chosen`/`Cancelled` shapes. Taxonomy equivalence with the
//! relay vocabulary is asserted by mapping tests in `tests/unit/`,
//! not by shared types.
//!
//! Reason codes travel opaquely: the relay authors its codes and the
//! adapter authors only its own single-flight gate-drop,
//! [`BUSY_ALREADY_PENDING`]. Shape validation rejects a malformed
//! outcome object; unknown code *values* from the relay are never a
//! shape failure.

/// Adapter-emitted code for the single-in-flight gate-drop: a second
/// permission need raised while one turn's resolver is still parked
/// resolves `Cancelled` with this code, inscribed, never queued.
pub const BUSY_ALREADY_PENDING: &str = "busy_already_pending";

/// Resolution of one raised choice, parsed from the wire `outcome`
/// object: the chosen option or a cancellation with its taxonomy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedChoice {
    Chosen {
        option_id: String,
        decided_by: String,
    },
    Cancelled {
        decided_by: Option<String>,
        reason_code: String,
    },
}

/// Why a wire `outcome` object is unusable. Unknown reason-code
/// *values* are not listed here: only shape violations fail parsing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutcomeShapeError {
    /// The value is not a JSON object.
    NotAnObject,
    /// Neither `chosen` nor `cancelled` is present.
    NeitherKey,
    /// Both keys are present; the contract demands exactly one.
    BothKeys,
    /// A required field is missing or mistyped; names the field.
    Field { field: &'static str },
}

/// Parses the wire `outcome` object of an `adapter.requestChoice`
/// result into its resolution.
///
/// `correlation_id` echo is admission business owned by the
/// pending-call table, not parsed here: this function judges the
/// `outcome` object alone.
pub fn parse_wire_outcome(
    outcome: &serde_json::Value,
) -> Result<ResolvedChoice, OutcomeShapeError> {
    let object = outcome.as_object().ok_or(OutcomeShapeError::NotAnObject)?;
    let chosen = object.get("chosen");
    let cancelled = object.get("cancelled");
    match (chosen, cancelled) {
        (Some(_), Some(_)) => Err(OutcomeShapeError::BothKeys),
        (None, None) => Err(OutcomeShapeError::NeitherKey),
        (Some(value), None) => {
            let option_id = value
                .get("option_id")
                .and_then(serde_json::Value::as_str)
                .ok_or(OutcomeShapeError::Field { field: "option_id" })?;
            let decided_by = value
                .get("decided_by")
                .and_then(serde_json::Value::as_str)
                .ok_or(OutcomeShapeError::Field {
                    field: "decided_by",
                })?;
            Ok(ResolvedChoice::Chosen {
                option_id: option_id.to_string(),
                decided_by: decided_by.to_string(),
            })
        },
        (None, Some(value)) => {
            let decided_by = value
                .get("decided_by")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            let reason_code = value
                .get("reason_code")
                .and_then(serde_json::Value::as_str)
                .ok_or(OutcomeShapeError::Field {
                    field: "reason_code",
                })?;
            Ok(ResolvedChoice::Cancelled {
                decided_by,
                reason_code: reason_code.to_string(),
            })
        },
    }
}

/// One parked turn resolver. Records the outcome before the agent is
/// answered: repeated completions observe the first recorded value,
/// so a late duplicate never revises a terminal.
#[derive(Debug)]
pub struct PendingResolution {
    resolution: Option<ResolvedChoice>,
}

impl PendingResolution {
    /// Creates a pending resolver.
    #[must_use]
    pub fn new() -> Self {
        Self { resolution: None }
    }

    /// Returns whether a terminal outcome is recorded.
    #[must_use]
    pub fn is_resolved(&self) -> bool {
        self.resolution.is_some()
    }

    /// Records the parsed wire outcome, returning what the agent
    /// observes. A second call observes the first recording.
    pub fn complete(&mut self, resolution: ResolvedChoice) -> ResolvedChoice {
        if self.resolution.is_none() {
            self.resolution = Some(resolution);
        }
        self.resolution
            .clone()
            .expect("resolution is recorded above")
    }

    /// Cancels the parked resolver with an adapter-local reason code,
    /// returning what the agent observes. A prior recording wins.
    pub fn cancel_local(&mut self, reason_code: &str) -> ResolvedChoice {
        self.complete(ResolvedChoice::Cancelled {
            decided_by: None,
            reason_code: reason_code.to_string(),
        })
    }
}

impl Default for PendingResolution {
    fn default() -> Self {
        Self::new()
    }
}
