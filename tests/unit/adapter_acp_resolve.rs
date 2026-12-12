use agentmux::adapter_acp::resolve::{
    BUSY_ALREADY_PENDING, OutcomeShapeError, PendingResolution,
    ResolvedChoice, parse_wire_outcome,
};
use serde_json::json;

/// A chosen outcome parses with both required fields.
#[test]
fn chosen_parses_with_option_and_decider() {
    let parsed = parse_wire_outcome(&json!({
        "chosen": {"option_id": "o-1", "decided_by": "op-9"},
    }));
    assert_eq!(
        parsed,
        Ok(ResolvedChoice::Chosen {
            option_id: "o-1".to_string(),
            decided_by: "op-9".to_string(),
        })
    );
}

/// A cancelled outcome parses with an absent decider and a code.
#[test]
fn cancelled_parses_without_decider() {
    let parsed = parse_wire_outcome(&json!({
        "cancelled": {"reason_code": "relay.shutdown"},
    }));
    assert_eq!(
        parsed,
        Ok(ResolvedChoice::Cancelled {
            decided_by: None,
            reason_code: "relay.shutdown".to_string(),
        })
    );
}

/// Reason codes travel opaquely: any namespaced value parses.
#[test]
fn unknown_reason_code_value_still_parses() {
    let parsed = parse_wire_outcome(&json!({
        "cancelled": {
            "decided_by": "op-9",
            "reason_code": "relay.some-future-code",
            "reason": "extra",
        },
    }));
    assert_eq!(
        parsed,
        Ok(ResolvedChoice::Cancelled {
            decided_by: Some("op-9".to_string()),
            reason_code: "relay.some-future-code".to_string(),
        })
    );
}

/// Both keys present is a framing failure, never a resolution.
#[test]
fn both_keys_rejected() {
    let parsed = parse_wire_outcome(&json!({
        "chosen": {"option_id": "o-1", "decided_by": "op-9"},
        "cancelled": {"reason_code": "relay.shutdown"},
    }));
    assert_eq!(parsed, Err(OutcomeShapeError::BothKeys));
}

/// Neither key present resolves nothing.
#[test]
fn neither_key_resolves_nothing() {
    let parsed = parse_wire_outcome(&json!({}));
    assert_eq!(parsed, Err(OutcomeShapeError::NeitherKey));
}

/// A missing required field names the field.
#[test]
fn missing_option_id_names_the_field() {
    let parsed = parse_wire_outcome(&json!({
        "chosen": {"decided_by": "op-9"},
    }));
    assert_eq!(parsed, Err(OutcomeShapeError::Field { field: "option_id" }));
}

/// A missing reason code names the field.
#[test]
fn missing_reason_code_names_the_field() {
    let parsed = parse_wire_outcome(&json!({"cancelled": {}}));
    assert_eq!(
        parsed,
        Err(OutcomeShapeError::Field {
            field: "reason_code",
        })
    );
}

/// A late duplicate observes the first recording, never revises it.
#[test]
fn duplicate_completion_keeps_first_outcome() {
    let mut pending = PendingResolution::new();
    let first = pending.complete(ResolvedChoice::Chosen {
        option_id: "o-1".to_string(),
        decided_by: "op-9".to_string(),
    });
    let second = pending.cancel_local(BUSY_ALREADY_PENDING);
    assert_eq!(second, first);
    assert!(pending.is_resolved());
}

/// A local cancel carries no decider and the given code.
#[test]
fn local_cancel_carries_code_without_decider() {
    let mut pending = PendingResolution::new();
    assert!(!pending.is_resolved());
    let observed = pending.cancel_local(BUSY_ALREADY_PENDING);
    assert_eq!(
        observed,
        ResolvedChoice::Cancelled {
            decided_by: None,
            reason_code: BUSY_ALREADY_PENDING.to_string(),
        }
    );
}
