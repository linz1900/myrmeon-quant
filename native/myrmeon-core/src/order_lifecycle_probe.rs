// Release-only timing probe. No transport, database or external account.
fn t17_spot_order(f: &Fixture, slot: u32, price: Price, qty: Qty) -> DecisionProposal {
    let mut proposal = make_proposal(f, slot, Side::Buy, "100", "0.01");
    proposal.actions = vec![Action::PlaceNative {
        venue: VenueId::new("binance").unwrap(),
        instrument: InstrumentId::new("BTCUSDT").unwrap(),
        product: Product::Spot, side: Side::Buy, price, qty,
        total_pusd: None, reduce_only: false,
        native_order: crate::native_order::NativeOrder {
            order_type: "LIMIT".into(), time_in_force: Some("GTC".into()),
            ..Default::default()
        },
    }];
    proposal
}

// STOP is terminal. Give every measurement a fresh core with a live reservation,
// and check that a duplicate stop and a new proposal cannot consume it.
#[test]
#[ignore = "manual T17 first STOP with outstanding order"]
fn t17_stop_with_hold() {
    use std::time::Instant;
    let price = Price::parse("100").unwrap();
    let qty = Qty::parse("0.01").unwrap();
    let mut samples = Vec::with_capacity(4096);
    for i in 0..4352 {
        let mut f = fixture_in(Mode::LiveControlled, "binance");
        let proposal = t17_spot_order(&f, 0, price, qty);
        let deadline = f.mono.ticks_ns + 5_000_000_000;
        let first = f.core.admit_inner(&proposal, &f.logical, &f.mono,
            |_| Some(price), &[], Some(deadline)).unwrap();
        let id = first.receipt.order_refs[0].logical_order_id;
        let held = f.core.order(&id).unwrap().reserved_cash;
        assert!(held.is_positive());
        f.core.drain_events();

        let start = Instant::now();
        let sequence = f.core.stop("T17", &f.logical, &f.mono).unwrap();
        let elapsed = start.elapsed().as_nanos();

        assert_eq!(f.core.stop("T17", &f.logical, &f.mono).unwrap(), sequence);
        assert_eq!(f.core.drain_events().len(), 1);
        let next = t17_spot_order(&f, 1, price, qty);
        let blocked = f.core.admit_inner(&next, &f.logical, &f.mono,
            |_| Some(price), &[], Some(deadline)).unwrap();
        assert!(matches!(blocked.receipt.disposition, Disposition::Rejected { ref code }
            if code == "STOP_EFFECTIVE"));
        assert_eq!(f.core.order(&id).unwrap().reserved_cash, held);
        if i >= 256 { samples.push(elapsed); }
    }
    for (i, ns) in samples.iter().enumerate() {
        println!("STOP_HOLD,{i},{ns}");
    }
}

#[test]
#[ignore = "manual T17 release sampling"]
fn t17_order_lifecycle() {
    use std::time::{Duration, Instant};
    let mut samples = Vec::new();
    let price = Price::parse("100").unwrap();
    let qty = Qty::parse("0.01").unwrap();
    for batch in 0..9 {
        let mut f = fixture_in(Mode::LiveControlled, "binance");
        let epoch = Instant::now();
        for slot in 0..256 {
            let proposal = t17_spot_order(&f, slot, price, qty);
            let deadline = f.mono.ticks_ns + 5_000_000_000;
            let arrival = epoch + Duration::from_micros(1000 * u64::from(slot));
            while Instant::now() < arrival { std::hint::spin_loop(); }
            let start = Instant::now();
            let admission = f.core.admit_inner(&proposal, &f.logical, &f.mono,
                |_| Some(price), &[], Some(deadline)).unwrap();
            let admitted = Instant::now();
            let order = &admission.receipt.order_refs[0];
            let id = order.logical_order_id;
            f.core.install_transport_fact(&transport_start(&f, order, u64::from(slot) + 1), &f.logical, &f.mono).unwrap();
            let mut report = fill_report(&f, order, VenueReportKind::Filled, "0.01", "100", "0.001", &slot.to_string());
            report.venue = order.venue.clone();
            let mut cancel_ns = 0;
            if slot % 2 == 1 {
                report.kind = VenueReportKind::Accepted;
                report.native_trade_id = None;
                report.qty = Qty::ZERO;
                report.fee = Cash::ZERO;
                f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
                let fingerprint = Digest::of_json(&f.core.order(&id).unwrap().to_state_json());
                let command = format!("cancel-{slot}");
                let request = Digest::of(command.as_bytes());
                let generation = f.core.auth_generation();
                let cancel = Instant::now();
                let (_, intent) = f.core.operator_cancel(&f.strategy, id, generation, fingerprint,
                    &command, request, deadline, &f.logical, &f.mono).unwrap();
                cancel_ns = cancel.elapsed().as_nanos();
                assert!(intent.is_some());
                report.kind = VenueReportKind::Canceled;
            }
            let settle = Instant::now();
            f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
            let end = Instant::now();
            assert!(f.core.order(&id).unwrap().reserved_cash.is_zero());
            f.core.drain_events();
            if batch > 0 {
                samples.push((batch, slot, (start-arrival).as_nanos(), (admitted-start).as_nanos(),
                    cancel_ns, (end-settle).as_nanos(), (end-arrival).as_nanos()));
            }
        }
        let stop = Instant::now();
        f.core.stop("T17", &f.logical, &f.mono).unwrap();
        let elapsed = stop.elapsed().as_nanos();
        assert!(f.core.is_stopped());
        if batch > 0 { println!("STOP,{batch},{elapsed}"); }
    }
    for (batch, slot, lag, admit, cancel, settle, total) in samples {
        println!("ORDER,{batch},{slot},{lag},{admit},{cancel},{settle},{total}");
    }
}

// Synthetic, fixed exposure. Measure the checks separately from fixture construction.
#[test]
#[ignore = "manual T17 history scaling"]
fn t17_history_scaling() {
    use std::hint::black_box;
    use std::time::Instant;
    fn sample(name: &str, count: usize, mut check: impl FnMut()) {
        let mut times = Vec::new();
        for i in 0..112 {
            let start = Instant::now();
            check();
            if i >= 12 { times.push(start.elapsed().as_nanos()); }
        }
        times.sort_unstable();
        println!("SCALE,{name},{count},{},{},{},{}", times[49], times[94], times[98], times[99]);
    }
    for estimated_history in [false, true] {
        let mut f = fixture_for(Mode::LiveControlled, "binance", Product::Perpetual);
        let symbol = InstrumentId::new("BTCUSDT").unwrap();
        let price = Price::parse("100").unwrap();
        let mut inserted = 0usize;
        for history in [0, 10_000, 100_000] {
            while inserted < 3 + history {
                let i = inserted as u64 + 1;
                let id = LogicalOrderId(Digest::of(&i.to_be_bytes()));
                let mut entry = OrderEntry::install(id, ClientOrderId::new("test", i).unwrap(),
                    f.strategy.clone(), VenueId::new("binance").unwrap(), symbol.clone(),
                    Product::Perpetual, Side::Buy, price, Cash::parse("1").unwrap(),
                    Cash::ZERO, Cash::ZERO, 1, i64::MAX, 1);
                if estimated_history || i <= 3 {
                    entry.perp_estimate = Some(crate::perp_execution::PerpEstimate {
                        price, cut_digest: Digest::of(b"fixed"), authority_ref: "fixture".into(),
                    });
                }
                if i > 3 {
                    entry.state = OrderState::Canceled;
                    entry.terminal_cumulative_qty = Some(Cash::ZERO);
                }
                f.core.orders.insert(id, entry);
                inserted += 1;
            }
            assert_eq!(f.core.orders.obligations().count(), 3);
            sample(if estimated_history { "estimates" } else { "ordinary" }, history, || {
                let exceeded = black_box(&f.core).estimated_exposure_exceeds_authority(&f.strategy, &symbol).unwrap();
                assert!(!black_box(exceeded));
            });
        }
    }
    for count in [1, 10_000, 100_000] {
        let mut f = fixture_in(Mode::LiveControlled, "binance");
        let book = f.core.ledger.strategy_mut(&f.strategy).unwrap();
        let mut unit = book.lots[0].clone();
        unit.qty = Cash::from_raw(unit.qty.raw() / count as i128);
        unit.cost = Cash::from_raw(unit.cost.raw() / count as i128);
        book.lots = vec![unit; count];
        f.core.restore_managed_lot_basis(&f.strategy).unwrap();
        let cost = Cash::parse("100").unwrap();
        f.core.config.capital = CapitalAuthorization::fixed(Cash::parse("1000").unwrap());
        let limit = Cash::parse("900").unwrap();
        let check = |amount| f.core.check_capital(&f.strategy, amount, amount, Cash::ZERO, RiskView::default());
        assert_eq!(f.core.ledger.strategy(&f.strategy).unwrap().lot_cost(&f.core.config.base).unwrap(), cost);
        assert!(check(limit).is_ok());
        assert!(check(limit.checked_add(Cash::from_raw(1)).unwrap()).is_err());
        sample("fifo", count, || { black_box(check(black_box(limit))).unwrap(); });
    }
}
