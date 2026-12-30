// Consumed trigger identity remains authoritative without a resident receipt.
mod common;

use common::{asset, make_proposal, spot_core};
use myrmeon_core::fixed::Cash;
use myrmeon_core::ids::{Product, Side};

#[test]
fn conflicting_origins_are_rejected_before_install_or_merge() {
    use myrmeon_core::{Digest, Json};
    let mut f = spot_core();
    f.core.allocate(&f.strategy, &asset("USDT"), Cash::parse("1000").unwrap()).unwrap();
    let mut opening = f.core.clone();
    let first = make_proposal(&f, &f.strategy, 1, Side::Buy, "100", "1", Product::Spot, "BTCUSDT");
    let next = make_proposal(&f, &f.strategy, 2, Side::Buy, "100", "1", Product::Spot, "BTCUSDT");
    f.core.admit_decision(&first, &f.logical, &f.mono, None).unwrap();
    let saved = f.core.decision_identity_state_json();
    let entry = saved.get("origins").unwrap().as_array().unwrap()[0].clone();
    let future = myrmeon_core::core::decision_origin_digest(&next);
    let forged = entry.clone().set("origin", Json::str(future.hex()));
    let unseen = entry.clone().set("origin", Json::str(Digest::of(b"another").hex()))
        .set("decision_key", Json::str(Digest::of(b"absent").hex()));
    let sidecar = |rows| saved.clone().set("origins", Json::array(rows));
    for invalid in [
        sidecar(vec![forged.clone()]),
        sidecar(vec![entry.clone(), entry.clone()]),
        sidecar(vec![unseen, forged.clone()]),
    ] {
        assert!(f.core.restore_decision_identity_state(&invalid).is_err());
        assert_eq!(f.core.decision_identity_state_json(), saved);
        assert!(f.core.merge_decision_identity_state(&invalid).is_err());
        assert_eq!(f.core.decision_identity_state_json(), saved);
    }
    opening.merge_decision_identity_state(&saved).unwrap();
    opening.merge_decision_identity_state(&saved).unwrap();
    assert!(opening.merge_decision_identity_state(&sidecar(vec![forged])).is_err());
    assert_eq!(opening.decision_identity_state_json(), saved);
    f.core.restore_decision_identity_state(&saved).unwrap();
    assert_eq!(f.core.decision_identity_state_json(), saved);
}

#[test]
fn consumed_origin_without_full_receipt_never_installs_same_key_again() {
    let mut f = spot_core();
    f.core.allocate(&f.strategy, &asset("USDT"), Cash::parse("1000").unwrap()).unwrap();
    let mut opening = f.core.clone();
    let p = make_proposal(&f, &f.strategy, 1, Side::Buy, "100", "1", Product::Spot, "BTCUSDT");
    let first = f.core.admit_decision(&p, &f.logical, &f.mono, None).unwrap();
    assert!(first.installed && first.should_submit);
    let identity = f.core.decision_identity_state_json();
    opening.merge_decision_identity_state(&identity).unwrap();
    assert!(opening.decision(&p.decision_key.as_string()).is_none());
    let count_before = opening.orders().count();
    let seq_before = opening.seq();
    if let Ok(outcome) = opening.admit_decision(&p, &f.logical, &f.mono, None) {
        assert!(!outcome.installed && !outcome.should_submit,
            "a consumed-origin tombstone must not fall through to fresh admission");
    }
    assert_eq!(opening.orders().count(), count_before);
    // A future implementation may journal an explicit conflict/rejection. It must
    // not pretend the missing original receipt authorizes a fresh install.
    assert!(opening.seq() >= seq_before);
}

#[test]
fn consumed_origin_without_full_receipt_never_installs_different_key_again() {
    let mut f = spot_core();
    f.core.allocate(&f.strategy, &asset("USDT"), Cash::parse("1000").unwrap()).unwrap();
    let mut opening = f.core.clone();
    let p = make_proposal(&f, &f.strategy, 1, Side::Buy, "100", "1", Product::Spot, "BTCUSDT");
    assert!(f.core.admit_decision(&p, &f.logical, &f.mono, None).unwrap().installed);
    opening.merge_decision_identity_state(&f.core.decision_identity_state_json()).unwrap();
    let mut changed = p.clone();
    // Artifact version is deliberately outside the stable origin. Keep trigger,
    // slot and both predecessor fields identical and valid.
    changed.decision_key.strategy_version = "2".into();
    assert_eq!(myrmeon_core::core::decision_origin_digest(&p),
        myrmeon_core::core::decision_origin_digest(&changed));
    assert_ne!(p.decision_key.as_string(), changed.decision_key.as_string());
    if let Ok(outcome) = opening.admit_decision(&changed, &f.logical, &f.mono, None) {
        assert!(!outcome.installed && !outcome.should_submit);
    }
    assert_eq!(opening.orders().count(), 0);
}

