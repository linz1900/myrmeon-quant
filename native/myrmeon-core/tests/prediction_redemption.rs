mod common;
use common::{asset, config, spot_core, strategy};
use myrmeon_core::{
    core::EconomicCore, fixed::{Cash, Price}, ids::{Digest, Product}, json::Json,
};

fn cash(value: &str) -> Cash {
    Cash::parse(value).unwrap()
}

#[test]
fn finalized_redemption_splits_shared_wallet_and_survives_both_recovery_paths() {
    let mut digests = vec![];
    for (received, asset_code, fee_asset, pnl) in [
        ("1.25", "pUSD", "pUSD", [cash("-0.315"), cash("-0.21")]),
        ("0", "pUSD", "pUSD", [cash("-1.065"), cash("-0.71")]),
        ("1.25", "pUSD", "POL", [cash("-0.30"), cash("-0.20")]),
        ("1.25", "USDCe", "pUSD", [Cash::ZERO, Cash::ZERO]),
        ("1.25", "USDCe", "POL", [Cash::ZERO, Cash::ZERO]),
        ("0", "USDCe", "pUSD", [cash("-1.065"), cash("-0.71")]),
    ] {
        let mut f = spot_core();
        let mut settings = config(Product::PredictionClaim, "PM.YES");
        settings.base = asset("PM.YES");
        settings.quote = asset("pUSD");
        settings.descriptor.settlement_assets = vec![settings.base.clone(), settings.quote.clone()];
        f.core = EconomicCore::new(settings, f.timeline).unwrap();
        f.core.install_balance(&asset("pUSD"), cash("20")).unwrap();
        for (id, qty, cost) in [("alice", "3", "1.05"), ("bob", "2", "0.70")] {
            let id = strategy(id);
            let quote = asset("pUSD");
            f.core.allocate(&id, &quote, cash("10")).unwrap();
            let ledger = f.core.ledger_mut();
            ledger.strategy_mut(&id).unwrap().assets.reserve(&quote, cash(cost)).unwrap();
            ledger.settle_buy(
                &id, &asset("PM.YES"), &quote, cash(qty), Price::parse("0.35").unwrap(),
                Cash::ZERO, cash(cost), 100, None,
            ).unwrap();
        }
        f.core.ledger_mut().ensure_strategy(&strategy("unrelated"));
        let opening = f.core.to_state_json();
        f.core.drain_events();
        let owners = Json::array(vec![
            Json::object().set("strategy", Json::str("bob")).set("shares", Json::str("2")),
            Json::object().set("strategy", Json::str("alice")).set("shares", Json::str("3")),
        ]);
        let plan = Json::object()
            .set("wallet", Json::str("0x000000000000000000000000000000000000000a"))
            .set("legs", Json::array(vec![Json::object()
                .set("instrument", Json::str("PM.YES")).set("owners", owners.clone())]));
        let hold = f.core.reserve_prediction_redemption(&plan, &f.logical, &f.mono).unwrap();
        assert!(f.core.only_pending_redemption(hold));
        assert!(!f.core.only_pending_redemption(myrmeon_core::ids::Digest::ZERO));
        assert_eq!(f.core.reserve_prediction_redemption(&plan, &f.logical, &f.mono).unwrap(), hold);
        assert_eq!(f.core.ledger().allocated_free(&asset("PM.YES")).unwrap(), Cash::ZERO);
        assert_eq!(f.core.ledger().allocated_reserved(&asset("PM.YES")).unwrap(), cash("5"));
        // A third-party gas payer leaves a real non-quote payout with zero native fee.
        let sponsored = asset_code == "USDCe" && fee_asset == "POL";
        let fact = Json::object()
            .set("transaction_id", Json::str("a".repeat(64)))
            .set("wallet", Json::str("0x000000000000000000000000000000000000000a"))
            .set("reservation", Json::str(hold.hex()))
            .set("legs", Json::array(vec![Json::object()
                .set("instrument", Json::str("PM.YES"))
                .set("burned_shares", Json::str("5"))
                .set("collateral_asset", Json::str(asset_code))
                .set("received", Json::str(received))
                .set("fee_asset", Json::str(fee_asset))
                .set("fee", Json::str(if sponsored { "0" } else { "0.025" }))
                .set("owners", owners)]));
        assert!(f.core.apply_finalized_prediction_redemption(&fact, &f.logical, &f.mono).unwrap());
        assert!(!f.core.only_pending_redemption(hold));
        let journal = f.core.drain_events();
        assert_eq!(journal.len(), 2);
        let mut replayed = EconomicCore::from_state_json(&opening).unwrap();
        replayed.replay_events(&journal).unwrap();
        let state = f.core.to_state_json();
        let rows = state.get("applied_redemptions").unwrap().as_array().unwrap();
        let proofs = rows.iter().filter(|row| row.get("settlement_fact").unwrap() != &Json::Null).count();
        let foreign = asset_code != "pUSD" && received != "0";
        // Current Journal entries retain every positive payout for cost attribution.
        // The reservation marker carries the digest only, never a second payout.
        assert_eq!(journal[1].payload.bool_field("retain_quote_proceeds"), Ok(true));
        let retain = received != "0" || (fee_asset == "POL" && !sponsored);
        assert_eq!(proofs, usize::from(retain));
        assert_eq!(rows.iter().filter(|row| row.get("settlement_fact") == Some(&fact)).count(),
            usize::from(retain));
        if foreign {
            let mut old = rows.to_vec();
            for row in &mut old {
                if let Json::Object(fields) = row { fields.remove("settlement_fact"); }
            }
            let body = f.core.semantic_snapshot().set("applied_redemptions", Json::array(old));
            let digest = Digest::of_json(&body);
            let error = EconomicCore::from_state_json(&body.set("digest", Json::str(digest.hex()))).err().unwrap();
            assert!(error.to_string().contains("REINITIALIZE_REQUIRED"));
            let mut altered = rows.to_vec();
            let row = altered.iter_mut().find(|row| row.get("settlement_fact") == Some(&fact)).unwrap();
            *row = row.clone().set("settlement_fact", fact.clone().set("extra", Json::int(1)));
            let body = f.core.semantic_snapshot().set("applied_redemptions", Json::array(altered));
            let digest = Digest::of_json(&body);
            assert!(EconomicCore::from_state_json(&body.set("digest", Json::str(digest.hex()))).is_err());
        }
        let snapshotted = EconomicCore::from_state_json(&state).unwrap();
        if fee_asset == "POL" && !sponsored {
            let mut inconsistent = EconomicCore::from_state_json(&state).unwrap();
            inconsistent.ledger_mut().strategy_mut(&strategy("bob")).unwrap().non_quote_fees.clear();
            assert!(EconomicCore::from_state_json(&inconsistent.to_state_json()).is_err());
        }
        let compact = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        let expected_digest = f.core.semantic_digest();
        digests.push(Json::str(expected_digest.hex()));
        for mut core in [f.core, replayed, snapshotted, compact] {
            assert_eq!(core.semantic_digest(), expected_digest);
            assert!(!core.apply_finalized_prediction_redemption(&fact, &f.logical, &f.mono).unwrap());
            assert_eq!(core.ledger().total(&asset("PM.YES")).unwrap(), Cash::ZERO);
            let expected = match (asset_code, fee_asset) {
                ("pUSD", "pUSD") => cash("18.225"),
                ("pUSD", "POL") => cash("18.25"),
                _ => Cash::ZERO,
            };
            assert_eq!(core.ledger().total(&asset(asset_code)).unwrap(), expected.checked_add(cash(received)).unwrap());
            let unrelated = core.realized_performance(&strategy("unrelated")).unwrap();
            assert_eq!(unrelated.str_field("realized_pnl_status"), Ok("VALUED"));
            for (index, id) in ["alice", "bob"].into_iter().enumerate() {
                let book = core.ledger().strategy(&strategy(id)).unwrap();
                assert_eq!(book.realized_pnl, pnl[index]);
                assert!(book.lots.is_empty());
                let report = core.realized_performance(&strategy(id)).unwrap();
                let due = [cash("0.015"), cash("0.01")][index];
                if foreign {
                    assert_eq!(report.str_field("realized_pnl_status"), Ok("PARTIAL"));
                    for field in ["gross_realized_pnl", "net_realized_pnl", "realized_pnl"] {
                        assert_eq!(report.get(field), Some(&Json::Null));
                    }
                    assert!(report.get("unavailable_reasons").unwrap().as_array().unwrap()
                        .contains(&Json::str("UNVALUED_REDEMPTION_COLLATERAL")));
                }
                if sponsored {
                    assert!(book.non_quote_fees.is_empty());
                    assert_eq!(cash(report.str_field("realized_fees").unwrap()), Cash::ZERO);
                } else if fee_asset == "POL" {
                    assert_eq!(book.non_quote_fees[&asset("POL")], due);
                    assert_eq!(book.assets.balance(&asset("POL")).settlement_due, due);
                    assert!(core.has_unresolved_settlement());
                    assert_eq!(report.str_field("realized_pnl_status"), Ok("PARTIAL"));
                    assert_eq!(report.get("net_realized_pnl"), Some(&Json::Null));
                } else {
                    assert_eq!(cash(report.str_field("realized_fees").unwrap()), due);
                    if !foreign {
                        assert_eq!(report.str_field("realized_pnl_status"), Ok("VALUED"));
                        assert_eq!(cash(report.str_field("net_realized_pnl").unwrap()), pnl[index]);
                    }
                }
            }
        }
    }
    let digest = Digest::of_json(&Json::array(digests));
    // The six complete pre-extraction redemption states in fixture order.
    assert_eq!(digest.hex(), "83e7e6cfb8222699a1a04bbcd7a5b48bd8471fab0ad3f73b72fa4ae52b0eb31c");
}
