//! A feature-disabled reader must reject the controlled fee envelope.
//! The normal zero execution is valid in both binaries.
mod common;
use common::*;
use myrmeon_core::core::EconomicCore;
use myrmeon_core::event::{DomainEvent, VenueReportKind};
use myrmeon_core::fixed::Cash;
use myrmeon_core::ids::{Digest, Product, Side};
use myrmeon_core::json::Json;

fn funds(v: &str) -> Cash {
    Cash::parse(v).unwrap()
}

#[test]
fn paper_fee_cross_build_contract() {
    let mut f = spot_core();
    let s = f.strategy.clone();
    f.core.allocate(&s, &asset("USDT"), funds("300")).unwrap();
    let proposal = make_proposal(&f, &s, 0, Side::Buy, "101", "0.4", Product::Spot, "BTCUSDT");
    let order = f
        .core
        .admit(&proposal, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs[0]
        .clone();
    let mut first = fill_report(
        &f,
        &order,
        VenueReportKind::PartiallyFilled,
        "0.2",
        "101",
        "0.0202",
        "t2",
        "BTCUSDT",
    );
    first.gross_quote = Some(funds("20.2"));
    f.core.apply_report(&first, &f.logical, &f.mono).unwrap();
    f.core.drain_events();
    let mut close = first;
    close.kind = VenueReportKind::Filled;
    close.native_trade_id = Some("t3".into());
    close.fee = Cash::ZERO;
    let mut legacy = f.core.clone();
    legacy.apply_report(&close, &f.logical, &f.mono).unwrap();
    let rows = legacy.drain_events();
    assert_eq!(rows.len(), 2);
    let normal = EconomicCore::from_state_json(&legacy.to_state_json()).unwrap();
    assert!(!normal.has_unresolved_settlement());
    let mut original = f.core.clone();
    original.replay_events(&rows).unwrap();
    assert_eq!(original.semantic_digest(), normal.semantic_digest());

    let mut proposed = rows[0].clone();
    let hold = Json::object()
        .set("schema", Json::str("myrmeon-paper-quote-hold/1"))
        .set("venue", Json::str("sim"))
        .set("account", Json::str("acct-sim"))
        .set("instrument", Json::str("BTCUSDT"))
        .set("client_order_id", Json::str(&close.client_order_id))
        .set("venue_order_id", Json::str(&close.venue_order_id))
        .set("native_trade_id", Json::str("t3"))
        .set("fill_ref", Json::str(proposed.fill_ref.unwrap().hex()))
        .set("report_digest", Json::str(close.report_digest().hex()))
        .set("fill_sequence", Json::int(proposed.sequence as i64))
        .set("logical_order_id", Json::str(order.logical_order_id.hex()))
        .set("strategy", Json::str(s.as_str()))
        .set("asset", Json::str("USDT"))
        .set("reserved", Json::str("0.0202"));
    let detail = proposed
        .payload
        .get("settlement")
        .unwrap()
        .clone()
        .set("fee_status", Json::str("PENDING_QUOTE_V1"));
    proposed.payload = proposed
        .payload
        .set("pending_quote_fee_v1", hold.clone())
        .set("settlement", detail);
    proposed.payload_digest = Digest::of_json(&proposed.payload);
    proposed.event_id = proposed.compute_event_id();
    let proposed = DomainEvent::from_json(&proposed.to_json()).unwrap();
    let mut reader = f.core.clone();
    let result = reader.replay_event(&proposed);
    #[cfg(not(feature = "paper-fee-fixtures"))]
    {
        assert!(result.is_err());
        assert_eq!(reader.semantic_digest(), f.core.semantic_digest());
    }
    #[cfg(feature = "paper-fee-fixtures")]
    {
        result.unwrap();
        assert!(reader.has_unresolved_settlement());
        assert!(legacy
            .apply_paper_buy_awaiting_fee(&close, &f.logical, &f.mono)
            .is_err());
        assert_eq!(
            f.core
                .apply_paper_buy_awaiting_fee(&close, &f.logical, &f.mono)
                .unwrap(),
            hold
        );
        let records = f.core.drain_events();
        assert_eq!(proposed, records[0]);
        reader.replay_event(&records[1]).unwrap();
        assert_eq!(reader.semantic_digest(), f.core.semantic_digest());
        test_statement(f, hold);
    }
}

#[cfg(feature = "paper-fee-fixtures")]
fn test_statement(mut f: Fixture, hold: Json) {
    let row = Json::object()
        .set("schema", Json::str("myrmeon-paper-first-quote-fee/1"))
        .set("hold", hold)
        .set("fact_id", Json::str("paid-3"))
        .set("at_ns", Json::int(1000))
        .set("fee", Json::str("0.0202"));
    let balance = |name: &str, amount: &str| {
        Json::object()
            .set("asset", Json::str(name))
            .set("free", Json::str(amount))
            .set("locked", Json::str("0"))
    };
    let balances = |amount: &str| Json::array(vec![balance("USDT", amount), balance("BTC", "2.4")]);
    let coverage = Json::object()
        .set("from_ns", Json::int(0))
        .set("through_ns", Json::int(1000))
        .set("complete", Json::Bool(true));
    let statement = Json::object()
        .set("schema", Json::str("myrmeon-account-witness/1"))
        .set("account", Json::str("acct-sim"))
        .set("venue", Json::str("sim"))
        .set("risk_domain", Json::str("risk-sim"))
        .set("product", Json::str("SPOT"))
        .set("cutoff_ns", Json::int(1000))
        .set("coverage", coverage.clone())
        .set("balances", balances("9959.5596"))
        .set("positions", Json::array(vec![]))
        .set("settlements", Json::array(vec![]));
    let page = Json::object()
        .set("schema", Json::str("myrmeon-paper-first-fees/1"))
        .set("statement", statement.clone())
        .set("fees", Json::array(vec![row.clone(), row.clone()]));
    let before = f.core.semantic_digest();
    let extended = statement
        .clone()
        .set("paper_first_fees", page.get("fees").unwrap().clone());
    assert!(f
        .core
        .reconcile_account_witness(&extended, &f.logical, &f.mono)
        .is_err());
    assert_eq!(before, f.core.semantic_digest());
    let mut owner = f.core.clone();
    let mut reader = f.core.clone();
    let full = page.clone().set("statement", extended);
    assert_eq!(
        owner
            .reconcile_paper_first_fees(&full, &f.logical, &f.mono)
            .unwrap(),
        1
    );
    let posted = owner.drain_events();
    assert_eq!(posted.len(), 2);
    reader.replay_events(&posted).unwrap();
    assert_eq!(owner.semantic_digest(), reader.semantic_digest());
    let change = row.clone().set("fee", Json::str("0.02"));
    for invalid in [
        full.set("fees", Json::array(vec![row.clone()])),
        page.clone().set("fees", Json::array(vec![])),
        page.clone()
            .set("fees", Json::array(vec![row.clone(), change.clone()])),
        page.clone()
            .set("fees", Json::array(vec![change.clone(), row.clone()])),
        page.clone().set(
            "fees",
            Json::array(vec![
                row.clone(),
                row.clone().set("fact_id", Json::str("other")),
            ]),
        ),
        page.clone().set(
            "statement",
            statement
                .clone()
                .set("coverage", coverage.set("complete", Json::Bool(false))),
        ),
        page.clone().set(
            "statement",
            statement.clone().set("account", Json::str("wrong")),
        ),
        page.clone().set(
            "statement",
            statement.clone().set("balances", balances("9959.5798")),
        ),
        page.clone().set(
            "statement",
            statement
                .clone()
                .set("settlements", Json::array(vec![row.clone()])),
        ),
    ] {
        assert!(f
            .core
            .reconcile_paper_first_fees(&invalid, &f.logical, &f.mono)
            .is_err());
        assert_eq!(before, f.core.semantic_digest());
        assert_eq!(f.core.pending_event_count(), 0);
        assert!(f.core.settlement_blocked(&f.strategy));
    }
    let mut replay =
        EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    assert_eq!(
        f.core
            .reconcile_paper_first_fees(&page, &f.logical, &f.mono)
            .unwrap(),
        1
    );
    let events = f.core.drain_events();
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[0].payload.str_field("disposition").unwrap(),
        "PAPER_QUOTE_FEE_REPORTED_V1"
    );
    assert_eq!(
        events[1].payload.str_field("disposition").unwrap(),
        "ACCOUNT_DIFFERENCES"
    );
    replay.replay_event(&events[0]).unwrap();
    let mut interrupted =
        EconomicCore::from_recovery_image(replay.recovery_image().unwrap()).unwrap();
    assert_eq!(
        interrupted
            .reconcile_paper_first_fees(&page, &f.logical, &f.mono)
            .unwrap(),
        0
    );
    assert_eq!(interrupted.drain_events(), [events[1].clone()]);
    replay.replay_event(&events[1]).unwrap();
    for core in [&mut replay, &mut interrupted] {
        assert_eq!(
            core.reconcile_paper_first_fees(&page, &f.logical, &f.mono)
                .unwrap(),
            0
        );
        assert_eq!(core.pending_event_count(), 0);
        assert_eq!(core.semantic_digest(), f.core.semantic_digest());
        assert!(!core.has_unresolved_settlement());
        assert!(core
            .reconcile_paper_first_fees(
                &page.clone().set("fees", Json::array(vec![change.clone()])),
                &f.logical,
                &f.mono
            )
            .is_err());
        assert!(core.settlement_blocked(&f.strategy));
        assert_eq!(
            core.ledger().strategy(&f.strategy).unwrap().fees_paid,
            funds("0.0404")
        );
    }
}
