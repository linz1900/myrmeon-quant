//! The CTF path reconciles an already observed transaction. No sender or
//! reservation is constructed. The Service receives the adapter's actual rows.
use super::ManagedRedemption;
use crate::polymarket::ctf_redemption::tests::resolution_and_receipts;
use alloy_primitives::{address, Address};
use myrmeon_core::{
    core::{descriptor_for, EconomicCore, EconomicCoreConfig, POSITION_RISK_VERSION},
    ids::{AssetId, Product},
    risk::{CapitalAuthorization, RiskLimits},
    time::{LogicalTime, MonoTime, TimelineId},
    Bps, Cash, InstrumentId, Json, LogicalRunId, Mode, StrategyId,
};

const WALLET: Address = address!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
const YES: &str = "ctf-side-0";
const NO: &str = "ctf-side-1";

fn cash(s: &str) -> Cash {
    Cash::parse(s).unwrap()
}
fn asset(s: &str) -> AssetId {
    AssetId::new(s).unwrap()
}

fn funded_claims(owner: &StrategyId, timeline: &TimelineId) -> EconomicCore {
    let config = EconomicCoreConfig {
        descriptor: descriptor_for(
            "ctf",
            "ctf-risk",
            Mode::LiveControlled,
            "polymarket",
            "local-ctf",
            YES,
            Product::PredictionClaim,
            &[YES, NO, "pUSD", "POL"],
        )
        .unwrap(),
        base: asset(YES),
        quote: asset("pUSD"),
        fee_bps: Bps(500),
        limits: RiskLimits::default(),
        capital: CapitalAuthorization::fixed(cash("20")),
        client_namespace: "ctf".into(),
        logical_run: LogicalRunId::new("ctf-synthetic").unwrap(),
        next_client_ordinal: 1,
        order_deadline_ns: 5_000_000_000,
        risk_contract_version: POSITION_RISK_VERSION.into(),
    };
    let mut core = EconomicCore::new(config, timeline.clone()).unwrap();
    core.install_spot_instrument(InstrumentId::new(NO).unwrap(), asset(NO))
        .unwrap();
    for (name, qty, basis) in [(YES, "6", "2.4"), (NO, "5", "3")] {
        core.install_balance(&asset(name), cash(qty)).unwrap();
        core.allocate_inventory(owner, &asset(name), cash(qty), cash(basis))
            .unwrap();
    }
    core.install_balance(&asset("POL"), cash("1")).unwrap();
    core.allocate(owner, &asset("POL"), cash("1")).unwrap();
    core
}

fn ownership(yes: &str, no: &str) -> Json {
    let leg = |name: &str, shares: &str| {
        Json::object().set("instrument", Json::str(name)).set(
            "owners",
            Json::array(vec![Json::object()
                .set("strategy", Json::str("s1"))
                .set("shares", Json::str(shares))]),
        )
    };
    // The owner plan is intentionally in the opposite order to the chain logs.
    Json::object()
        .set("wallet", Json::str(format!("{WALLET:#x}")))
        .set("legs", Json::array(vec![leg(NO, no), leg(YES, yes)]))
}

#[test]
fn reverted_redemption_fee_stays_unattributed_across_recovery() {
    let owner = StrategyId::new("s1").unwrap();
    let timeline = TimelineId::new("revert").unwrap();
    let logical = LogicalTime::new(timeline.clone(), 17);
    let mono = MonoTime::new("revert", 1);
    let mut core = funded_claims(&owner, &timeline);
    let opening = core.to_state_json();
    let (_, paid, _, reverted, sponsored) = resolution_and_receipts().unwrap();
    let plan = ownership("6", "5");
    let project =
        |receipt: &Json| ManagedRedemption::project_fact(receipt, WALLET, &plan, 11_000_000, None);
    assert!(!ManagedRedemption::finalized(&reverted).unwrap());
    assert!(ManagedRedemption::wallet_paid_revert(&reverted, WALLET).unwrap());
    assert!(!ManagedRedemption::wallet_paid_revert(&sponsored, WALLET).unwrap());
    assert!(ManagedRedemption::wallet_paid_revert(&reverted, Address::ZERO).is_err());
    assert!(project(&reverted).is_err());
    let success = project(&paid).unwrap();
    for bad in [
        sponsored,
        reverted.clone().set("fee_wei", Json::str("0")),
        reverted.clone().set("fee_wei", Json::str("01")),
        reverted.clone().set("fee_asset", Json::str("pUSD")),
        reverted.clone().set("block_hash", Json::str("0x00")),
        reverted.clone().set("received_1e6", Json::str("1")),
        paid,
    ] {
        assert!(core
            .observe_reverted_redemption_fee(&bad, &logical, &mono)
            .is_err());
        assert_eq!(core.to_state_json(), opening);
    }
    // Even a prior authorized reservation leaves no proof of a release.
    let mut held = EconomicCore::from_state_json(&opening).unwrap();
    let reservation = held
        .reserve_prediction_redemption(&plan, &logical, &mono)
        .unwrap();
    assert!(held
        .observe_reverted_redemption_fee(&reverted, &logical, &mono)
        .unwrap());
    let held = EconomicCore::from_state_json(&held.to_state_json()).unwrap();
    assert!(held.pending_prediction_redemption(reservation));
    assert!(held.settlement_blocked(&owner));
    assert_eq!(
        held.ledger()
            .strategy(&owner)
            .unwrap()
            .assets
            .balance(&asset(YES))
            .reserved,
        cash("6")
    );
    let mut settled = EconomicCore::from_state_json(&opening).unwrap();
    assert!(settled
        .apply_finalized_prediction_redemption(&success, &logical, &mono)
        .unwrap());
    let prior = settled.semantic_digest();
    assert!(settled
        .observe_reverted_redemption_fee(&reverted, &logical, &mono)
        .is_err());
    assert_eq!(settled.semantic_digest(), prior);
    assert!(core
        .observe_reverted_redemption_fee(&reverted, &logical, &mono)
        .unwrap());
    let events = core.drain_events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].payload.get("receipt"), Some(&reverted));
    assert_eq!(
        events[0].payload.str_field("source"),
        Ok("prediction-reverted-fee/1")
    );
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&events).unwrap();
    let state = core.to_state_json();
    assert_eq!(
        state.str_field("schema"),
        Ok("myrmeon-unattributed-redemption-fees/1")
    );
    assert!(EconomicCore::from_state_json(
        &state
            .clone()
            .set("schema", opening.get("schema").unwrap().clone())
    )
    .is_err());
    let checkpoint = EconomicCore::from_state_json(&state).unwrap();
    let image = EconomicCore::from_recovery_image(core.recovery_image().unwrap()).unwrap();
    for mut view in [core, replay, checkpoint, image] {
        assert!(view.has_unresolved_settlement());
        assert!(view.settlement_blocked(&owner));
        assert!(view
            .reserve_prediction_redemption(&plan, &logical, &mono)
            .is_err());
        assert_eq!(
            view.financial_reconciliation_view()
                .int_field("reverted_fee_count"),
            Ok(1)
        );
        assert_eq!(view.ledger().total(&asset(YES)).unwrap(), cash("6"));
        assert_eq!(view.ledger().total(&asset(NO)).unwrap(), cash("5"));
        assert_eq!(view.ledger().total(&asset("pUSD")).unwrap(), Cash::ZERO);
        assert_eq!(view.ledger().total(&asset("POL")).unwrap(), cash("1"));
        let pnl = view.realized_performance(&owner).unwrap();
        assert_eq!(pnl.str_field("realized_pnl_status"), Ok("PARTIAL"));
        assert_eq!(pnl.get("net_realized_pnl"), Some(&Json::Null));
        assert!(pnl
            .config_array("unavailable_reasons")
            .unwrap()
            .unwrap()
            .contains(&Json::str("REVERTED_REDEMPTION_FEE_UNATTRIBUTED")));
        assert!(!view
            .observe_reverted_redemption_fee(&reverted, &logical, &mono)
            .unwrap());
        let changed = reverted
            .clone()
            .set("fee_wei", Json::str("210000000000001"));
        assert!(view
            .observe_reverted_redemption_fee(&changed, &logical, &mono)
            .is_err());
        assert!(view
            .apply_finalized_prediction_redemption(&success, &logical, &mono)
            .is_err());
        assert_eq!(view.to_state_json(), state);
        assert!(view.drain_events().is_empty());
    }
}

#[test]
fn ctf_resolution_lifecycle() {
    let owner = StrategyId::new("s1").unwrap();
    let timeline = TimelineId::new("ctf").unwrap();
    let logical = LogicalTime::new(timeline.clone(), 17);
    let mono = MonoTime::new("ctf", 1);
    let (early, paid, sponsored, _, _) = resolution_and_receipts().unwrap();
    for observed in early {
        assert!(!ManagedRedemption::finalized(&observed).unwrap());
    }
    let project = |row: &Json, plan: &Json| {
        ManagedRedemption::project_fact(row, WALLET, plan, 11_000_000, None)
    };
    let plan = ownership("6", "5");
    // A gas charge that cannot be represented in native atoms cannot be rounded away.
    assert!(project(
        &paid.clone().set("fee_wei", Json::str("210000000000001")),
        &plan
    )
    .is_err());
    for (receipt, gas_remaining, fees) in [
        (paid, "0.99979", ["0.00011454", "0.00009546"]),
        (sponsored, "1", ["0", "0"]),
    ] {
        let mut core = funded_claims(&owner, &timeline);
        let opening = core.to_state_json();
        assert!(ManagedRedemption::finalized(&receipt).unwrap());
        // A matching total cannot authorize either leg with the wrong ownership.
        let swapped = project(&receipt, &ownership("5", "6")).unwrap();
        assert!(core
            .apply_finalized_prediction_redemption(&swapped, &logical, &mono)
            .is_err());
        assert_eq!(core.to_state_json(), opening);
        assert!(core.drain_events().is_empty());
        let fact = project(&receipt, &plan).unwrap();
        assert_eq!(fact.get("evidence"), Some(&receipt));
        assert!(fact.get("reservation").is_none());
        let legs = fact.config_array("legs").unwrap().unwrap();
        for (i, (name, shares, payout)) in [(YES, "6", "6"), (NO, "5", "0")].into_iter().enumerate()
        {
            assert_eq!(legs[i].str_field("instrument"), Ok(name));
            assert_eq!(legs[i].str_field("burned_shares"), Ok(shares));
            assert_eq!(legs[i].str_field("received"), Ok(payout));
            assert_eq!(legs[i].str_field("collateral_asset"), Ok("pUSD"));
            assert_eq!(legs[i].str_field("fee_asset"), Ok("POL"));
            assert_eq!(legs[i].str_field("fee"), Ok(fees[i]));
        }
        assert!(core
            .apply_finalized_prediction_redemption(&fact, &logical, &mono)
            .unwrap());
        let events = core.drain_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].payload.get("fact"), Some(&fact));
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        check_receipt_recovery(&mut replay, &events[0], &core, &receipt);
        replay.replay_events(&events).unwrap();
        let checkpoint = EconomicCore::from_state_json(&core.to_state_json()).unwrap();
        let expected = core.semantic_digest();
        for mut reader in [core, replay, checkpoint] {
            assert_eq!(reader.semantic_digest(), expected);
            assert!(!reader
                .apply_finalized_prediction_redemption(&fact, &logical, &mono)
                .unwrap());
            assert_eq!(reader.semantic_digest(), expected);
            let book = reader.ledger().strategy(&owner).unwrap();
            assert!(book.lots.is_empty());
            assert_eq!(book.assets.balance(&asset("pUSD")).free, cash("6"));
            assert_eq!(book.assets.balance(&asset("POL")).free, cash(gas_remaining));
            assert_eq!(book.realized_pnl, cash("0.6"));
            for name in [YES, NO] {
                assert_eq!(reader.ledger().total(&asset(name)).unwrap(), Cash::ZERO);
            }
            let pnl = reader.realized_performance(&owner).unwrap();
            if fees[0] == "0" {
                assert_eq!(pnl.str_field("net_realized_pnl"), Ok("0.6"));
            } else {
                assert_eq!(pnl.str_field("realized_pnl_status"), Ok("PARTIAL"));
                assert_eq!(pnl.get("net_realized_pnl"), Some(&Json::Null));
            }
        }
    }
}

// Reissue the envelope so a refusal must come from the economic evidence.
fn check_receipt_recovery(
    replay: &mut EconomicCore,
    event: &myrmeon_core::event::DomainEvent,
    posted: &EconomicCore,
    receipt: &Json,
) {
    use myrmeon_core::Digest;
    let before = replay.to_state_json();
    let fact = event.payload.get("fact").unwrap();
    // A zero-value payout still burns five units of the losing token.
    let mut outcomes = receipt.config_array("outcomes").unwrap().unwrap().to_vec();
    outcomes[1] = outcomes[1].clone().set("wallet_debit_1e6", Json::str("0"));
    for (field, value) in [
        ("outcomes", Json::array(outcomes)),
        ("fee_payer", Json::str(format!("0x{}", "0".repeat(40)))),
        ("block_hash", Json::str(format!("0x{}", "0".repeat(64)))),
        ("status", Json::str("AWAITING_FINALITY")),
        ("wallet", Json::str("0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")),
        ("tx", Json::str(format!("0x{}", "c".repeat(64)))),
        ("fee_asset", Json::str("pUSD")),
        ("received_1e6", Json::str("5999999")),
        ("collateral_contract", Json::str("0x2791Bca1f2de4661ED88A30C99A7a9449Aa84174")),
    ] {
        let changed = fact.clone().set("evidence", receipt.clone().set(field, value));
        let mut row = event.clone();
        row.payload = event.payload.clone().set("fact", changed);
        row.payload_digest = Digest::of_json(&row.payload);
        row.event_id = row.compute_event_id();
        let err = replay.replay_event(&row).unwrap_err();
        assert!(err.to_string().contains("Polymarket redemption"), "{field} {err}");
        assert_eq!(replay.to_state_json(), before);
    }
    let mut legs = fact.config_array("legs").unwrap().unwrap().to_vec();
    for key in ["received", "fee", "burned_shares"] {
        let original = legs[0].clone();
        legs[0] = original.clone().set(key, Json::str("0.123456"));
        let changed = fact.clone().set("legs", Json::array(legs.clone()));
        let mut snapshot = posted.semantic_snapshot();
        let mut rows = snapshot.config_array("applied_redemptions").unwrap().unwrap().to_vec();
        assert_eq!(rows.len(), 1);
        rows[0] = rows[0].clone()
            .set("digest", Json::str(Digest::of_json(&changed).hex()))
            .set("settlement_fact", changed);
        snapshot = snapshot.set("applied_redemptions", Json::array(rows));
        let seal = Digest::of_json(&snapshot);
        let err = EconomicCore::from_state_json(&snapshot.set("digest", Json::str(seal.hex())))
            .err().expect("receipt contradiction");
        assert!(err.to_string().contains("Polymarket redemption"), "{key} {err}");
        legs[0] = original;
    }
}
