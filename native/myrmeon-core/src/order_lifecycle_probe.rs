// Release-only timing probe. No transport, database or external account.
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
            let mut proposal = make_proposal(&f, slot, Side::Buy, "100", "0.01");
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
