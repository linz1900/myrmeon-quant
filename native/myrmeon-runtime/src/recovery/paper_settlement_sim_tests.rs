// Use the ordinary simulator ladder and its original terminal report.
// There is no synthetic split marker or substitute trade identity here.
#[test]
fn paper_split_settlement_native_levels_and_canceled_remainder() {
    use myrmeon_core::event::Level;
    use myrmeon_core::simulation::{FeeSchedule, SimVenueState};
    let qty = |v| Qty::parse(v).unwrap();
    let price = |v| Price::parse(v).unwrap();
    for cancel in [false, true] {
        let mut f = core_fixture();
        let opening = f.core.clone();
        let proposal = core_proposal(&f, 0, Side::Buy, "100", "1");
        let client = hand_off_order(&mut f, 0, &proposal, false);
        let order = f.core.order_by_client_id(&client).unwrap();
        let mut venue = SimVenueState::new(
            order.venue.clone(), f.core.config().descriptor.account.clone(),
            order.instrument.clone(), f.core.config().base.clone(), f.core.config().quote.clone(),
            Cash::parse("10").unwrap(), Cash::ZERO, FeeSchedule { taker_bps: Bps(10) },
        );
        let mut asks = vec![Level { price: price("99"), qty: qty("0.4") }];
        if !cancel {
            asks.push(Level { price: price("100"), qty: qty("0.6") });
        }
        venue.apply_market(vec![], asks, None).unwrap();
        let reports = venue.submit_ioc(&order.client_order_id, Side::Buy, price("100"), qty("1"), f.logical.clone()).unwrap();
        let [ack, first, last] = reports.as_slice() else { panic!("unexpected ordinary IOC reports") };
        assert_eq!(ack.kind, VenueReportKind::Accepted);
        assert_eq!(first.kind, VenueReportKind::PartiallyFilled);
        assert_eq!(first.price, price("99"));
        assert_eq!(first.qty, qty("0.4"));
        assert_eq!(first.venue_order_id, last.venue_order_id);
        f.core.apply_report(ack, &f.logical, &f.mono).unwrap();
        let initial = sealed_split_cut(&f, false);
        f.core.apply_report(first, &f.logical, &f.mono).unwrap();
        let partial = sealed_split_cut(&f, false);
        let mut terminal = VenueTerminalWitness {
            cumulative_qty: if cancel { qty("0.4") } else { qty("1") },
            report: last.clone(), product: Product::Spot,
        };
        let epochs = if cancel {
            // The first trade is durable but the cancellation was not
            // delivered. Only its independent cumulative fact can close it.
            assert_eq!(last.kind, VenueReportKind::Canceled);
            assert_eq!(last.qty, qty("0.4"));
            assert!(last.native_trade_id.is_none() && last.gross_quote.is_none() && last.fee.is_zero());
            assert_eq!(venue.trades.len(), 1);
            let source = close(&mut f);
            f.core = opening.clone();
            replay_durable_epochs(std::slice::from_ref(&source), &mut f.core).unwrap();
            f.core.set_stream_epoch(2);
            let logical = LogicalTime::new(f.timeline.clone(), 2000);
            let mono = MonoTime::new("replacement", 2000);
            let tape = ObservedVenueState { trades: venue.trades, open_client_order_ids: vec![] };
            assert!(f.core.reconcile(&tape, &logical, &mono).unwrap().installed_fills.is_empty());
            assert!(!f.core.paper_terminal_coverage(std::slice::from_ref(&terminal)));
            terminal.cumulative_qty = qty("1");
            assert!(f.core.reconcile_terminal(&terminal, &logical, &mono).is_err());
            terminal.cumulative_qty = qty("0.4");
            f.core.reconcile_terminal(&terminal, &logical, &mono).unwrap();
            [source, observe(&mut f, 2, "5.4", "9960.3604")]
        } else {
            assert_eq!(venue.trades.len(), 2);
            assert_eq!(last.kind, VenueReportKind::Filled);
            assert_eq!(last.price, price("100"));
            assert_eq!(last.qty, qty("0.6"));
            assert_ne!(last.native_trade_id, first.native_trade_id);
            f.core.apply_report(last, &f.logical, &f.mono).unwrap();
            [close(&mut f), observe(&mut f, 2, "6", "9900.3004")]
        };
        assert!(f.core.paper_terminal_coverage(std::slice::from_ref(&terminal)));
        let proof = paper_settlement::witness(&opening, &epochs).unwrap();
        for sealed in [initial, partial] {
            assert!(paper_settlement::split_matches(&sealed, &proof, &paper_settlement::ledger(&f.core)));
        }
    }
}

#[test]
fn paper_split_settlement_sibling_zero_fill_requires_a_proved_full_release() {
    use myrmeon_core::simulation::{FeeSchedule, SimVenueState};
    let mut f = core_fixture();
    let target = f.strategy.clone();
    f.strategy = StrategyId::new("s2").unwrap();
    f.core.allocate(&f.strategy, &AssetId::new("USDT").unwrap(), Cash::parse("400").unwrap()).unwrap();
    let opening = f.core.clone();
    let proposal = core_proposal(&f, 0, Side::Buy, "100", "1");
    let client = hand_off_order(&mut f, 0, &proposal, false);
    let other = f.core.order_by_client_id(&client).unwrap();
    let mut venue = SimVenueState::new(
        other.venue.clone(), f.core.config().descriptor.account.clone(),
        other.instrument.clone(), f.core.config().base.clone(), f.core.config().quote.clone(),
        Cash::parse("10").unwrap(), Cash::ZERO, FeeSchedule { taker_bps: Bps(10) },
    );
    venue.apply_market(vec![], vec![], None).unwrap();
    let reports = venue.submit_ioc(&other.client_order_id, Side::Buy, other.price,
        Qty::parse("1").unwrap(), f.logical.clone()).unwrap();
    let [ack, canceled] = reports.as_slice() else { panic!("expected a zero-fill IOC") };
    assert_eq!(canceled.kind, VenueReportKind::Canceled);
    assert!(canceled.qty.is_zero() && venue.trades.is_empty());
    f.core.apply_report(ack, &f.logical, &f.mono).unwrap();
    f.strategy = target;
    let mut last = working_buys(&mut f, 1, 1, false, "").pop().unwrap();
    let first = divide_trade(&mut last);
    let sealed = sealed_split_cut(&f, false);
    f.core.apply_report(&first, &f.logical, &f.mono).unwrap();
    f.core.apply_report(canceled, &f.logical, &f.mono).unwrap();
    f.core.apply_report(&last, &f.logical, &f.mono).unwrap();
    let other = f.core.order_by_client_id(&client).unwrap();
    assert!(other.fills.is_empty() && !f.core.order_obligation_open(other));
    assert_eq!(other.released, Cash::parse("100.1").unwrap());
    let terminals = [
        VenueTerminalWitness { cumulative_qty: Qty::ZERO, report: canceled.clone(), product: Product::Spot },
        VenueTerminalWitness { cumulative_qty: Qty::parse("1").unwrap(), report: last, product: Product::Spot },
    ];
    assert!(f.core.paper_terminal_coverage(&terminals));
    assert!(!f.core.paper_terminal_coverage(&terminals[1..]));
    let epochs = [close(&mut f), observe(&mut f, 2, "6", "9899.9")];
    let ledger = paper_settlement::ledger(&f.core);
    let proof = paper_settlement::witness(&opening, &epochs).unwrap();
    assert!(paper_settlement::split_matches(&sealed, &proof, &ledger));
    for bad in ["released", "filled_qty", "missing"] {
        let mut rows = proof.get("executions").unwrap().as_array().unwrap().clone();
        assert_eq!(rows[1].str_field("strategy"), Ok("s2"));
        if bad == "missing" {
            rows.remove(1);
        } else {
            rows[1] = rows[1].clone().set(bad, Json::str("1"));
        }
        let body = Json::array(rows);
        let changed = proof.clone()
            .set("execution_digest", Json::str(Digest::of_json(&body).hex()))
            .set("executions", body);
        assert!(!paper_settlement::split_matches(&sealed, &changed, &ledger), "{bad}");
    }
}
