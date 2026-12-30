//! Isolation tests. Mode::Live exercises the production Core guards, with no service or wire.
use super::*;

fn reviewed_wallet(prediction: bool) -> (Fixture, Json) {
    if prediction {
        return (
            poly_recovery::wallet(Mode::Live),
            poly_recovery::authority(Mode::Live),
        );
    }
    let mut f = desk_mode(Mode::Live);
    f.core = EconomicCore::new(f.core.config().clone(), f.timeline.clone()).unwrap();
    f.core
        .install_balance(&asset("USDT"), cash("1000"))
        .unwrap();
    f.core
        .allocate(&f.strategy, &asset("USDT"), cash("1000"))
        .unwrap();
    (
        f,
        grant_mode("500", "500", true, Mode::Live),
    )
}

#[test]
fn registered_claim_uses_the_confirmed_route_on_activation_and_recovery() {
    let (mut f, grant) = reviewed_wallet(true);
    let id = InstrumentId::new(format!("pm.{}", "7".repeat(64))).unwrap();
    let grant = grant.set("instruments", Json::array(vec![Json::str(id.as_str())]));
    assert!(submit(&mut f, grant.clone()).is_err());
    let row = Json::object().set("market", Json::object()).set("asset_id", Json::str("512"))
        .set("fee_upper_bps", Json::int(50)).set("tick_size", Json::str("0.01"));
    f.core.register_personal_market(&id, &row, &f.logical, &f.mono).unwrap();
    committed(&mut f, grant);
    committed(&mut f, allocate("draw", "A", "300", "main-task"));
    let action = live_activation("100");
    assert!(submit(&mut f, action.clone()).is_err());
    let contract = action.get("contract").unwrap().clone();
    let definition = contract.get("definition").unwrap().clone().set("instrument", Json::str(id.as_str()));
    let contract = contract.set("config_digest", Json::str(Digest::of_json(&definition).hex()))
        .set("definition", definition);
    let exact = action.set("contract", contract);
    let receipt = committed(&mut f, exact.clone());
    f.core.drain_events();
    f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    assert_eq!(submit(&mut f, exact).unwrap(), CapitalSubmission::Durable(receipt));
    assert_eq!(f.core.capital().allocation_for_strategy(&strategy("A")).unwrap().bound_instrument.as_ref(), Some(&id));
}

fn trade_claim(f: &mut Fixture, slot: u32, side: Side, price: &str, gross: &str) {
    trade_claim_with_fee(f, slot, side, price, gross, "0");
}

fn trade_claim_with_fee(f: &mut Fixture, slot: u32, side: Side, price: &str, gross: &str, fee: &str) {
    let mut fill = contract_claim_fill(f, "A", slot, side, price, "100", fee);
    fill.gross_quote = Some(cash(gross));
    for _ in 0..2 {
        f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    }
}

fn contract_claim_fill(
    f: &mut Fixture, owner: &str, slot: u32, side: Side, price: &str, qty: &str, fee: &str,
) -> myrmeon_core::event::VenueReport {
    let mut proposal = make_proposal(
        f,
        &strategy(owner),
        slot,
        side,
        price,
        qty,
        Product::PredictionClaim,
        "PM.YES",
    );
    proposal.trigger_key.mode = f.core.config().descriptor.mode;
    proposal.decision_key.trigger_digest = proposal.trigger_key.digest();
    proposal.actions = vec![myrmeon_core::event::Action::PlaceNative {
        venue: VenueId::new("polymarket").unwrap(),
        instrument: InstrumentId::new("PM.YES").unwrap(),
        product: Product::PredictionClaim,
        side,
        price: Price::parse(price).unwrap(),
        qty: Qty::parse(qty).unwrap(),
        total_pusd: None,
        reduce_only: false,
        native_order: myrmeon_core::native_order::NativeOrder {
            order_type: "GTC".into(),
            ..Default::default()
        },
    }];
    let receipt = f.core.admit(&proposal, &f.logical, &f.mono, None).unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted);
    let order = &receipt.order_refs[0];
    let mut fill = fill_report(
        f,
        order,
        VenueReportKind::Filled,
        qty,
        price,
        fee,
        &format!("137:0x{:064x}:{slot}", u64::from(slot) + 1),
        "PM.YES",
    );
    fill.claim_position = Some(myrmeon_core::event::ClaimPosition {
        height: 100, log_index: u64::from(slot), block_hash: Digest::of(b"synthetic contract block"),
    });
    fill.venue = order.venue.clone();
    fill.fee_asset = asset("pUSD");
    fill.gross_quote = Some(fill.price.mul_qty_floor(fill.qty).unwrap());
    fill
}

fn claim_transfer(f: &Fixture, id: &str, to: &str, sources: &[(&str, &str)]) -> Json {
    command(id, "TRANSFER_POSITION")
        .set("task_id", Json::str("main-task"))
        .set("allocation_id", Json::str(to))
        .set("strategy_id", Json::str(to))
        .set("instrument", Json::str("PM.YES"))
        .set("asset", Json::str("PM.YES"))
        .set("financial_revision", Json::int(f.core.financial_revision() as i64))
        .set("sources", Json::array(sources.iter().map(|(source, qty)| {
            Json::object().set("source_strategy", Json::str(*source))
                .set("quantity", Json::str(*qty))
        }).collect()))
}

fn claim_contracts(mode: Mode) -> (Fixture, Json) {
    let mut f = poly_recovery::wallet(mode);
    let opening = f.core.to_state_json();
    committed(&mut f, poly_recovery::authority(mode));
    for owner in ["A", "B", "C"] {
        committed(&mut f, allocate(&format!("draw-{owner}"), owner, "100", "main-task"));
        committed(&mut f, desk_activation(&format!("run-{owner}"), owner, limits("100")));
    }
    (f, opening)
}

fn claim_costs(f: &Fixture, owner: &str) -> Vec<Cash> {
    f.core.ledger().strategy(&strategy(owner)).unwrap().lots.iter().map(|lot| lot.cost).collect()
}

#[test]
fn c8_live_transfer_orders_original_receipts_and_rejoins_partial_inverse() {
    for prior_buy in [true, false] {
        let (mut f, opening) = claim_contracts(Mode::Live);
        // Same timestamp throughout. Neither command source order nor a
        // prior position in the recipient proves which lot executed first.
        for (owner, log, price) in [("B", 10, "0.4"), ("C", 11, "0.5"), ("A", 2, "0.3")] {
            if owner == "B" && !prior_buy { continue; }
            let fill = contract_claim_fill(&mut f, owner, log, Side::Buy, price, "10", "0");
            f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
        }
        let together = claim_transfer(&f, "together", "B", &[("C", "10"), ("A", "10")]);
        committed(&mut f, together);
        let remaining = if prior_buy { vec![cash("4"), cash("5")] } else { vec![cash("5")] };
        let mut expected = vec![cash("3")];
        expected.extend_from_slice(&remaining);
        assert_eq!(claim_costs(&f, "B"), expected);
        let owner = strategy("B");
        let book = f.core.ledger().strategy(&owner).unwrap();
        let reversed = Json::array(book.lots.iter().rev().cloned().map(|l| l.to_state_json()).collect());
        let index = f.core.ledger().strategies().position(|(id, _)| id == &owner).unwrap().to_string();
        assert_snapshot_field_rejected(&f.core, &["ledger", "strategies", &index, "book"], "lots", Some(reversed));

        let mut events = f.core.drain_events();
        replay_history(&f, &opening, &events);
        f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        let inverse = claim_transfer(&f, "inverse", "A", &[("B", "4")]);
        committed(&mut f, inverse);
        assert_eq!(claim_costs(&f, "A"), vec![cash("1.2")]);
        let returned = claim_transfer(&f, "rejoin", "B", &[("A", "4")]);
        committed(&mut f, returned);
        assert_eq!(&claim_costs(&f, "B")[..2], &[cash("1.8"), cash("1.2")]);
        events.extend(f.core.drain_events());
        replay_history(&f, &opening, &events);
        let cut = f.core.to_state_json();
        f.core = EconomicCore::from_state_json(&cut).unwrap();
        let sale = contract_claim_fill(&mut f, "B", 20, Side::Sell, "0.6", "10", "0");
        f.core.apply_report(&sale, &f.logical, &f.mono).unwrap();
        assert_eq!(claim_costs(&f, "B"), remaining);
        let result = f.core.realized_performance(&owner).unwrap();
        assert_eq!(result.str_field("closed_entry_cost"), Ok("3"));
        assert_eq!(result.str_field("gross_realized_pnl"), Ok("3"));
        let tail = f.core.drain_events();
        replay_history(&f, &cut, &tail);
        events.extend(tail);
        replay_history(&f, &opening, &events);
    }
}

#[test]
fn c8_transfer_preserves_unproved_inventory_and_refuses_mixed_positions() {
    for proved in [None, Some("A"), Some("B")] {
        let (mut f, opening) = claim_contracts(Mode::LiveControlled);
        for (owner, log, price) in [("B", 10, "0.4"), ("A", 2, "0.3")] {
            let mut fill = contract_claim_fill(&mut f, owner, log, Side::Buy, price, "10", "0");
            if proved != Some(owner) { fill.claim_position = None; }
            f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
        }
        let move_lot = claim_transfer(&f, "takeover", "B", &[("A", "10")]);
        if proved.is_none() {
            committed(&mut f, move_lot);
            assert_eq!(claim_costs(&f, "B"), vec![cash("4"), cash("3")]);
        } else {
            let before = f.core.to_state_json();
            assert!(submit(&mut f, move_lot).is_err());
            assert_eq!(f.core.to_state_json(), before);
        }
        replay(&mut f, &opening);
    }
}

#[test]
fn reuse_after_loss_keeps_manual_700_and_managed_250_on_both_markets() {
    for prediction in [false, true] {
        let (mut f, grant) = reviewed_wallet(prediction);
        let opening = f.core.to_state_json();
        committed(&mut f, grant);
        let draw = allocate("draw", "A", "300", "main-task");
        let draw_receipt = committed(&mut f, draw.clone());
        let mut log = f.core.drain_events();
        f.core =
            EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        assert_eq!(
            submit(&mut f, draw).unwrap(),
            CapitalSubmission::Durable(draw_receipt)
        );
        let owner = strategy("A");
        assert!(f.core.capital().confirmed_contract(&owner).is_none());
        let first = live_activation("100");
        let receipt = committed(&mut f, first.clone());
        log.extend(f.core.drain_events());
        f.core =
            EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        assert_eq!(
            submit(&mut f, first).unwrap(),
            CapitalSubmission::Durable(receipt)
        );
        assert_eq!(f.core.pending_event_count(), 0);
        let cut = f.core.to_state_json();
        if prediction {
            trade_claim(&mut f, 1, Side::Buy, "0.75", "75");
            trade_claim(&mut f, 2, Side::Sell, "0.25", "25");
        } else {
            spot_trade(&mut f, "A", 1, Side::Buy, "100", "0");
            spot_trade(&mut f, "A", 2, Side::Sell, "50", "0");
        }
        let next = live_activation("30").set("command_id", Json::str("new-review"));
        let contract = next.get("contract").unwrap().clone();
        let definition = contract.get("definition").unwrap().clone().set(
            "instrument",
            Json::str(f.core.config().descriptor.instrument.as_str()),
        );
        let contract = contract
            .set(
                "config_digest",
                Json::str(Digest::of_json(&definition).hex()),
            )
            .set("definition", definition)
            .set("generation", Json::int(2))
            .set("expires_at_ms", Json::int(900));
        let next = next.set("contract", contract);
        deny_at(&mut f, next.clone(), 499);
        exit(&mut f, next);
        let quote = &f.core.config().quote;
        let book = f.core.capital().allocation("A").unwrap();
        assert_eq!(book.principal, cash("300"));
        assert_eq!(book.managed_principal().unwrap(), cash("250"));
        assert_eq!(f.core.capital().trading_limit(book).unwrap(), cash("250"));
        assert_eq!(f.core.capital().remaining_principal(), Some(cash("200")));
        assert_eq!(
            f.core
                .ledger()
                .strategy(&f.strategy)
                .unwrap()
                .assets
                .balance(quote)
                .free,
            cash("700")
        );
        assert_eq!(
            f.core
                .ledger()
                .strategy(&owner)
                .unwrap()
                .assets
                .balance(quote)
                .free,
            cash("250")
        );
        assert_eq!(
            f.core
                .capital()
                .active_contract(&owner, 600)
                .unwrap()
                .desk_order_cap()
                .unwrap(),
            cash("30")
        );
        let tail = f.core.drain_events();
        replay_history(&f, &cut, &tail);
        log.extend(tail);
        replay_history(&f, &opening, &log);
    }
}

#[test]
fn explicit_contract_cannot_borrow_a_later_draw_or_survive_a_split() {
    for change in [
        transfer("add", "ADD_PRINCIPAL", "A", "10"),
        split(&[("B", "10"), ("C", "10")]),
    ] {
        let (mut f, grant) = reviewed_wallet(false);
        let opening = f.core.to_state_json();
        committed(&mut f, grant);
        committed(&mut f, allocate("draw", "A", "300", "main-task"));
        committed(&mut f, live_activation("30"));
        deny_at(&mut f, change.clone(), 499);
        exit(&mut f, change);
        let mut log = f.core.drain_events();
        f.core =
            EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        assert!(f
            .core
            .capital()
            .active_contract(&strategy("A"), 100)
            .is_none());
        assert_eq!(
            admit_spot(&mut f, "A", 1, Side::Buy, "25")
                .disposition
                .code(),
            Some("CAPITAL_CONTRACT_AUTHORITY")
        );
        log.extend(f.core.drain_events());
        replay_history(&f, &opening, &log);
    }
}

#[test]
fn principal_edits_before_expiry_are_rejected_even_on_replay() {
    for prediction in [false, true] {
        for change in [
            transfer("add", "ADD_PRINCIPAL", "A", "10"),
            split(&[("B", "10"), ("C", "10")]),
        ] {
            let (mut f, grant) = reviewed_wallet(prediction);
            committed(&mut f, grant);
            committed(&mut f, allocate("draw", "A", "300", "main-task"));
            committed(&mut f, live_activation("100"));
            deny_at(&mut f, change.clone(), 499);
            f.core.drain_events();
            let before = f.core.to_state_json();
            exit(&mut f, change);
            let mut events = f.core.drain_events();
            replay_history(&f, &before, &events);

            // The same balanced posting at 499 precedes the contractual deadline of 500.
            let mut early = events.pop().unwrap();
            early.payload = early.payload.set("authority_time_ms", Json::int(499));
            early.payload_digest = Digest::of_json(&early.payload);
            early.event_id = early.compute_event_id();
            let mut restored = EconomicCore::from_state_json(&before).unwrap();
            assert!(restored.replay_event(&early).is_err());
            assert_eq!(restored.to_state_json(), before);
            assert_eq!(restored.pending_event_count(), 0);
        }
    }
}

#[test]
fn manual_is_reserved_before_first_ticket_and_before_first_grant() {
    for prediction in [false, true] {
        let (mut f, grant) = reviewed_wallet(prediction);
        let d = &f.core.config().descriptor;
        let mut forged = make_proposal(
            &f,
            &f.strategy,
            1,
            Side::Buy,
            "0.5",
            "20",
            d.product,
            d.instrument.as_str(),
        );
        forged.trigger_key.mode = d.mode;
        forged.decision_key.trigger_digest = forged.trigger_key.digest();
        if let myrmeon_core::event::Action::PlaceIoc { venue, .. } = &mut forged.actions[0] {
            *venue = d.venue.clone();
        }
        let opening = f.core.to_state_json();
        for step in [
            None,
            Some(grant),
            Some(allocate("draw", "A", "300", "main-task")),
        ] {
            if let Some(command) = step {
                committed(&mut f, command);
            }
            let before = f.core.to_state_json();
            assert!(f
                .core
                .record_rejection(&forged, "BEHAVIOR_CONFLICT", "forged", &f.logical, &f.mono)
                .is_err());
            assert!(f.core.admit(&forged, &f.logical, &f.mono, None).is_err());
            assert_eq!(f.core.to_state_json(), before);
        }
        replay(&mut f, &opening);
    }
}

#[test]
fn live_manual_worker_is_rejected_at_admission_replay_and_checkpoint() {
    let mut f = desk_mode(Mode::Live);
    f.core = EconomicCore::new(f.core.config().clone(), f.timeline.clone()).unwrap();
    f.core.install_balance(&asset("USDT"), cash("300")).unwrap();
    let opening = f.core.to_state_json();
    committed(&mut f, grant("300", true, None));
    let before = f.core.to_state_json();
    assert!(submit(&mut f, allocate("ticket-book", "desk-tickets", "300", "main-task")).is_err());
    assert_eq!(f.core.to_state_json(), before);
    committed(&mut f, allocate("book", "A", "300", "main-task"));
    let before = f.core.to_state_json();
    let once = activate("ticket", "A", 1, Some("once"));
    assert!(submit(&mut f, once).unwrap_err().to_string().contains("REINITIALIZE_REQUIRED"));
    for field in ["personal_ticket_floor_v1", "personal_ticket_cap_v1", "personal_market_v1"] {
        let cmd = activate("legacy", "A", 1, None);
        let contract = cmd.get("contract").unwrap().clone();
        let def = contract.get("definition").unwrap().clone().set(field, Json::str("1"));
        let old = cmd.set("contract", contract.set("definition", def));
        assert!(submit(&mut f, old).unwrap_err().to_string().contains("REINITIALIZE_REQUIRED"));
    }
    assert_eq!(f.core.to_state_json(), before);
    let mut history = f.core.drain_events();
    committed(&mut f, activate("approved", "A", 1, None));
    let activation = f.core.drain_events();
    let single = |contract: &Json| contract.clone()
        .set("kind", Json::str("SINGLE_EXECUTION"))
        .set("execution_id", Json::str("once"));
    let mut old = activation[0].clone();
    let command = old.payload.get("command").unwrap().clone();
    let contract = single(command.get("contract").unwrap());
    old.payload = old.payload.set("command", command.set("contract", contract));
    old.payload_digest = Digest::of_json(&old.payload);
    old.event_id = old.compute_event_id();
    let mut recovered = EconomicCore::from_state_json(&before).unwrap();
    assert!(recovered.replay_event(&old).unwrap_err().to_string().contains("REINITIALIZE_REQUIRED"));
    assert_eq!(recovered.to_state_json(), before);

    let body = f.core.semantic_snapshot();
    let capital = body.get("book_authority_v2").unwrap().clone();
    let contract = single(&capital.get("contracts").unwrap().as_array().unwrap()[0]);
    let old = body.set("book_authority_v2", capital.set("contracts", Json::array(vec![contract])));
    let digest = Digest::of_json(&old);
    let error = EconomicCore::from_state_json(&old.set("digest", Json::str(digest.hex()))).err().unwrap();
    assert!(error.to_string().contains("REINITIALIZE_REQUIRED"), "{error}");
    history.extend(activation);
    replay_history(&f, &opening, &history);
}

#[test]
fn expired_generation_stays_closed_when_draw_then_split_restore_the_opening_balance() {
    let (mut f, grant) = reviewed_wallet(false);
    let opening = f.core.to_state_json();
    committed(&mut f, grant);
    committed(&mut f, allocate("draw", "A", "300", "main-task"));
    committed(&mut f, live_activation("30"));
    exit(&mut f, transfer("add", "ADD_PRINCIPAL", "A", "20"));
    exit(&mut f, split(&[("B", "10"), ("C", "10")]));
    let mut log = f.core.drain_events();
    f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    assert_eq!(
        f.core.capital().allocation("A").unwrap().principal,
        cash("300")
    );
    assert!(f
        .core
        .capital()
        .active_contract(&strategy("A"), 100)
        .is_none());
    assert_eq!(
        admit_spot(&mut f, "A", 1, Side::Buy, "25")
            .disposition
            .code(),
        Some("CAPITAL_CONTRACT_AUTHORITY")
    );
    log.extend(f.core.drain_events());
    replay_history(&f, &opening, &log);
}

#[test]
fn observed_expiry_survives_clock_reversal_and_both_checkpoint_forms() {
    for prediction in [false, true] {
        let (mut f, grant) = reviewed_wallet(prediction);
        let owner = strategy("A");
        let opening = f.core.to_state_json();
        let observe = |f: &mut Fixture, now| {
            f.core.observe_desk_expiry(&owner, now, &f.logical, &f.mono).unwrap()
        };
        assert!(!observe(&mut f, 500));
        committed(&mut f, grant);
        committed(&mut f, allocate("draw", "A", "300", "main-task"));
        let activation = live_activation("30");
        let receipt = pending(&mut f, activation.clone());
        assert!(!observe(&mut f, 500));
        ack(&mut f, &receipt);
        assert!(!observe(&mut f, 499));
        let mut log = f.core.drain_events();
        let before = f.core.to_state_json();
        // Historical as-of queries have no write authority.
        assert!(f.core.capital().active_contract(&owner, 600).is_none());
        assert!(f.core.capital().active_contract(&owner, 499).is_some());
        assert_eq!(f.core.to_state_json(), before);
        let revision = f.core.financial_revision();
        assert!(observe(&mut f, 500));
        assert!(!observe(&mut f, 600));
        assert!(!observe(&mut f, 499));
        assert_eq!(f.core.financial_revision(), revision + 1);
        assert_eq!(f.core.pending_event_count(), 1);
        assert!(f.core.pending_capital_receipt().is_none());
        assert_eq!(submit(&mut f, activation).unwrap(), CapitalSubmission::Durable(receipt));
        assert_eq!(f.core.capital().allocation("A").unwrap().principal, cash("300"));
        assert!(f.core.capital().active_contract(&owner, 499).is_none());
        log.extend(f.core.drain_events());
        for (key, value) in [
            ("authority_time_ms", Json::int(499)),
            ("expires_at_ms", Json::int(499)),
            ("generation", Json::int(2)),
            ("contract_id", Json::str("other")),
            ("command", Json::object()),
        ] {
            let mut forged = log.last().unwrap().clone();
            forged.payload = forged.payload.set(key, value);
            forged.payload_digest = Digest::of_json(&forged.payload);
            forged.event_id = forged.compute_event_id();
            let mut copy = EconomicCore::from_state_json(&before).unwrap();
            assert!(copy.replay_event(&forged).is_err());
            assert_eq!(copy.to_state_json(), before);
        }
        for image in [f.core.recovery_image().unwrap(), f.core.compact_recovery_image().unwrap()] {
            f.core = EconomicCore::from_recovery_image(image).unwrap();
            assert!(f.core.capital().active_contract(&owner, 499).is_none());
        }
        if !prediction {
            assert_eq!(
                admit_spot(&mut f, "A", 1, Side::Buy, "25").disposition.code(),
                Some("CAPITAL_CONTRACT_AUTHORITY")
            );
            log.extend(f.core.drain_events());
        }
        replay_history(&f, &opening, &log);
    }
}

#[test]
fn expiry_preserves_pending_spot_order_and_late_fill_ownership() {
    for ending in ["expiry", "end", "revoke"] {
        pending_order_after_close(ending);
    }
}

fn pending_order_after_close(ending: &str) {
    let (mut f, grant) = reviewed_wallet(false);
    let opening = f.core.to_state_json();
    committed(&mut f, grant);
    committed(&mut f, allocate("draw", "A", "300", "main-task"));
    committed(&mut f, live_activation("30"));
    let order = admit_spot(&mut f, "A", 1, Side::Buy, "25").order_refs.remove(0);
    let id = &order.logical_order_id;
    let owner = f.core.capital().order_owner(id).unwrap().clone();
    let desk = strategy("desk-tickets");
    assert_eq!(f.core.spendable_cash(&desk).unwrap(), cash("700"));
    match ending {
        "expiry" => assert!(f.core.observe_desk_expiry(&strategy("A"), 501, &f.logical, &f.mono).unwrap()),
        "revoke" => {
            let receipt = pending(&mut f, command("withdraw", "REVOKE"));
            assert_eq!(f.core.spendable_cash(&desk).unwrap(), cash("700"));
            ack(&mut f, &receipt);
        }
        _ => {
            let a = strategy("A");
            let hash = Digest::of_json(&f.core.capital().contract(&a).unwrap().to_json());
            let stop = Digest::of(b"bound stop");
            assert!(f.core.observe_contract_end(&a, stop, stop, &f.logical, &f.mono).is_err());
            assert!(f.core.observe_contract_end(&a, hash, stop, &f.logical, &f.mono).unwrap());
            assert!(!f.core.observe_contract_end(&a, hash, stop, &f.logical, &f.mono).unwrap());
        }
    }
    let mut log = f.core.drain_events();
    f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    assert_eq!(f.core.capital().order_owner(id), Some(&owner));
    assert_eq!(f.core.spendable_cash(&desk).unwrap(), cash("1000").checked_sub(order.reserved_cash).unwrap());
    assert_eq!(f.core.order(id).unwrap().reserved_cash, order.reserved_cash);
    // A canceled order releases the entire hold once, without reopening
    // the contract. Exercise a late execution from the same cut below.
    let held = f.core.compact_recovery_image().unwrap();
    let mut cancel = fill_report(&f, &order, VenueReportKind::Canceled, "0", "25", "0", "", "BTCUSDT");
    cancel.venue = order.venue.clone();
    cancel.native_trade_id = None;
    for _ in 0..2 {
        f.core.apply_report(&cancel, &f.logical, &f.mono).unwrap();
        assert_eq!(f.core.spendable_cash(&desk).unwrap(), cash("1000"));
    }
    let mut canceled = log.clone();
    canceled.extend(f.core.drain_events());
    replay_history(&f, &opening, &canceled);
    f.core = EconomicCore::from_recovery_image(held).unwrap();
    let mut fill = fill_report(&f, &order, VenueReportKind::Filled, "1", "25", "0", "late", "BTCUSDT");
    fill.venue = order.venue.clone();
    fill.gross_quote = Some(cash("25"));
    for _ in 0..2 {
        f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    }
    assert_eq!(f.core.order(id).unwrap().state, OrderState::Filled);
    assert_eq!(free(&f, "A"), cash("275"));
    assert_eq!(free(&f, "desk-tickets"), cash("700"));
    assert_eq!(f.core.spendable_cash(&desk).unwrap(), cash("975"));
    assert!(f.core.capital().active_contract(&strategy("A"), 499).is_none());
    log.extend(f.core.drain_events());
    replay_history(&f, &opening, &log);
}

#[test]
fn fresh_desk_rejects_old_journal_and_snapshot_even_with_valid_digests() {
    let (mut f, grant) = reviewed_wallet(false);
    let opening = f.core.to_state_json();
    committed(&mut f, grant);
    committed(&mut f, allocate("draw", "A", "300", "main-task"));
    committed(&mut f, live_activation("30"));
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    for event in f.core.drain_events() {
        let schema = match event.payload.get("command").unwrap().str_field("action").unwrap() {
            "AUTHORIZE" => "myrmeon-capital-authorization/1",
            _ => "myrmeon-capital-management/6",
        };
        assert_eq!(event.payload.str_field("schema"), Ok(schema));
        let mut old = event.clone();
        old.payload = old.payload.set("schema", Json::str("myrmeon-capital-management/5"));
        old.payload_digest = Digest::of_json(&old.payload);
        old.event_id = old.compute_event_id();
        let before = replay.semantic_digest();
        let error = replay.replay_event(&old).unwrap_err();
        assert!(error.to_string().contains("REINITIALIZE_REQUIRED"), "{error}");
        assert_eq!(replay.semantic_digest(), before);
        replay.replay_event(&event).unwrap();
    }
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
    let body = f.core.semantic_snapshot();
    let desk = body.get("book_authority_v2").unwrap().clone();
    assert_eq!(desk.str_field("schema"), Ok("myrmeon-capital-state/4"));
    let old = body.set("book_authority_v2", desk.set("schema", Json::str("myrmeon-capital-state/3")));
    let digest = Digest::of_json(&old);
    let error = EconomicCore::from_state_json(&old.set("digest", Json::str(digest.hex()))).err().unwrap();
    assert!(error.to_string().contains("REINITIALIZE_REQUIRED"), "{error}");
    assert!(EconomicCore::from_state_json(&f.core.to_state_json()).is_ok());
}

#[test]
fn snapshots_require_instrument_scope_and_complete_principal_and_fee_provenance() {
    for manual in [false, true] {
        let (mut f, authority) = if manual {
            reviewed_wallet(false)
        } else {
            (spot_core(), grant("500", true, None))
        };
        let opening = f.core.to_state_json();
        committed(&mut f, authority);
        committed(&mut f, allocate("draw", "A", "300", "main-task"));
        for key in ["instruments", "principal_sources", "unattributed_cost_cut"] {
            let mut body = f.core.semantic_snapshot();
            let Json::Object(fields) = &mut body else { unreachable!() };
            let Some(Json::Object(capital)) = fields.get_mut("book_authority_v2") else { unreachable!() };
            let row = if key == "instruments" {
                capital.get_mut("grant").unwrap()
            } else {
                let Some(Json::Array(rows)) = capital.get_mut("allocations") else { unreachable!() };
                &mut rows[0]
            };
            let Json::Object(row) = row else { unreachable!() };
            assert!(row.remove(key).is_some());
            let digest = Digest::of_json(&body);
            let err = EconomicCore::from_state_json(&body.set("digest", Json::str(digest.hex()))).err().unwrap();
            assert!(err.to_string().contains("REINITIALIZE_REQUIRED"), "{key}: {err}");
        }
        replay(&mut f, &opening);
    }
}

// The same realized cash outcome on each venue, with unique duplicate-safe fill ids.
fn round_trip(f: &mut Fixture, slot: u32, gain: bool) {
    if f.core.config().descriptor.product == Product::PredictionClaim {
        let (buy, sell) = if gain {
            (("0.25", "25"), ("0.75", "75"))
        } else {
            (("0.75", "75"), ("0.25", "25"))
        };
        trade_claim(f, slot, Side::Buy, buy.0, buy.1);
        trade_claim(f, slot + 1, Side::Sell, sell.0, sell.1);
    } else {
        let (buy, sell) = if gain { ("50", "100") } else { ("100", "50") };
        spot_trade(f, "A", slot, Side::Buy, buy, "0");
        spot_trade(f, "A", slot + 1, Side::Sell, sell, "0");
    }
}

fn funded(prediction: bool) -> (Fixture, Json) {
    let (mut f, grant) = reviewed_wallet(prediction);
    let opening = f.core.to_state_json();
    committed(&mut f, grant);
    committed(&mut f, allocate("draw", "A", "300", "main-task"));
    // The per-order ceiling is independent of the current book balance.
    committed(&mut f, live_activation("400"));
    (f, opening)
}

fn close_contract(f: &mut Fixture) {
    assert!(f.core.observe_desk_expiry(&strategy("A"), 500, &f.logical, &f.mono).unwrap());
    assert!(f.core.capital().active_contract(&strategy("A"), 100).is_none());
}

#[test]
fn profit_first_returns_cross_principal_only_after_spending_surplus() {
    for prediction in [false, true] {
        let (mut f, opening) = funded(prediction);
        round_trip(&mut f, 1, true);
        let quote = f.core.config().quote.clone();
        let a = f.core.capital().allocation("A").unwrap();
        assert_eq!(f.core.capital().trading_limit(a).unwrap(), cash("350"));
        assert_eq!(flat_profit(&f, "A"), "50");
        let take = give_back("take", "A", "0").set("other_cash", Json::str("35"));
        deny_at(&mut f, take.clone(), 499);
        deny_at(&mut f, split(&[("B", "15"), ("C", "20")]), 499);
        close_contract(&mut f);
        for wrong in [
            give_back("all-principal", "A", "35"),
            give_back("mixed", "A", "1").set("other_cash", Json::str("34")),
            give_back("excess", "A", "0").set("other_cash", Json::str("50.00000001")),
            give_back("overdraft", "A", "300.00000001").set("other_cash", Json::str("50")),
        ] {
            deny_at(&mut f, wrong, 600);
        }
        let first = pending(&mut f, take.clone());
        assert_eq!(first.effect.str_field("returned_principal"), Ok("0"));
        assert_eq!(first.effect.str_field("other_cash"), Ok("35"));
        assert_eq!(free(&f, "desk-tickets"), cash("700"));
        assert_eq!(free(&f, "A"), cash("315"));
        assert_eq!(submit(&mut f, take.clone()).unwrap(), CapitalSubmission::Pending(first.clone()));
        let mut restarted = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        restarted.ack_capital_command(first.epoch, first.sequence, first.event_id).unwrap();
        ack(&mut f, &first);
        assert_eq!(restarted.semantic_digest(), f.core.semantic_digest());
        check_desk(&f, "735", "300", "0", "200");
        let mut history = f.core.drain_events();
        f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        assert_eq!(submit(&mut f, take).unwrap(), CapitalSubmission::Durable(first));
        assert_eq!(f.core.pending_event_count(), 0);
        let cut = f.core.to_state_json();
        committed(&mut f, give_back("mixed-return", "A", "1").set("other_cash", Json::str("15")));
        assert_eq!(free(&f, "A"), cash("299"));
        check_desk(&f, "751", "299", "0", "201");
        assert_eq!(flat_profit(&f, "A"), "50");
        committed(&mut f, give_back("last", "A", "299"));
        check_desk(&f, "1050", "0", "0", "500");
        assert!(f.core.verified_revolving_exit(&strategy("A")).unwrap());
        assert_eq!(flat_profit(&f, "A"), "50");
        assert_eq!(f.core.ledger().total(&quote).unwrap(), cash("1050"));
        deny_at(&mut f, allocate("not-profit-credit", "B", "500.00000001", "main-task"), 600);
        let tail = f.core.drain_events();
        replay_history(&f, &cut, &tail);
        history.extend(tail);
        replay_history(&f, &opening, &history);
    }
}

#[test]
fn equal_flat_cash_preserves_different_principal_losses_across_checkpoints() {
    for prediction in [false, true] {
        for first_gain in [true, false] {
            let (mut f, opening) = funded(prediction);
            round_trip(&mut f, 1, first_gain);
            let mut log = f.core.drain_events();
            f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
            round_trip(&mut f, 3, !first_gain);
            close_contract(&mut f);
            let (principal, other, remaining) = if first_gain {
                ("300", "0", "500")
            } else {
                ("250", "50", "450")
            };
            check_desk(&f, "700", principal, other, "200");
            assert_eq!(free(&f, "A"), cash("300"));
            assert_eq!(flat_profit(&f, "A"), "0");
            let a = f.core.capital().allocation("A").unwrap();
            assert_eq!(a.surplus().unwrap(), cash(other));
            assert_eq!(f.core.capital().trading_limit(a).unwrap(), cash("300"));
            committed(&mut f, give_back("full", "A", principal).set("other_cash", Json::str(other)));
            check_desk(&f, "1000", "0", other, remaining);
            assert_eq!(flat_profit(&f, "A"), "0");
            committed(&mut f, allocate("rotate", "B", remaining, "main-task"));
            deny_at(&mut f, transfer("top-up", "ADD_PRINCIPAL", "B", "0.00000001"), 600);
            assert_eq!(f.core.ledger().total(&f.core.config().quote).unwrap(), cash("1000"));
            log.extend(f.core.drain_events());
            replay_history(&f, &opening, &log);
        }
    }
}

#[test]
fn grant_expiry_needs_no_later_posting_and_survives_clock_reversal() {
    for prediction in [false, true] {
        for funded_book in [false, true] {
            let (mut f, grant) = reviewed_wallet(prediction);
            let opening = f.core.to_state_json();
            let observe = |f: &mut Fixture, now| {
                f.core.observe_grant_expiry(now, &f.logical, &f.mono).unwrap()
            };
            assert!(!observe(&mut f, 1000));
            let receipt = committed(&mut f, grant.clone());
            if funded_book {
                committed(&mut f, allocate("draw", "A", "300", "main-task"));
                committed(&mut f, live_activation("100"));
                round_trip(&mut f, 1, true);
            }
            assert!(!observe(&mut f, 999));
            let mut log = f.core.drain_events();
            let before = f.core.to_state_json();
            let revision = f.core.financial_revision();
            assert!(observe(&mut f, 1000));
            assert!(!observe(&mut f, 1001));
            assert!(!observe(&mut f, 100));
            assert_eq!(f.core.financial_revision(), revision + 1);
            assert!(f.core.capital().grant_expired());
            assert!(!f.core.capital().grant().unwrap().revoked);
            let expiry = f.core.drain_events();
            assert_eq!(expiry.len(), 1);
            for (key, value) in [
                ("authority_time_ms", Json::int(999)),
                ("generation", Json::int(2)),
                ("expires_at_ms", Json::int(999)),
                ("grant_id", Json::str("wrong")),
            ] {
                let mut forged = expiry[0].clone();
                forged.payload = forged.payload.set(key, value);
                forged.payload_digest = Digest::of_json(&forged.payload);
                forged.event_id = forged.compute_event_id();
                let mut copy = EconomicCore::from_state_json(&before).unwrap();
                assert!(copy.replay_event(&forged).is_err());
                assert_eq!(copy.to_state_json(), before);
            }
            log.extend(expiry);
            for image in [f.core.recovery_image().unwrap(), f.core.compact_recovery_image().unwrap()] {
                f.core = EconomicCore::from_recovery_image(image).unwrap();
                assert!(f.core.capital().grant_expired());
                if funded_book {
                    let book = f.core.capital().allocation("A").unwrap().revolving.as_ref().unwrap();
                    assert_eq!(book.closed_contract_generation, 1);
                }
                assert!(f.core.capital().active_contract(&strategy("A"), 200).is_none());
                assert_eq!(submit(&mut f, grant.clone()).unwrap(), CapitalSubmission::Durable(receipt.clone()));
                deny_at(&mut f, allocate("new", "B", "50", "main-task"), 200);
                if funded_book {
                    deny_at(&mut f, transfer("topup", "ADD_PRINCIPAL", "A", "1"), 200);
                    deny_at(&mut f, give_back("bypass-review", "A", "1"), 200);
                }
            }
            replay_history(&f, &opening, &log);
            if funded_book {
                let row = reviewed_exit(&f, "0").set("other_cash", Json::str("35"));
                exit(&mut f, row);
                check_desk(&f, "735", "300", "0", "200");
                assert_eq!(free(&f, "A"), cash("315"));
                assert!(f.core.capital().grant_expired());
                log.extend(f.core.drain_events());
                replay_history(&f, &opening, &log);
            }
        }
    }
}

#[test]
fn one_or_two_destinations_keep_transfers_out_of_realized_pnl_and_loss_release() {
    for prediction in [false, true] {
        let (mut f, opening) = funded(prediction);
        round_trip(&mut f, 1, true);
        close_contract(&mut f);
        let first = split(&[("B", "15")]);
        let receipt = pending(&mut f, first.clone());
        assert_eq!(free(&f, "A"), cash("335"));
        assert_eq!(free(&f, "B"), Cash::ZERO);
        assert!(submit(&mut f, allocate("blocked", "C", "10", "main-task")).is_err());
        let mut restart = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        restart.ack_capital_command(receipt.epoch, receipt.sequence, receipt.event_id).unwrap();
        ack(&mut f, &receipt);
        assert_eq!(restart.semantic_digest(), f.core.semantic_digest());
        check_desk(&f, "700", "300", "0", "200");
        assert_eq!(free(&f, "B"), cash("15"));
        let b = f.core.capital().allocation("B").unwrap();
        assert_eq!(b.managed_principal().unwrap(), Cash::ZERO);
        assert_eq!(b.surplus().unwrap(), cash("15"));
        assert_eq!(f.core.capital().trading_limit(b).unwrap(), cash("15"));
        assert_eq!(flat_profit(&f, "B"), "0");
        let mut log = f.core.drain_events();
        f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        assert_eq!(submit(&mut f, first).unwrap(), CapitalSubmission::Durable(receipt));
        let two = split(&[("B", "35"), ("C", "25")]).set("command_id", Json::str("second"));
        committed(&mut f, two);
        assert_eq!(free(&f, "A"), cash("275"));
        assert_eq!(free(&f, "B"), cash("50"));
        assert_eq!(free(&f, "C"), cash("25"));
        let a = f.core.capital().allocation("A").unwrap();
        let b = f.core.capital().allocation("B").unwrap();
        let c = f.core.capital().allocation("C").unwrap();
        assert_eq!(a.net_inflow().unwrap(), cash("225"));
        assert_eq!(a.surplus().unwrap(), Cash::ZERO);
        assert_eq!(b.net_inflow().unwrap().checked_add(c.net_inflow().unwrap()).unwrap(), cash("75"));
        assert_eq!(b.surplus().unwrap().checked_add(c.surplus().unwrap()).unwrap(), cash("50"));
        assert_eq!(flat_profit(&f, "A"), "50");
        assert_eq!(flat_profit(&f, "B"), "0");
        assert_eq!(flat_profit(&f, "C"), "0");
        check_desk(&f, "700", "300", "0", "200");
        for (id, total) in [("B", "50"), ("C", "25")] {
            let a = f.core.capital().allocation(id).unwrap();
            let (principal, other) = a.return_parts(cash(total)).unwrap();
            let row = give_back(id, id, &principal.to_canonical()).set("other_cash", Json::str(other.to_canonical()));
            committed(&mut f, row);
            assert!(f.core.verified_revolving_exit(&strategy(id)).unwrap());
            assert_eq!(flat_profit(&f, id), "0");
        }
        check_desk(&f, "775", "275", "0", "225");
        assert_eq!(f.core.ledger().total(&f.core.config().quote).unwrap(), cash("1050"));
        log.extend(f.core.drain_events());
        replay_history(&f, &opening, &log);
    }
}

#[test]
fn transfers_require_authorized_idle_destination_and_are_atomic() {
    for prediction in [false, true] {
        let (mut f, opening) = funded(prediction);
        committed(&mut f, allocate("other", "B", "100", "main-task"));
        committed(&mut f, allocate("fixed", "C", "50", "main-task")
            .set("allow_additional_principal", Json::Bool(false)));
        close_contract(&mut f);
        committed(&mut f, desk_activation("run-b", "B", limits("100")));
        deny_at(&mut f, split(&[("B", "10")]), 499);
        assert!(f.core.observe_desk_expiry(&strategy("B"), 500, &f.logical, &f.mono).unwrap());
        for legs in [
            vec![("B", "10"), ("C", "15")],
            vec![("B", "10"), ("B", "15")],
            vec![("B", "10"), ("A", "15")],
            vec![("desk-tickets", "1")],
            vec![("B", "300.00000001")],
        ] {
            deny_at(&mut f, split(&legs), 600);
        }
        assert_eq!(free(&f, "A"), cash("300"));
        assert_eq!(free(&f, "B"), cash("100"));
        assert_eq!(free(&f, "C"), cash("50"));
        committed(&mut f, split(&[("B", "25")]));
        assert_eq!(free(&f, "A"), cash("275"));
        assert_eq!(free(&f, "B"), cash("125"));
        check_desk(&f, "550", "450", "0", "50");
        replay(&mut f, &opening);
    }
}

fn renewal(grant: &Json, limit: &str, task_limit: &str) -> Json {
    let task = grant.get("task_limits").unwrap().get("main-task").unwrap().clone()
        .set("max_principal", Json::str(task_limit));
    grant.clone()
        .set("command_id", Json::str("renew"))
        .set("grant_generation", Json::int(2))
        .set("principal_limit", Json::str(limit))
        .set("task_limits", Json::object().set("main-task", task))
}

#[test]
fn renewed_budget_preserves_loss_and_requires_a_separate_posting() {
    for prediction in [false, true] {
        let (mut f, grant) = reviewed_wallet(prediction);
        let opening = f.core.to_state_json();
        let grant = grant.set("instruments", Json::array(vec![Json::str(f.core.config().descriptor.instrument.as_str())]));
        let larger = renewal(&grant, "700", "700");
        let command = CapitalCommand::from_json(&larger).unwrap();
        assert_eq!(command.to_json(), larger);
        assert_eq!(larger.str_field("action"), Ok("AUTHORIZE"));
        assert!(command.is_operator_command());
        deny_at(&mut f, larger.clone(), 100);
        committed(&mut f, grant.clone());
        committed(&mut f, allocate("draw", "A", "300", "main-task"));
        committed(&mut f, live_activation("100"));
        round_trip(&mut f, 1, false);
        close_contract(&mut f);
        check_desk(&f, "700", "250", "50", "200");
        let scope = grant.get("principal_source").unwrap().clone()
            .set("rotation_tasks", Json::array(vec![]));
        for invalid in [
            larger.clone().set("expires_at_ms", Json::int(600)),
            larger.clone().set("principal_source", scope),
            larger.clone().set("principal", Json::str("agent")),
            larger.clone().set("credential_binding", Json::str(Digest::of(b"other").hex())),
            renewal(&grant, "100000.00000001", "100000.00000001"),
            renewal(&grant, "299.99999999", "299.99999999"),
            renewal(&grant, "500", "299.99999999"),
            renewal(&grant, "500", "500.00000001"),
            larger.clone().set("grant_generation", Json::int(3)),
        ] {
            deny_at(&mut f, invalid, 600);
        }
        let old = transfer("stale", "ADD_PRINCIPAL", "A", "10");
        let more = transfer("more", "ADD_PRINCIPAL", "A", "400").set("grant_generation", Json::int(2));
        let before_review = f.core.to_state_json();
        let receipt = pending(&mut f, larger.clone());
        assert!(f.core.capital().confirmed_grant().is_none());
        deny_at(&mut f, more.clone(), 600);
        ack(&mut f, &receipt);
        assert_eq!(free(&f, "desk-tickets"), cash("700"));
        assert_eq!(free(&f, "A"), cash("250"));
        assert!(f.core.capital().active_contract(&strategy("A"), 100).is_none());
        assert_eq!(f.core.capital().remaining_principal(), Some(cash("400")));
        assert_eq!(f.core.capital().remaining_task_principal("main-task"), Some(cash("400")));
        assert_eq!(f.core.capital().grant().unwrap().generation, 2);
        assert_eq!(f.core.capital().grant().unwrap().expires_at_ms, Some(1000));
        let mut log = f.core.drain_events();
        let mut forged = log.last().unwrap().clone();
        // Recompute the outer event digest. A budget below the outstanding loss
        // and cash commitment must still fail economic validation on replay.
        forged.payload = forged.payload.set("command", renewal(&grant, "250", "250"));
        forged.payload_digest = Digest::of_json(&forged.payload);
        forged.event_id = forged.compute_event_id();
        let mut replay = EconomicCore::from_state_json(&before_review).unwrap();
        assert!(replay.replay_event(&forged).is_err());
        assert_eq!(replay.to_state_json(), before_review);
        f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        assert_eq!(submit(&mut f, larger).unwrap(), CapitalSubmission::Durable(receipt));
        deny_at(&mut f, old, 600);
        deny_at(&mut f, more.clone().set("amount", Json::str("400.00000001")), 600);
        committed(&mut f, more);
        assert_eq!(free(&f, "desk-tickets"), cash("300"));
        assert_eq!(free(&f, "A"), cash("650"));
        assert_eq!(f.core.capital().remaining_principal(), Some(Cash::ZERO));
        assert_eq!(f.core.capital().allocation("A").unwrap().revolving.as_ref().unwrap().loss, cash("50"));
        assert_eq!(flat_profit(&f, "A"), "-50");
        log.extend(f.core.drain_events());
        replay_history(&f, &opening, &log);
    }
}

#[test]
fn fifo_fee_basis_and_charged_loss_agree_with_oms_on_every_restart() {
    for prediction in [false, true] {
        let (mut f, opening) = funded(prediction);
        let mut log = Vec::new();
        let owner = strategy("A");
        for (slot, side, quote, price, fee, free_cash, net, recognized, loss) in [
            (1, Side::Buy, "50", "0.5", "1", "249", "0", "0", "0"),
            (2, Side::Buy, "40", "0.4", "2", "207", "0", "0", "0"),
            (3, Side::Sell, "39", "0.39", "0.5", "245.5", "-12.5", "1", "12.5"),
            (4, Side::Sell, "61", "0.61", "1", "305.5", "5.5", "3", "12.5"),
        ] {
            if prediction {
                trade_claim_with_fee(&mut f, slot, side, price, quote, fee);
            } else {
                spot_trade(&mut f, "A", slot, side, quote, fee);
            }
            assert_eq!(free(&f, "A"), cash(free_cash));
            let a = f.core.capital().allocation("A").unwrap();
            let r = a.revolving.as_ref().unwrap();
            assert_eq!(r.net, cash(net));
            assert_eq!(r.loss, cash(loss));
            let perf = f.core.realized_performance(&owner).unwrap();
            assert_eq!(perf.str_field("net_realized_pnl"), Ok(net));
            assert_eq!(perf.str_field("realized_buy_fees"), Ok(recognized));
            if slot < 4 {
                deny_at(&mut f, give_back("held", "A", "1"), 600);
                deny_at(&mut f, split(&[("B", "1")]), 600);
            }
            log.extend(f.core.drain_events());
            replay_history(&f, &opening, &log);
            f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
            if slot == 3 {
                let lot = ["ledger", "strategies", "0", "book", "lots", "0"];
                assert_snapshot_field_rejected(&f.core, &lot, "entry_fee", Some(Json::str("1")));
                assert_snapshot_field_rejected(&f.core, &lot, "delivered", Some(Json::str("200")));
            }
        }
        close_contract(&mut f);
        committed(&mut f, give_back("exit", "A", "287.5").set("other_cash", Json::str("18")));
        check_desk(&f, "1005.5", "0", "12.5", "487.5");
        assert_eq!(flat_profit(&f, "A"), "5.5");
        log.extend(f.core.drain_events());
        replay_history(&f, &opening, &log);
    }
}

#[test]
fn transferred_surplus_can_trade_without_a_second_principal_charge() {
    let (mut f, opening) = funded(false);
    round_trip(&mut f, 1, true);
    close_contract(&mut f);
    committed(&mut f, split(&[("B", "50")]));
    committed(&mut f, desk_activation("run-b", "B", limits("100")));
    spot_trade(&mut f, "B", 3, Side::Buy, "25", "0.15");
    spot_trade(&mut f, "B", 4, Side::Sell, "15", "0.1");
    let b = f.core.capital().allocation("B").unwrap();
    assert_eq!(b.principal, Cash::ZERO);
    assert_eq!(b.surplus().unwrap(), cash("39.75"));
    assert_eq!(flat_profit(&f, "B"), "-10.25");
    assert!(f.core.capital().active_contract(&strategy("B"), 101).is_some());
    check_desk(&f, "700", "300", "0", "200");
    exit(&mut f, give_back("other-only", "B", "0").set("other_cash", Json::str("39.75")));
    check_desk(&f, "739.75", "300", "0", "200");
    assert_eq!(flat_profit(&f, "A"), "50");
    assert_eq!(flat_profit(&f, "B"), "-10.25");
    assert!(f.core.verified_revolving_exit(&strategy("B")).unwrap());
    replay(&mut f, &opening);
}

#[test]
fn renewal_cannot_reopen_a_revoked_or_expired_generation_after_clock_reversal() {
    for prediction in [false, true] {
        for revoke in [false, true] {
            let (mut f, grant) = reviewed_wallet(prediction);
            let opening = f.core.to_state_json();
            let grant = grant.set("instruments", Json::array(vec![Json::str(f.core.config().descriptor.instrument.as_str())]));
            let same_deadline = renewal(&grant, "700", "700");
            let extended = same_deadline.clone().set("expires_at_ms", Json::int(2000));
            committed(&mut f, grant);
            committed(&mut f, allocate("draw", "A", "300", "main-task"));
            committed(&mut f, live_activation("100"));
            deny_at(&mut f, same_deadline.clone(), 1000);
            if revoke {
                committed(&mut f, command("stop", "REVOKE"));
            } else {
                assert!(f.core.observe_grant_expiry(1000, &f.logical, &f.mono).unwrap());
            }
            deny_at(&mut f, same_deadline.clone(), 100);
            let mut log = f.core.drain_events();
            replay_history(&f, &opening, &log);
            f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
            deny_at(&mut f, same_deadline.clone().set("expires_at_ms", Json::int(999)), 100);
            deny_at(&mut f, same_deadline, 100);
            if revoke {
                deny_at(&mut f, extended, 100);
                assert_eq!(f.core.capital().grant().unwrap().generation, 1);
            } else {
                committed(&mut f, extended);
                assert_eq!(f.core.capital().grant().unwrap().generation, 2);
                assert_eq!(f.core.capital().remaining_principal(), Some(cash("400")));
                assert!(!f.core.capital().grant_expired());
                let book = f.core.capital().allocation("A").unwrap().revolving.as_ref().unwrap();
                assert_eq!(book.closed_contract_generation, 1);
            }
            assert!(f.core.capital().active_contract(&strategy("A"), 100).is_none());
            assert_eq!(free(&f, "desk-tickets"), cash("700"));
            assert_eq!(free(&f, "A"), cash("300"));
            log.extend(f.core.drain_events());
            replay_history(&f, &opening, &log);
        }
    }
}

#[test]
fn renewal_can_reduce_to_the_committed_floor_but_cannot_release_a_loss() {
    for prediction in [false, true] {
        for expiry in [601, 1000, 2000] {
            let (mut f, grant) = reviewed_wallet(prediction);
            let opening = f.core.to_state_json();
            let grant = grant.set("instruments", Json::array(vec![Json::str(f.core.config().descriptor.instrument.as_str())]));
            committed(&mut f, grant.clone());
            committed(&mut f, allocate("draw", "A", "300", "main-task"));
            committed(&mut f, live_activation("100"));
            round_trip(&mut f, 1, false);
            close_contract(&mut f);
            committed(&mut f, give_back("cash", "A", "250"));
            check_desk(&f, "950", "0", "50", "450");
            let below = renewal(&grant, "49.99999999", "49.99999999").set("expires_at_ms", Json::int(expiry));
            deny_at(&mut f, below, 600);
            let reduced = renewal(&grant, "50", "50").set("expires_at_ms", Json::int(expiry));
            let receipt = committed(&mut f, reduced.clone());
            assert_eq!(f.core.capital().grant().unwrap().expires_at_ms, Some(expiry as u64));
            assert_eq!(f.core.capital().remaining_principal(), Some(Cash::ZERO));
            assert_eq!(f.core.capital().remaining_task_principal("main-task"), Some(Cash::ZERO));
            assert_eq!(free(&f, "desk-tickets"), cash("950"));
            assert_eq!(free(&f, "A"), Cash::ZERO);
            assert_eq!(flat_profit(&f, "A"), "-50");
            let log = f.core.drain_events();
            f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
            assert_eq!(submit(&mut f, reduced).unwrap(), CapitalSubmission::Durable(receipt));
            deny_at(&mut f, allocate("rotate", "B", "0.00000001", "main-task")
                .set("grant_generation", Json::int(2)), 600);
            replay_history(&f, &opening, &log);
        }
    }
}

#[test]
fn raising_the_grant_does_not_raise_a_narrower_task_or_reset_turnover() {
    for prediction in [false, true] {
        let (mut f, grant) = reviewed_wallet(prediction);
        let opening = f.core.to_state_json();
        let task = grant.get("task_limits").unwrap().get("main-task").unwrap().clone()
            .set("max_principal", Json::str("350"))
            .set("max_cumulative_notional", Json::str("150"));
        let grant = grant
            .set("instruments", Json::array(vec![Json::str(f.core.config().descriptor.instrument.as_str())]))
            .set("task_limits", Json::object().set("main-task", task.clone()));
        committed(&mut f, grant.clone());
        committed(&mut f, allocate("draw", "A", "300", "main-task"));
        committed(&mut f, live_activation("100"));
        round_trip(&mut f, 1, true);
        close_contract(&mut f);
        let larger = renewal(&grant, "700", "350").set("expires_at_ms", Json::int(1500));
        for changed in [
            task.clone().set("max_cumulative_notional", Json::str("151")),
            task.set("allow_additional_principal", Json::Bool(false)),
        ] {
            deny_at(&mut f, larger.clone()
                .set("task_limits", Json::object().set("main-task", changed)), 600);
        }
        committed(&mut f, larger);
        assert_eq!(f.core.capital().remaining_principal(), Some(cash("400")));
        assert_eq!(f.core.capital().remaining_task_principal("main-task"), Some(cash("50")));
        let add = allocate("second", "B", "50", "main-task").set("grant_generation", Json::int(2));
        deny_at(&mut f, add.clone().set("amount", Json::str("50.00000001")), 600);
        committed(&mut f, add);
        assert_eq!(free(&f, "A"), cash("350"));
        assert_eq!(free(&f, "B"), cash("50"));
        assert_eq!(free(&f, "desk-tickets"), cash("650"));
        assert_eq!(f.core.capital().remaining_task_principal("main-task"), Some(Cash::ZERO));
        if !prediction {
            committed(&mut f, desk_activation("run-b", "B", limits("50"))
                .set("grant_generation", Json::int(2)));
            assert_eq!(admit_spot(&mut f, "B", 3, Side::Buy, "10").disposition.code(),
                Some("CAPITAL_AUTHORIZATION"));
        }
        replay(&mut f, &opening);
    }
}

#[test]
fn renewal_retires_active_contracts_without_moving_cash_or_restarting_them() {
    for prediction in [false, true] {
        let (mut f, grant) = reviewed_wallet(prediction);
        let opening = f.core.to_state_json();
        committed(&mut f, grant.clone());
        committed(&mut f, allocate("first", "A", "300", "main-task"));
        committed(&mut f, allocate("second", "B", "100", "main-task"));
        for book in ["A", "B"] {
            committed(&mut f, desk_activation(&format!("run-{book}"), book, limits("100")));
            assert!(f.core.capital().active_contract(&strategy(book), 100).is_some());
        }
        let mut log = f.core.drain_events();
        let cut = f.core.to_state_json();
        let next = renewal(&grant, "500", "500").set("expires_at_ms", Json::int(2000));
        let receipt = committed(&mut f, next.clone());
        let tail = f.core.drain_events();
        replay_history(&f, &cut, &tail);
        log.extend(tail);
        for image in [f.core.recovery_image().unwrap(), f.core.compact_recovery_image().unwrap()] {
            f.core = EconomicCore::from_recovery_image(image).unwrap();
            assert_eq!(submit(&mut f, next.clone()).unwrap(), CapitalSubmission::Durable(receipt.clone()));
            for book in ["A", "B"] {
                let a = f.core.capital().allocation(book).unwrap();
                assert_eq!(a.revolving.as_ref().unwrap().closed_contract_generation, 1);
                assert!(f.core.capital().active_contract(&a.strategy, 100).is_none());
                assert_eq!(f.core.capital().contract(&a.strategy).unwrap().generation, 1);
            }
            assert_eq!(free(&f, "A"), cash("300"));
            assert_eq!(free(&f, "B"), cash("100"));
            assert_eq!(free(&f, "desk-tickets"), cash("600"));
            assert_eq!(f.core.capital().remaining_principal(), Some(cash("100")));
            assert!(!f.core.capital().grant_expired());
        }
        let activation = desk_activation("new-A", "A", limits("50")).set("grant_generation", Json::int(2));
        assert!(submit(&mut f, activation.clone()).is_err());
        let terms = activation.get("contract").unwrap().clone().set("generation", Json::int(2));
        committed(&mut f, activation.set("contract", terms));
        assert_eq!(f.core.capital().active_contract(&strategy("A"), 100).unwrap().generation, 2);
        assert!(f.core.capital().active_contract(&strategy("B"), 100).is_none());
        log.extend(f.core.drain_events());
        replay_history(&f, &opening, &log);
    }
}

#[test]
fn no_topups_applies_only_to_the_receiving_book_and_never_spreads_to_new_books() {
    for prediction in [false, true] {
        let (mut f, grant) = reviewed_wallet(prediction);
        let opening = f.core.to_state_json();
        committed(&mut f, grant);
        committed(&mut f, allocate("fixed", "A", "300", "main-task")
            .set("allow_additional_principal", Json::Bool(false)));
        committed(&mut f, allocate("existing", "B", "50", "main-task"));
        deny_at(&mut f, transfer("no-extra", "ADD_PRINCIPAL", "A", "1"), 100);
        committed(&mut f, split(&[("B", "25"), ("C", "75")]));
        let mut history = f.core.drain_events();
        f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        assert_eq!(free(&f, "A"), cash("200"));
        assert_eq!(free(&f, "B"), cash("75"));
        assert_eq!(free(&f, "C"), cash("75"));
        assert!(!f.core.capital().allocation("A").unwrap().allow_additional_principal);
        assert!(f.core.capital().allocation("B").unwrap().allow_additional_principal);
        assert!(f.core.capital().allocation("C").unwrap().allow_additional_principal);
        let destination = spec(Json::object(), "A", "10").set("allow_additional_principal", Json::Bool(false));
        deny_at(&mut f, split(&[])
            .set("allocations", Json::array(vec![destination]))
            .set("source_allocation_id", Json::str("C"))
            .set("command_id", Json::str("reverse")), 100);
        committed(&mut f, transfer("add-c", "ADD_PRINCIPAL", "C", "25"));
        committed(&mut f, split(&[("C", "10")]).set("command_id", Json::str("later")));
        assert_eq!(free(&f, "A"), cash("190"));
        assert_eq!(free(&f, "C"), cash("110"));
        check_desk(&f, "625", "375", "0", "125");
        history.extend(f.core.drain_events());
        replay_history(&f, &opening, &history);
    }
}

#[test]
fn shorter_active_grant_term_closes_previous_contract_before_its_original_deadline() {
    for prediction in [false, true] {
        let (mut f, grant) = reviewed_wallet(prediction);
        let opening = f.core.to_state_json();
        let grant = grant.set("instruments", Json::array(vec![Json::str(f.core.config().descriptor.instrument.as_str())]));
        committed(&mut f, grant.clone());
        committed(&mut f, allocate("draw", "A", "300", "main-task"));
        committed(&mut f, live_activation("100"));
        let next = renewal(&grant, "500", "500");
        deny_at(&mut f, next.clone().set("expires_at_ms", Json::int(100)), 100);
        committed(&mut f, next.set("expires_at_ms", Json::int(101)));
        assert_eq!(f.core.capital().grant().unwrap().expires_at_ms, Some(101));
        let a = f.core.capital().allocation("A").unwrap();
        assert_eq!(a.revolving.as_ref().unwrap().closed_contract_generation, 1);
        assert!(f.core.capital().active_contract(&strategy("A"), 100).is_none());
        assert!(f.core.observe_grant_expiry(101, &f.logical, &f.mono).unwrap());
        deny_at(&mut f, allocate("new", "B", "1", "main-task").set("grant_generation", Json::int(2)), 100);
        assert_eq!(free(&f, "A"), cash("300"));
        assert_eq!(free(&f, "desk-tickets"), cash("700"));
        replay(&mut f, &opening);
    }
}

#[test]
fn approved_rotation_cannot_grant_a_task_permission_to_accept_additional_capital() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    committed(&mut f, desk_grant("500", "500", false));
    committed(&mut f, allocate("fixed", "A", "300", "main-task"));
    committed(&mut f, split(&[("B", "100")]));
    let b = f.core.capital().allocation("B").unwrap();
    assert!(!b.allow_additional_principal);
    deny_at(&mut f, transfer("top-up", "ADD_PRINCIPAL", "B", "10"), 100);
    deny_at(&mut f, split(&[("B", "10")]).set("command_id", Json::str("again")), 100);
    check_desk(&f, "9700", "300", "0", "200");
    assert_eq!(free(&f, "A"), cash("200"));
    assert_eq!(free(&f, "B"), cash("100"));
    replay(&mut f, &opening);
}
