
// Ordinary PAPER paths only. No split-fill fixture markers or callbacks.
fn sealed_split_cut(f: &CoreFixture, paired: bool) -> Json {
    Json::object()
        .set("schema", Json::str(if paired { "myrmeon-paper-pause/4" } else { "myrmeon-paper-pause/3" }))
        .set("strategy_id", Json::str(f.strategy.as_str()))
        .set("service_epoch", Json::int(f.core.stream_epoch() as i64))
        .set("durable_prefix", Json::int(f.core.seq() as i64))
        .set("durable_digest", Json::str(f.core.last_event_id().unwrap().hex()))
        .set("ledger_digest", Json::str(paper_settlement::ledger(&f.core)))
        .set("economic_revision", Json::int(f.core.financial_revision() as i64))
        .set("expected_auth_generation", Json::int(f.core.auth_generation() as i64))
        .set("pending_order", paper_settlement::pending(&f.core, &f.strategy, paired).unwrap())
}

#[test]
fn paper_pending_bounds_replay_three_orders_with_two_independent_siblings_and_full_batch() {
    for (count, siblings, base, quote) in [(3, 2, "10", "9499.5"), (8, 0, "13", "9199.2")] {
        let mut f = core_fixture();
        let target = f.strategy.clone();
        let owners = [StrategyId::new("s2").unwrap(), StrategyId::new("s3").unwrap()];
        for owner in &owners[..siblings] {
            f.core.allocate(owner, &AssetId::new("USDT").unwrap(), Cash::parse("400").unwrap()).unwrap();
        }
        let opening = f.core.clone();
        let mut other = Vec::new();
        for owner in &owners[..siblings] {
            f.strategy = owner.clone();
            other.extend(working_buys(&mut f, 1, 1, false, owner.as_str()));
        }
        f.strategy = target;
        let orders = buy_group(&mut f, 1, 1, count, "");
        let sealed = sealed_split_cut(&f, true);
        let pending = sealed.get("pending_order").unwrap();
        assert_eq!(paper_settlement::siblings(pending).unwrap().len(), siblings);
        assert_eq!(pending.get("orders").unwrap().as_array().unwrap().len(), count);
        assert!(paper_settlement::pending(&f.core, &f.strategy, false).is_none());
        for fill in orders[1..].iter().rev().chain(&other).chain(&orders[..1]) {
            f.core.apply_report(fill, &f.logical, &f.mono).unwrap();
        }
        let epochs = [close(&mut f), observe(&mut f, 2, base, quote)];
        let proof = paper_settlement::witness(&opening, &epochs).unwrap();
        let ledger = paper_settlement::ledger(&f.core);
        assert!(paper_settlement::split_matches(&sealed, &proof, &ledger));
        let omitted = pending.clone().set("orders", Json::array(
            pending.get("orders").unwrap().as_array().unwrap()[1..].to_vec()));
        assert!(!paper_settlement::split_matches(&sealed.clone().set("pending_order", omitted), &proof, &ledger));
    }
}

fn divide_trade(last: &mut VenueReport) -> VenueReport {
    let mut first = last.clone();
    first.native_trade_id = Some(format!("{}-partial", last.native_trade_id.as_ref().unwrap()));
    first.qty = Qty::parse("0.4").unwrap();
    first.gross_quote = Some(Cash::parse("40").unwrap());
    first.fee = Cash::parse("0.04").unwrap();
    first.kind = VenueReportKind::PartiallyFilled;
    last.qty = Qty::parse("0.6").unwrap();
    last.gross_quote = Some(Cash::parse("60").unwrap());
    last.fee = Cash::parse("0.06").unwrap();
    first
}

fn split_trade(report: &VenueReport) -> VenueTrade {
    VenueTrade {
        claim_position: None,
        gross_quote: report.gross_quote,
        instrument: Some(report.instrument.clone()),
        fee_asset: Some(report.fee_asset.clone()),
        venue_order_id: report.venue_order_id.clone(),
        client_order_id: report.client_order_id.clone(),
        native_trade_id: report.native_trade_id.clone().unwrap(),
        side: Side::Buy, qty: report.qty, price: report.price, fee: report.fee,
        at_ns: report.time.ticks_ns,
    }
}

#[test]
fn paper_split_settlement_pins_one_ack_or_partial_cut_and_rejects_missing_evidence() {
    let mut f = core_fixture();
    let opening = f.core.clone();
    let mut last = working_buys(&mut f, 1, 1, false, "").pop().unwrap();
    let first = divide_trade(&mut last);
    let ack = sealed_split_cut(&f, false);
    f.core.apply_report(&first, &f.logical, &f.mono).unwrap();
    let partial = sealed_split_cut(&f, false);
    let prefix = f.core.seq();
    f.core.apply_report(&first, &f.logical, &f.mono).unwrap();
    assert_eq!(f.core.seq(), prefix);
    f.core.apply_report(&last, &f.logical, &f.mono).unwrap();
    let epochs = [close(&mut f), observe(&mut f, 2, "6", "9899.9")];
    let proof = paper_settlement::witness(&opening, &epochs).unwrap();
    let ledger = paper_settlement::ledger(&f.core);
    assert_eq!(proof.str_field("schema"), Ok(paper_settlement::SPLIT_SCHEMA));
    for sealed in [&ack, &partial] {
        assert!(paper_settlement::split_matches(sealed, &proof, &ledger));
        for key in ["durable_prefix", "durable_digest", "pending_order", "ledger_digest",
                    "economic_revision", "strategy_id", "expected_auth_generation"] {
            assert!(!paper_settlement::split_matches(&sealed.clone().set(key, Json::Null), &proof, &ledger));
        }
    }
    let mut incomplete = epochs.clone();
    incomplete[0].events.pop();
    assert!(paper_settlement::witness(&opening, &incomplete).is_none());
    let mut no_account = epochs.clone();
    no_account[1].events.clear();
    assert!(paper_settlement::witness(&opening, &no_account).is_none());
    let mut changed = epochs;
    let order = changed[0].events.iter_mut()
        .find(|e| e.event_type == DomainEventType::FillApplied).unwrap();
    order.strategy_instance = Some(StrategyId::new("other").unwrap());
    assert!(paper_settlement::witness(&opening, &changed).is_none());
}

#[test]
fn paper_split_settlement_reenters_after_a_partial_with_an_interleaved_sibling() {
    let mut f = core_fixture();
    let other = StrategyId::new("s2").unwrap();
    f.core.allocate(&other, &AssetId::new("USDT").unwrap(), Cash::parse("400").unwrap()).unwrap();
    let target = f.strategy.clone();
    let opening = f.core.clone();
    let (_, original) = buy(&mut f, 1, 1, false);
    let mut epochs = vec![original, observe(&mut f, 2, "6", "9899.9")];
    assert_eq!(paper_settlement::witness(&opening, &epochs).unwrap().str_field("schema"),
        Ok("myrmeon-paper-settlement/1"));
    f.strategy = other;
    let sibling = working_buys(&mut f, 3, 2, false, "-other").pop().unwrap();
    f.strategy = target;
    let mut pair = working_buys(&mut f, 3, 2, true, "");
    let first = divide_trade(&mut pair[0]);
    let ack = sealed_split_cut(&f, true);
    f.core.apply_report(&first, &f.logical, &f.mono).unwrap();
    let partial = sealed_split_cut(&f, true);
    assert_eq!(partial.get("pending_order").unwrap().get("sibling_order").unwrap().str_field("strategy"), Ok("s2"));
    epochs.push(close(&mut f));
    // Lose the process after the first confirmed execution. The replacement
    // sees the same trade twice in the tape and then the sibling's trade.
    f.core = opening.clone();
    replay_durable_epochs(&epochs, &mut f.core).unwrap();
    f.core.set_stream_epoch(4);
    let tape = ObservedVenueState {
        trades: [&first, &first, &sibling, &pair[0], &pair[1]].map(split_trade).to_vec(),
        open_client_order_ids: vec![],
    };
    let logical = LogicalTime::new(f.timeline.clone(), 4000);
    let mono = MonoTime::new("replacement", 4000);
    let report = f.core.reconcile(&tape, &logical, &mono).unwrap();
    assert_eq!(report.installed_fills.len(), 3, "{report:?}");
    assert!(report.unresolved_fills.is_empty() && report.unknown_open_orders.is_empty());
    let ledger = paper_settlement::ledger(&f.core);
    let after = f.core.seq();
    assert!(f.core.reconcile(&tape, &logical, &mono).unwrap().installed_fills.is_empty());
    assert_eq!(f.core.seq(), after);
    assert_eq!(paper_settlement::ledger(&f.core), ledger);
    epochs.push(observe(&mut f, 4, "9", "9599.6"));
    let proof = paper_settlement::witness(&opening, &epochs).unwrap();
    assert!(paper_settlement::split_matches(&ack, &proof, &ledger));
    assert!(paper_settlement::split_matches(&partial, &proof, &ledger));
    let rows = proof.get("executions").unwrap().as_array().unwrap();
    let fills: Vec<_> = rows.iter().filter(|r| r.get("fill_id").is_some()).collect();
    assert_eq!(fills.iter().map(|r| r.str_field("strategy").unwrap()).collect::<Vec<_>>(),
        ["s1", "s2", "s1", "s1"]);
    for change in ["missing", "sibling-fill", "owner", "duplicate"] {
        let mut changed = rows.clone();
        match change {
            "missing" => { changed.pop(); }
            "sibling-fill" => { changed.remove(1); }
            "owner" => changed[1] = changed[1].clone().set("strategy", Json::str("s1")),
            _ => changed[1] = changed[1].clone().set("fill_id", rows[0].get("fill_id").unwrap().clone()),
        }
        let body = Json::array(changed);
        let stale = proof.clone()
            .set("execution_digest", Json::str(Digest::of_json(&body).hex()))
            .set("executions", body);
        assert!(!paper_settlement::split_matches(&ack, &stale, &ledger), "{change}");
    }
    assert_eq!(replay_durable_epochs(&epochs, &mut f.core).unwrap().events, 0);
    assert_eq!(paper_settlement::ledger(&f.core), ledger);
    assert_eq!(paper_settlement::witness(&opening, &epochs), Some(proof));
}

#[test]
fn paper_split_settlement_first_debit_verifies_tape_hold_and_replay() {
    let mut f = core_fixture();
    let opening = f.core.clone();
    let mut last = working_buys(&mut f, 1, 1, false, "").pop().unwrap();
    let first = divide_trade(&mut last);
    let pause = sealed_split_cut(&f, false);
    f.core.apply_report(&first, &f.logical, &f.mono).unwrap();
    let mut reference = f.core.clone();
    reference.apply_report(&last, &f.logical, &f.mono).unwrap();
    let full = paper_settlement::ledger(&reference);

    let old = f.core.semantic_digest();
    let mut changed = last.clone();
    changed.fee = Cash::parse("0.05").unwrap();
    assert!(f.core.stage_split_paper_buy(&changed, &f.logical, &f.mono).is_err());
    assert_eq!(old, f.core.semantic_digest());
    let hold = f.core.stage_split_paper_buy(&last, &f.logical, &f.mono).unwrap();
    let before = f.core.semantic_digest();
    assert_eq!(f.core.stage_split_paper_buy(&last, &f.logical, &f.mono).unwrap(), hold);
    assert_eq!(before, f.core.semantic_digest());
    let order = f.core.order_by_client_id(&last.client_order_id).unwrap().id;
    let key = Digest::parse_hex(hold.str_field("fill_ref").unwrap()).unwrap();
    assert_eq!(f.core.separate_quote_fee(order, key), (last.fee, Cash::ZERO));
    assert!(f.core.paper_quote_fee_pending(&f.strategy));
    assert!(f.core.has_unresolved_settlement());
    assert_ne!(paper_settlement::ledger(&f.core), full);
    let source = close(&mut f);
    f.core = reference;
    f.core.drain_events();
    let ordinary = observe(&mut f, 2, "6", "9899.9");
    let wallet = ordinary.events.last().unwrap().payload.get("witness").unwrap();
    let fact = Json::object()
        .set("schema", Json::str("myrmeon-paper-first-quote-fee/1"))
        .set("hold", hold)
        .set("fact_id", Json::str("charge-for-final-execution"))
        .set("fee", Json::str(last.fee.to_canonical()))
        .set("at_ns", Json::int(last.time.ticks_ns));
    let statement = wallet.clone().set("paper_first_fees", Json::array(vec![fact.clone(), fact.clone()]));
    let logical = LogicalTime::new(f.timeline.clone(), 2000);
    let mono = MonoTime::new("boot-test", 2000);
    let terminal = VenueTerminalWitness {
        report: last.clone(), cumulative_qty: Qty::parse("1").unwrap(), product: Product::Spot,
    };
    f.core = opening.clone();
    replay_durable_epochs(std::slice::from_ref(&source), &mut f.core).unwrap();
    f.core.set_stream_epoch(2);
    let pending = f.core.semantic_digest();
    let trades = [split_trade(&first), split_trade(&last)];
    for bad in [
        wallet.clone(),
        statement.clone().set("paper_first_fees", Json::array(vec![fact.clone().set("fee", Json::str("0.05"))])),
        statement.clone().set("paper_first_fees", Json::array(vec![fact.clone(), fact.clone().set("fact_id", Json::str("conflict"))])),
        statement.clone().set("balances", Json::array(vec![])),
    ] {
        assert!(managed_fee::project(&f.core, &mut trades.clone(), &mut [terminal.clone()], &bad, &logical, &mono).is_err());
        assert_eq!(pending, f.core.semantic_digest());
    }
    let mut bad = trades.clone();
    bad[1].fee = Cash::ZERO;
    assert!(managed_fee::project(&f.core, &mut bad, &mut [terminal.clone()], &statement, &logical, &mono).is_err());
    assert!(managed_fee::project(&f.core, &mut trades.clone(), &mut [], &statement, &logical, &mono).is_err());
    let mut altered_partial = trades.clone();
    altered_partial[0].at_ns += 1;
    assert!(managed_fee::project(&f.core, &mut altered_partial, &mut [terminal.clone()], &statement, &logical, &mono).is_err());
    let mut projected = trades.clone();
    managed_fee::project(&f.core, &mut projected, &mut [terminal], &statement, &logical, &mono).unwrap();
    assert_eq!(projected[1].fee, Cash::ZERO);
    assert_eq!(f.core.reconcile_split_paper_quotes(&statement, &logical, &mono).unwrap(), 1);
    assert_eq!(f.core.separate_quote_fee(order, key), (Cash::ZERO, last.fee));
    assert_eq!(paper_settlement::ledger(&f.core), full);
    assert!(!f.core.has_unresolved_settlement());
    let replacement = close(&mut f);
    assert_eq!(replacement.events.len(), 2);
    let epochs = [source, replacement];
    let proof = paper_settlement::witness(&opening, &epochs).unwrap();
    assert!(paper_settlement::split_matches(&pause, &proof, &full));
    assert!(!paper_settlement::split_matches(&pause, &proof.clone().set("first_fees", Json::array(vec![])), &full));
    for _ in 0..2 {
        let mut restored = opening.clone();
        replay_durable_epochs(&epochs, &mut restored).unwrap();
        assert_eq!(restored.reconcile_split_paper_quotes(&statement, &logical, &mono).unwrap(), 0);
        assert_eq!(paper_settlement::ledger(&restored), full);
        assert_eq!(restored.separate_quote_fee(order, key), (Cash::ZERO, last.fee));
    }
}
