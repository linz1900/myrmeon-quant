#[test]
#[ignore = "requires an explicitly configured disposable PostgreSQL database"]
fn round9_final_pg_venue_order_ownership_accepts_status_updates_and_rejects_remaps() {
    use myrmeon_core::event::{VenueReport, VenueReportKind};
    use myrmeon_core::ids::{AccountId, AssetId, InstrumentId, LogicalOrderId, VenueId};
    use myrmeon_core::{Cash, Price, Qty};

    let config = live_pg_config().expect("configure isolated PostgreSQL fixture");
    let mut pg = PgConnection::connect(&config).unwrap();
    ensure_schema(&mut pg).unwrap();
    ensure_identity_schema(&mut pg).unwrap();
    let identity = identity_enabled_config();
    let stream = identity_test_stream("venue-ownership");
    let loaded = load_stream(&mut pg, &stream, 1, &identity)
        .unwrap()
        .unwrap();
    let orders = identity_batch(1, 1);
    let order = orders[1].order_ref.unwrap();
    let owner = |sequence, event_type, report: &VenueReport, scope| {
        identity_event(
            sequence,
            1,
            event_type,
            Json::object().set("report", report.to_json()),
            scope,
        )
    };
    let accepted = VenueReport {
        claim_position: None,
        venue: VenueId::new("sim").unwrap(),
        account: AccountId::new("acct-a").unwrap(),
        instrument: InstrumentId::new("BTCUSDT").unwrap(),
        venue_order_id: "native-order-1".into(),
        client_order_id: "acct.run-1".into(),
        native_trade_id: None,
        kind: VenueReportKind::Accepted,
        qty: Qty::ZERO,
        price: Price::parse("100").unwrap(),
        fee: Cash::ZERO,
        fee_asset: AssetId::new("USDT").unwrap(),
        time: LogicalTime::new(TimelineId::new("venue-owner-test").unwrap(), 10),
        provenance: "accepted".into(),
        gross_quote: None,
    };
    let first = owner(
        4,
        DomainEventType::OrderAcknowledged,
        &accepted,
        Some(order),
    );
    let native = derive_identity_rows(&first)
        .unwrap()
        .into_iter()
        .find(|row| row.class == "VENUE")
        .unwrap();
    assert_eq!(
        native.payload_digest,
        accepted.report_digest(),
        "old VENUE payload bytes stay verifiable"
    );
    let mut initial = orders;
    let first_id = first.event_id;
    initial.push(first);
    let state = persist_batch(
        &mut pg,
        &stream,
        1,
        &initial,
        4,
        &first_id,
        Some((&identity, loaded.identity.as_ref().unwrap())),
    )
    .unwrap()
    .unwrap();

    let mut fill = accepted.clone();
    fill.kind = VenueReportKind::Filled;
    fill.qty = Qty::parse("1").unwrap();
    fill.native_trade_id = Some("native-trade-1".into());
    fill.time.ticks_ns = 12;
    let new = owner(5, DomainEventType::FillApplied, &fill, Some(order));
    let terminal = owner(6, DomainEventType::OrderTerminal, &fill, Some(order));
    let head = terminal.event_id;
    let state = persist_batch(
        &mut pg,
        &stream,
        1,
        &[new, terminal],
        6,
        &head,
        Some((&identity, &state)),
    )
    .unwrap()
    .unwrap();
    let venue = lookup_identity(&mut pg, &identity, &stream, "VENUE", &native.key_digest).unwrap();
    assert_eq!(venue.str_field("state").unwrap(), "FOUND");
    assert_eq!(venue.str_field("event_id").unwrap(), first_id.hex());
    assert_eq!(
        venue.str_field("payload_digest").unwrap(),
        accepted.report_digest().hex()
    );
    for report in [&accepted, &fill] {
        assert_eq!(
            lookup_identity(
                &mut pg,
                &identity,
                &stream,
                "REPORT",
                &report.report_digest()
            )
            .unwrap()
            .str_field("state")
            .unwrap(),
            "FOUND"
        );
    }

    // Even byte-identical report data cannot move the binding to another logical
    // order. Changing the custody account or client on the same native id is also a conflict.
    let mut other_account = accepted.clone();
    other_account.account = AccountId::new("acct-b").unwrap();
    let mut other_client = accepted.clone();
    other_client.client_order_id = "acct.run-999".into();
    let another = LogicalOrderId(Digest::of(b"another logical order"));
    for (report, mapped_order) in [
        (&accepted, another),
        (&other_account, order),
        (&other_client, order),
    ] {
        let conflicting = owner(
            7,
            DomainEventType::OrderAcknowledged,
            report,
            Some(mapped_order),
        );
        let event_id = conflicting.event_id;
        assert!(persist_batch(
            &mut pg,
            &stream,
            1,
            &[conflicting],
            7,
            &event_id,
            Some((&identity, &state))
        )
        .is_err());
        assert_eq!(pg_identity_head(&mut pg, &stream), (6, head.hex()));
    }

    // An unattributed report remains independently indexed without claiming native order ownership.
    let orphan = owner(7, DomainEventType::RecoveryObserved, &accepted, None);
    assert!(derive_identity_rows(&orphan)
        .unwrap()
        .iter()
        .any(|row| row.class == "REPORT"));
    assert!(derive_identity_rows(&orphan)
        .unwrap()
        .iter()
        .all(|row| row.class != "VENUE"));

    let rebuilt = rebuild_identity_index(&mut pg, &identity, &stream).unwrap();
    assert_eq!(rebuilt.row_ordinal, state.row_ordinal);
    assert_eq!(rebuilt.coverage_chain, state.coverage_chain);
    assert_eq!(rebuilt.coverage_event_id, state.coverage_event_id);
    assert!(rebuilt.generation > state.generation);
}
