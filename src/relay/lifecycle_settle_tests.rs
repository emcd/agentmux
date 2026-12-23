use std::path::Path;
use std::sync::Arc;

use super::*;
use crate::relay::delivery::context::OwnershipClaim;
use crate::tmux::lifecycle::CreationStage;

#[test]
fn uncertain_post_spawn_settlement_keeps_claim() {
    let delivery = Arc::new(DeliveryContext::new(Default::default()));
    let runtime = Path::new("/tmp");
    let OwnershipClaim::Attempt(token) =
        delivery.claim_legacy_ownership_for("ns", runtime, "alpha")
    else {
        panic!("legacy attempt acquired");
    };
    settle_legacy_attempt(
        &delivery,
        "ns",
        runtime,
        "alpha",
        token,
        CreationStage::UncertainPostSpawn,
        Path::new("/tmp/nonexistent-tmux.sock"),
    );
    // Custody committed, not released: a supervised claim is
    // still denied and a legacy re-claim observes committed
    // custody (not a fresh attempt).
    assert_eq!(
        delivery.claim_legacy_ownership_for("ns", runtime, "alpha"),
        OwnershipClaim::Committed
    );
}

#[test]
fn pre_spawn_settlement_releases_attempt() {
    let delivery = Arc::new(DeliveryContext::new(Default::default()));
    let runtime = Path::new("/tmp");
    let OwnershipClaim::Attempt(token) =
        delivery.claim_legacy_ownership_for("ns", runtime, "beta")
    else {
        panic!("legacy attempt acquired");
    };
    settle_legacy_attempt(
        &delivery,
        "ns",
        runtime,
        "beta",
        token,
        CreationStage::PreSpawn,
        Path::new("/tmp/nonexistent-tmux.sock"),
    );
    // Released: the next legacy claim is a fresh attempt,
    // not committed custody and not the stale token.
    match delivery.claim_legacy_ownership_for("ns", runtime, "beta") {
        OwnershipClaim::Attempt(fresh) => assert_ne!(fresh, token),
        other => {
            panic!("expected fresh attempt after release, got {other:?}")
        },
    }
}
