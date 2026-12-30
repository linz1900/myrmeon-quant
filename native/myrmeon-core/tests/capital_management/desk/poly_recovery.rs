use super::*;

pub(super) fn wallet(mode: Mode) -> Fixture {
    let mut f = spot_core();
    let mut cfg = config(Product::PredictionClaim, "PM.YES");
    cfg.descriptor.mode = mode;
    cfg.descriptor.venue = VenueId::new("polymarket").unwrap();
    cfg.base = asset("PM.YES");
    cfg.quote = asset("pUSD");
    cfg.descriptor.settlement_assets = vec![cfg.base.clone(), cfg.quote.clone()];
    f.core = EconomicCore::new(cfg, f.timeline.clone()).unwrap();
    f.strategy = strategy("desk-tickets");
    f.core
        .install_balance(&asset("pUSD"), cash("1000"))
        .unwrap();
    f.core
        .allocate(&f.strategy, &asset("pUSD"), cash("1000"))
        .unwrap();
    f
}

pub(super) fn authority(mode: Mode) -> Json {
    let grant = grant_mode("500", "500", true, mode);
    let source = grant
        .get("principal_source")
        .unwrap()
        .clone()
        .set("venue", Json::str("polymarket"))
        .set("product", Json::str("PREDICTION_CLAIM"))
        .set("settlement_asset", Json::str("pUSD"));
    grant.set("principal_source", source)
}

fn balances(core: &EconomicCore, expected: [&str; 4], total: &str) {
    for (id, value) in ["desk-tickets", "A", "B", "C"].into_iter().zip(expected) {
        let observed = core
            .ledger()
            .strategy(&strategy(id))
            .map(|b| b.assets.balance(&asset("pUSD")).free)
            .unwrap_or_default();
        assert_eq!(observed, cash(value), "{id}");
    }
    assert_eq!(core.ledger().total(&asset("pUSD")).unwrap(), cash(total));
}

#[test]
fn live_allocation_and_exit_recover_at_every_durable_boundary() {
    let mut f = wallet(Mode::Live);
    let opening = f.core.to_state_json();
    let mut cuts = vec![opening.clone()];
    let mut commands = vec![];
    let mut events = vec![];
    for (cmd, expected) in [
        (authority(Mode::Live), ["1000", "0", "0", "0"]),
        (
            allocate("start", "A", "300", "main-task"),
            ["700", "300", "0", "0"],
        ),
        (
            transfer("add", "ADD_PRINCIPAL", "A", "200"),
            ["500", "500", "0", "0"],
        ),
        (
            split(&[("B", "120"), ("C", "80")]),
            ["500", "300", "120", "80"],
        ),
        (give_back("return-b", "B", "120"), ["620", "300", "0", "80"]),
        (give_back("return-c", "C", "80"), ["700", "300", "0", "0"]),
        (command("stop", "REVOKE"), ["700", "300", "0", "0"]),
    ] {
        let receipt = pending(&mut f, cmd.clone());
        let mut recovered = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        recovered
            .ack_capital_command(receipt.epoch, receipt.sequence, receipt.event_id)
            .unwrap();
        ack(&mut f, &receipt);
        assert_eq!(recovered.semantic_digest(), f.core.semantic_digest());
        balances(&f.core, expected, "1000");
        commands.push((cmd, receipt));
        cuts.push(f.core.to_state_json());
        events.extend(f.core.drain_events());
        assert_eq!(events.len(), commands.len());
    }
    let review = reviewed_exit(&f, "300");
    let receipt = committed(&mut f, review.clone());
    commands.push((review, receipt));
    events.extend(f.core.drain_events());
    cuts.push(f.core.to_state_json());
    balances(&f.core, ["1000", "0", "0", "0"], "1000");
    replay_history(&f, &opening, &events);
    for (n, cut) in cuts.iter().enumerate() {
        let mut r = wallet(Mode::Live);
        r.core = EconomicCore::from_state_json(cut).unwrap();
        r.core =
            EconomicCore::from_recovery_image(r.core.compact_recovery_image().unwrap()).unwrap();
        r.core.replay_events(&events[n..]).unwrap();
        assert_eq!(
            r.core.semantic_digest(),
            f.core.semantic_digest(),
            "cut {n}"
        );
        for (cmd, receipt) in &commands {
            assert_eq!(
                submit(&mut r, cmd.clone()).unwrap(),
                CapitalSubmission::Durable(receipt.clone())
            );
        }
        assert_eq!(r.core.pending_event_count(), 0);
        assert_eq!(r.core.semantic_digest(), f.core.semantic_digest());
    }
}

#[test]
fn shared_claim_fee_and_payout_survive_reserved_checkpoint_and_replay() {
    for (paid, fee_asset, manual_gas, expected, total, net, limits) in [
        (
            "150",
            "POL",
            "0",
            ["500", "340", "215", "0"],
            "1055",
            ["40", "15"],
            ["340", "215"],
        ),
        (
            "150",
            "POL",
            "0.03",
            ["500", "340", "215", "0"],
            "1055",
            ["40", "15"],
            ["340", "215"],
        ),
        (
            "150",
            "pUSD",
            "0",
            ["500", "339.98", "214.99", "0"],
            "1054.97",
            ["39.98", "14.99"],
            ["339.98", "214.99"],
        ),
        (
            "0",
            "pUSD",
            "0",
            ["500", "239.98", "164.99", "0"],
            "904.97",
            ["-60.02", "-35.01"],
            ["239.98", "164.99"],
        ),
    ] {
        let mut f = wallet(Mode::Paper);
        if manual_gas != "0" {
            f.core
                .install_balance(&asset("POL"), cash(manual_gas))
                .unwrap();
            f.core
                .allocate(&f.strategy, &asset("POL"), cash(manual_gas))
                .unwrap();
        }
        let opening = f.core.to_state_json();
        committed(&mut f, authority(Mode::Paper));
        let mut owners = vec![];
        for (id, amount, qty, price) in [("A", "300", "100", "0.6"), ("B", "200", "50", "0.7")] {
            committed(
                &mut f,
                allocate(&format!("draw-{id}"), id, amount, "main-task"),
            );
            committed(&mut f, activate(&format!("run-{id}"), id, 1, None));
            let mut proposal = make_proposal(
                &f,
                &strategy(id),
                1,
                Side::Buy,
                price,
                qty,
                Product::PredictionClaim,
                "PM.YES",
            );
            if let myrmeon_core::event::Action::PlaceIoc { venue, .. } = &mut proposal.actions[0] {
                *venue = VenueId::new("polymarket").unwrap();
            }
            let receipt = f.core.admit(&proposal, &f.logical, &f.mono, None).unwrap();
            assert_eq!(receipt.disposition, Disposition::Accepted);
            if id == "A" {
                // 200 remains authorized. This refusal must not rely on exhausted grant room.
                assert_eq!(f.core.capital().remaining_principal(), Some(cash("200")));
                deny_at(
                    &mut f,
                    transfer("inflight", "ADD_PRINCIPAL", "A", "10"),
                    100,
                );
                deny_at(&mut f, give_back("inflight-return", "A", "10"), 600);
            }
            let order = &receipt.order_refs[0];
            let mut report = fill_report(
                &f,
                order,
                VenueReportKind::Filled,
                qty,
                price,
                "0",
                id,
                "PM.YES",
            );
            report.venue = order.venue.clone();
            report.fee_asset = asset("pUSD");
            for _ in 0..2 {
                f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
            }
            if id == "A" {
                let open = f.core.capital_book_view(&strategy(id), &Default::default()).unwrap();
                assert_eq!(open.get("book_realized_profit"), Some(&Json::str("0")));
                assert_eq!(open.get("net_realized_profit"), Some(&Json::Null));
                deny_at(&mut f, transfer("held", "ADD_PRINCIPAL", "A", "10"), 100);
                deny_at(&mut f, give_back("held-return", "A", "10"), 600);
            }
            owners.push(
                Json::object()
                    .set("strategy", Json::str(id))
                    .set("shares", Json::str(qty)),
            );
        }
        balances(&f.core, ["500", "240", "165", "0"], "905");
        let account = "0x000000000000000000000000000000000000000a";
        let leg = Json::object()
            .set("instrument", Json::str("PM.YES"))
            .set("owners", Json::array(owners));
        let plan = Json::object()
            .set("wallet", Json::str(account))
            .set("legs", Json::array(vec![leg.clone()]));
        let hold = f
            .core
            .reserve_prediction_redemption(&plan, &f.logical, &f.mono)
            .unwrap();
        deny_at(&mut f, give_back("reserved-return", "A", "10"), 600);
        let mut events = f.core.drain_events();
        let checkpoint = f.core.compact_recovery_image().unwrap();
        let leg = leg
            .set("burned_shares", Json::str("150"))
            .set("collateral_asset", Json::str("pUSD"))
            .set("received", Json::str(paid))
            .set("fee_asset", Json::str(fee_asset))
            .set("fee", Json::str("0.03"));
        let fact = Json::object()
            .set("wallet", Json::str(account))
            .set("reservation", Json::str(hold.hex()))
            .set("transaction_id", Json::str("b".repeat(64)))
            .set("legs", Json::array(vec![leg.clone()]));
        // A fee in an unknown unit is not a pUSD cost. Even a failed settlement
        // must leave the reservation and both owners' FIFO lots unchanged.
        let before = f.core.semantic_digest();
        let bad = fact.clone().set(
            "legs",
            Json::array(vec![leg.set("fee_asset", Json::str("unknown"))]),
        );
        assert!(f
            .core
            .apply_finalized_prediction_redemption(&bad, &f.logical, &f.mono)
            .is_err());
        assert_eq!(f.core.semantic_digest(), before);
        assert!(f
            .core
            .apply_finalized_prediction_redemption(&fact, &f.logical, &f.mono)
            .unwrap());
        let suffix = f.core.drain_events();
        let mut restart = EconomicCore::from_recovery_image(checkpoint).unwrap();
        restart.replay_events(&suffix).unwrap();
        assert!(!restart
            .apply_finalized_prediction_redemption(&fact, &f.logical, &f.mono)
            .unwrap());
        assert_eq!(restart.semantic_digest(), f.core.semantic_digest());
        balances(&restart, expected, total);
        if fee_asset == "POL" {
            // A zero net wallet balance can hide two unpaid strategy fees.
            // Neither the original posting nor replay may spend Manual's POL.
            assert!(!restart.desk_evidence_clear());
            assert!(restart.has_unresolved_settlement());
            let manual = restart.ledger().strategy(&f.strategy).unwrap();
            assert_eq!(manual.assets.balance(&asset("POL")).free, cash(manual_gas));
            assert_eq!(
                restart.ledger().total(&asset("POL")).unwrap(),
                cash(manual_gas).checked_sub(cash("0.03")).unwrap()
            );
            let withdraw = give_back("unpaid-gas", "A", "0").set("other_cash", Json::str("10"));
            deny_at(&mut f, withdraw, 600);
        }
        assert_eq!(
            restart.ledger().total(&asset("PM.YES")).unwrap(),
            Cash::ZERO
        );
        for (n, id) in ["A", "B"].into_iter().enumerate() {
            let a = restart
                .capital()
                .allocation_for_strategy(&strategy(id))
                .unwrap();
            if fee_asset == "POL" {
                let book = restart.ledger().strategy(&strategy(id)).unwrap();
                assert_eq!(
                    book.assets.balance(&asset("POL")).settlement_due,
                    cash(["0.02", "0.01"][n])
                );
                assert_eq!(
                    book.non_quote_fees[&asset("POL")],
                    cash(["0.02", "0.01"][n])
                );
            }
            assert_eq!(restart.capital().trading_limit(a).unwrap(), cash(limits[n]));
            assert_eq!(a.revolving.as_ref().unwrap().net, cash(net[n]));
            let view = restart.capital_book_view(&strategy(id), &Default::default()).unwrap();
            let profit = if fee_asset == "POL" { Json::Null } else { Json::str(net[n]) };
            assert_eq!(view.get("book_realized_profit"), Some(&profit));
            assert_eq!(
                restart
                    .ledger()
                    .strategy(&strategy(id))
                    .unwrap()
                    .realized_pnl,
                cash(net[n])
            );
        }
        events.extend(suffix);
        replay_history(&f, &opening, &events);
    }
}
