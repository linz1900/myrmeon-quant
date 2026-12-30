//! The existing Backtest wire format commits the observation separately from
//! the posting. Exercise financial checks even when outer digests are valid.
mod common;

use common::{asset, config, spot_core, Fixture};
use myrmeon_core::{
    core::EconomicCore,
    event::DomainEvent,
    ids::Product,
    time::{MonoTime, TimelineId},
    Cash, Digest, Json, Mode, VenueId,
};

const CLAIM: &str = "pm.event7.yes";
const SHARES: &str = "3.00000001";

fn cash(text: &str) -> Cash {
    Cash::parse(text).unwrap()
}

fn opening() -> Fixture {
    opening_in(Mode::Backtest)
}

fn opening_in(mode: Mode) -> Fixture {
    let mut f = spot_core();
    let mut cfg = config(Product::PredictionClaim, CLAIM);
    cfg.descriptor.mode = mode;
    cfg.descriptor.venue = VenueId::new("polymarket").unwrap();
    cfg.base = asset(CLAIM);
    cfg.quote = asset("pUSD");
    cfg.descriptor.settlement_assets = vec![cfg.base.clone(), cfg.quote.clone()];
    f.core = EconomicCore::new(cfg, f.timeline.clone()).unwrap();
    f.core.install_balance(&asset(CLAIM), cash(SHARES)).unwrap();
    f.core
        .allocate_inventory(&f.strategy, &asset(CLAIM), cash(SHARES), cash("1.05"))
        .unwrap();
    f.mono = MonoTime::new("replay", f.logical.ticks_ns);
    f.core.drain_events();
    f
}

fn observation(rate: &str) -> Json {
    Json::object()
        .set("available_at_ns", Json::int(1000))
        .set("payout_per_share", Json::str(rate))
        .set("evidence", Json::str("fixture event 7 YES resolution"))
}

fn leg(shares: &str, paid: &str) -> Json {
    Json::object()
        .set("instrument", Json::str(CLAIM))
        .set("collateral_asset", Json::str("pUSD"))
        .set("fee_asset", Json::str("pUSD"))
        .set("fee", Json::str("0"))
        .set("burned_shares", Json::str(shares))
        .set("received", Json::str(paid))
        .set(
            "owners",
            Json::array(vec![Json::object()
                .set("strategy", Json::str("s1"))
                .set("shares", Json::str(shares))]),
        )
}

fn fact(observation: Json, leg: Json) -> Json {
    Json::object()
        .set(
            "simulated_settlement_id",
            Json::str(Digest::of_json(&observation).hex()),
        )
        .set("resolution_observation", observation)
        .set("legs", Json::array(vec![leg]))
}

fn reseal(event: &mut DomainEvent) {
    event.payload_digest = Digest::of_json(&event.payload);
    event.event_id = event.compute_event_id();
}

#[test]
fn backtest_resolution_survives_replay_repeated_restart_and_zero_payout() {
    // Half of an odd atom count must round down. The historical driver also
    // accepts a rate with trailing zeros and retains its exact spelling.
    for (rate, paid, pnl) in [
        ("0.5000", "1.5", "0.45"),
        ("0", "0", "-1.05"),
        ("1", SHARES, "1.95000001"),
    ] {
        let mut f = opening();
        let before = f.core.recovery_image().unwrap();
        let posting = fact(observation(rate), leg(SHARES, paid));
        assert!(f
            .core
            .apply_finalized_prediction_redemption(&posting, &f.logical, &f.mono)
            .unwrap());
        let events = f.core.drain_events();
        assert_eq!(events.len(), 1);
        let expected = f.core.semantic_digest();
        let mut restored = EconomicCore::from_recovery_image(before).unwrap();
        assert_eq!(restored.replay_events(&events).unwrap().applied, 1);
        for _ in 0..2 {
            restored =
                EconomicCore::from_recovery_image(restored.compact_recovery_image().unwrap())
                    .unwrap();
            assert_eq!(restored.replay_events(&events).unwrap().duplicates, 1);
            assert!(!restored
                .apply_finalized_prediction_redemption(&posting, &f.logical, &f.mono)
                .unwrap());
            assert_eq!(restored.semantic_digest(), expected);
            assert!(restored.drain_events().is_empty());
            let book = restored.ledger().strategy(&f.strategy).unwrap();
            assert_eq!(book.realized_pnl, cash(pnl));
            assert_eq!(book.assets.total(&asset("pUSD")).unwrap(), cash(paid));
            assert_eq!(book.assets.total(&asset(CLAIM)).unwrap(), Cash::ZERO);
            let state = restored.to_state_json();
            let rows = state
                .get("applied_redemptions")
                .unwrap()
                .as_array()
                .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(
                rows[0].get("settlement_fact"),
                Some(if paid == "0" { &Json::Null } else { &posting })
            );
        }
    }
}

#[test]
fn paper_resolution_binds_scope_before_posting_and_on_recovery() {
    let mut f = opening_in(Mode::Paper);
    let observation = observation("0.5");
    let scoped = observation.clone()
        .set("instrument", Json::str(CLAIM))
        .set("logical_run", Json::str(f.core.config().logical_run.as_str()))
        .set("timeline", Json::str(f.timeline.as_str()));
    let burn = leg(SHARES, "1.5");
    let posting = fact(scoped.clone(), burn.clone());
    let before = f.core.recovery_image().unwrap();
    let mut posted = f.core.clone();
    assert!(posted.apply_finalized_prediction_redemption(&posting, &f.logical, &f.mono).unwrap());
    let events = posted.drain_events();
    assert_eq!(events.len(), 1);
    let original = f.core.semantic_digest();
    for wrong in [
        observation,
        scoped.clone().set("instrument", Json::str("pm.event7.no")),
        scoped.clone().set("logical_run", Json::str("another-run")),
        scoped.clone().set("timeline", Json::str("another-clock")),
        scoped.clone().set("available_at_ns", Json::int(999)),
    ] {
        let altered = fact(wrong, burn.clone());
        assert!(f.core.apply_finalized_prediction_redemption(&altered, &f.logical, &f.mono).is_err());
        let mut event = events[0].clone();
        event.payload = event.payload.clone().set("fact", altered);
        reseal(&mut event);
        assert!(f.core.replay_event(&event).is_err());
        assert_eq!(f.core.semantic_digest(), original);
    }
    for mode in [Mode::Backtest, Mode::LiveControlled, Mode::Live] {
        let mut other = opening_in(mode);
        let unchanged = other.core.semantic_digest();
        assert!(other.core.apply_finalized_prediction_redemption(
            &posting, &other.logical, &other.mono
        ).is_err());
        assert_eq!(other.core.semantic_digest(), unchanged);
    }
    let mut restored = EconomicCore::from_recovery_image(before).unwrap();
    assert_eq!(restored.replay_events(&events).unwrap().applied, 1);
    for _ in 0..2 {
        restored = EconomicCore::from_recovery_image(restored.compact_recovery_image().unwrap()).unwrap();
        assert_eq!(restored.replay_events(&events).unwrap().duplicates, 1);
        assert!(!restored.apply_finalized_prediction_redemption(&posting, &f.logical, &f.mono).unwrap());
        assert_eq!(restored.semantic_digest(), posted.semantic_digest());
        let book = restored.ledger().strategy(&f.strategy).unwrap();
        assert_eq!(book.assets.total(&asset("pUSD")).unwrap(), cash("1.5"));
        assert_eq!(book.assets.total(&asset(CLAIM)).unwrap(), Cash::ZERO);
    }
}

#[test]
fn malformed_resolution_rejected_on_application_and_resealed_journal_replay() {
    let mut f = opening();
    let before = f.core.semantic_digest();
    let result = observation("0.5");
    let burn = leg(SHARES, "1.5");
    let valid = fact(result.clone(), burn.clone());
    let mut expected = f.core.clone();
    assert!(expected
        .apply_finalized_prediction_redemption(&valid, &f.logical, &f.mono)
        .unwrap());
    let event = expected.drain_events().pop().unwrap();
    let owner = Json::object()
        .set("strategy", Json::str("s1"))
        .set("shares", Json::str("3"));
    let mut absent = valid.clone();
    let Json::Object(fields) = &mut absent else {
        unreachable!()
    };
    fields.remove("resolution_observation");
    let mut missing_id = valid.clone();
    let Json::Object(fields) = &mut missing_id else {
        unreachable!()
    };
    fields.remove("simulated_settlement_id");
    let bad = [
        absent,
        missing_id,
        Json::object().set("legs", Json::array(vec![burn.clone()])),
        fact(
            Json::object()
                .set("available_at_ns", Json::int(1000))
                .set("payout_per_share", Json::str("0.5")),
            burn.clone(),
        ),
        valid
            .clone()
            .set("simulated_settlement_id", Json::Null)
            .set("transaction_id", Json::str("b".repeat(64)))
            .set("wallet", Json::str(format!("0x{:040x}", 2))),
        valid.clone().set("resolution_observation", Json::Null),
        valid
            .clone()
            .set("simulated_settlement_id", Json::str(Digest::ZERO.hex())),
        valid.clone().set(
            "resolution_observation",
            result
                .clone()
                .set("evidence", Json::str("different result")),
        ),
        valid
            .clone()
            .set("transaction_id", Json::str("a".repeat(64)))
            .set("wallet", Json::str(format!("0x{:040x}", 1))),
        valid
            .clone()
            .set("legs", Json::array(vec![burn.clone(), burn.clone()])),
        fact(
            result.clone().set("evidence", Json::str("  ")),
            burn.clone(),
        ),
        fact(
            result.clone().set("winner", Json::str("other")),
            burn.clone(),
        ),
        fact(
            result.clone().set("available_at_ns", Json::int(1001)),
            burn.clone(),
        ),
        fact(
            result.clone().set("available_at_ns", Json::int(999)),
            burn.clone(),
        ),
        fact(observation("-0.01"), leg(SHARES, "0")),
        fact(observation("1.1"), leg(SHARES, "3.30000001")),
        fact(result.clone(), leg(SHARES, "1.50000001")),
        fact(result.clone(), leg("2", "1")),
        fact(
            result.clone(),
            burn.clone().set("instrument", Json::str("pm.event7.no")),
        ),
        fact(
            result.clone(),
            burn.clone().set("collateral_asset", Json::str("USDCe")),
        ),
        fact(
            result.clone(),
            burn.clone().set("fee_asset", Json::str("POL")),
        ),
        fact(result.clone(), burn.clone().set("fee", Json::str("0.01"))),
        fact(result, burn.set("owners", Json::array(vec![owner]))),
    ];
    for invalid in bad {
        assert!(
            f.core
                .apply_finalized_prediction_redemption(&invalid, &f.logical, &f.mono)
                .is_err(),
            "{invalid:?}"
        );
        let mut changed = event.clone();
        changed.payload = changed.payload.set("fact", invalid);
        reseal(&mut changed);
        assert!(f.core.replay_event(&changed).is_err());
        assert_eq!(f.core.semantic_digest(), before);
        assert!(f.core.drain_events().is_empty());
    }
    let mut wrong_time = event.clone();
    wrong_time.logical_time.ticks_ns -= 1;
    reseal(&mut wrong_time);
    assert!(f.core.replay_event(&wrong_time).is_err());
    let mut wrong_timeline = event.clone();
    wrong_timeline.logical_time.timeline_id = TimelineId::new("other-run").unwrap();
    reseal(&mut wrong_timeline);
    assert!(f.core.replay_event(&wrong_timeline).is_err());
    assert_eq!(f.core.semantic_digest(), before);
    assert!(f.core.replay_event(&event).unwrap().is_applied());
    assert_eq!(f.core.semantic_digest(), expected.semantic_digest());
}

#[test]
fn retained_backtest_fact_requires_consistency_beyond_the_checkpoint_digest() {
    let mut f = opening();
    let posting = fact(observation("0.5"), leg(SHARES, "1.5"));
    f.core
        .apply_finalized_prediction_redemption(&posting, &f.logical, &f.mono)
        .unwrap();
    f.core.drain_events();
    let snapshot = f.core.semantic_snapshot();
    let row = &snapshot
        .get("applied_redemptions")
        .unwrap()
        .as_array()
        .unwrap()[0];
    for altered in [
        posting.clone().set("resolution_observation", Json::Null),
        posting
            .clone()
            .set("resolution_observation", observation("1")),
        posting.clone().set(
            "resolution_observation",
            observation("0.5").set("available_at_ns", Json::int(2000)),
        ),
        fact(observation("0.5"), leg(SHARES, "1.50000001")),
        fact(
            observation("0.5"),
            leg(SHARES, "1.5").set("burned_shares", Json::str("3")),
        ),
        fact(
            observation("0.5"),
            leg(SHARES, "1.5").set("fee_asset", Json::str("POL")),
        ),
    ] {
        let changed = row
            .clone()
            .set("digest", Json::str(Digest::of_json(&altered).hex()))
            .set("settlement_fact", altered);
        let body = snapshot
            .clone()
            .set("applied_redemptions", Json::array(vec![changed]));
        let digest = Digest::of_json(&body);
        assert!(
            EconomicCore::from_state_json(&body.set("digest", Json::str(digest.hex()))).is_err()
        );
    }
    assert!(EconomicCore::from_state_json(&f.core.to_state_json()).is_ok());
}
