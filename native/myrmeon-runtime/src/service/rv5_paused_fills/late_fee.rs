// Independent synthetic account statement for the stopped owner at 27.
// The opening 10,000 USDT bought 0.22 BTC at 100 (900, 901, 990, 902).
// Two outstanding bids lock 15 USDT. The venue repeats the same fee row.
fn fee_statement(reports: &[VenueReport]) -> Json {
    let fill = reports
        .iter()
        .find(|r| r.native_trade_id.as_deref() == Some("902"))
        .unwrap();
    assert_eq!(fill.fee, Cash::parse("0.002").unwrap());
    assert_eq!(fill.fee_asset.as_str(), "USDT");
    // Trade 903 consumes a locked 10 USDT and pays another 0.003
    // from free cash. Ignore duplicate deliveries of earlier executions.
    let third = reports
        .iter()
        .find(|r| r.native_trade_id.as_deref() == Some("903"));
    if let Some(trade) = third {
        assert_eq!(trade.kind, VenueReportKind::Filled);
        assert_eq!(trade.qty, Qty::parse("0.1").unwrap());
        assert_eq!(trade.price, Price::parse("100").unwrap());
        assert_eq!(trade.fee, Cash::parse("0.003").unwrap());
        assert_eq!(trade.fee_asset.as_str(), "USDT");
    }
    let cutoff = jsonutil::now_ns();
    let row = Json::object()
        .set("kind", Json::str("TRADE_FEE"))
        .set("id", Json::str("late-fee-902"))
        .set("at_ns", Json::int(fill.time.ticks_ns))
        .set("asset", Json::str("USDT"))
        .set("amount", Json::str("-0.002"))
        .set("instrument", Json::str("BTCUSDT"))
        .set("strategy", Json::str("A"))
        .set("client_order_id", Json::str(&fill.client_order_id))
        .set("venue_order_id", Json::str(&fill.venue_order_id))
        .set("native_trade_id", Json::str("902"));
    let balance = |asset: &str, free: &str, locked: &str| {
        Json::object()
            .set("asset", Json::str(asset))
            .set("free", Json::str(free))
            .set("locked", Json::str(locked))
    };
    Json::object()
        .set("schema", Json::str("myrmeon-account-witness/1"))
        .set("risk_domain", Json::str("operator"))
        .set("venue", Json::str(fill.venue.as_str()))
        .set("account", Json::str(fill.account.as_str()))
        .set("product", Json::str("SPOT"))
        .set("cutoff_ns", Json::int(cutoff))
        .set(
            "coverage",
            Json::object()
                .set("from_ns", Json::int(0))
                .set("through_ns", Json::int(cutoff))
                .set("complete", Json::Bool(true)),
        )
        .set("positions", Json::array(vec![]))
        .set(
            "balances",
            Json::array(vec![
                if third.is_some() {
                    balance("USDT", "9962.993", "5")
                } else {
                    balance("USDT", "9962.996", "15")
                },
                balance("BTC", if third.is_some() { "0.32" } else { "0.22" }, "0"),
            ]),
        )
        .set("settlements", Json::array(vec![row.clone(), row]))
}

fn verify_statement(source: &[DurableEpoch], statement: &Json) {
    let mut events = source
        .iter()
        .flat_map(|epoch| &epoch.events)
        .filter(|e| e.sequence > 27 && e.sequence <= 29);
    let fee = events.next().unwrap();
    let wallet = events.next().unwrap();
    assert!(events.next().is_none());
    for event in [fee, wallet] {
        assert_eq!(event.event_type, DomainEventType::RecoveryObserved);
        assert_eq!(event.stream_epoch, 4);
        assert!(event.order_ref.is_none());
    }
    assert_eq!(
        fee.payload.str_field("disposition"),
        Ok("ACCOUNT_SETTLEMENT")
    );
    assert_eq!(
        fee.payload.get("settlement"),
        statement
            .get("settlements")
            .unwrap()
            .as_array()
            .unwrap()
            .first()
    );
    assert_eq!(fee.payload.get("cutoff_ns"), statement.get("cutoff_ns"));
    assert_eq!(
        wallet.payload.str_field("disposition"),
        Ok("ACCOUNT_DIFFERENCES")
    );
    assert_eq!(wallet.payload.get("witness"), Some(statement));
    assert_eq!(
        wallet.payload.get("differences"),
        Some(&Json::array(vec![]))
    );
}
