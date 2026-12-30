mod common;
use common::{asset, config};
use myrmeon_core::core::EconomicCore;
use myrmeon_core::event::{DomainEvent, DomainEventType};
use myrmeon_core::ids::{AccountId, Product, VenueId};
use myrmeon_core::time::{LogicalTime, MonoTime, TimelineId};
use myrmeon_core::{Digest, EconError, Json};

// Synthetic native ticket with an explicit no-wait policy.
fn request() -> Json {
    Json::parse(
        r#"{
  "schema": "myrmeon-order-request/2",
  "request_id": "fixture-gtc-001",
  "account_scope": "fixture-wallet",
  "book": "personal",
  "origin": "PERSONAL",
  "authorization_generation": 1,
  "policy_version": 1,
  "deadline_ns": "60000000000",
  "wait_policy": "NO_WAIT",
  "order": {
    "venue": "polymarket",
    "product": "PREDICTION_CLAIM",
    "instrument": "fixture-yes",
    "side": "BUY",
    "order_type": "GTC",
    "quantity_kind": "SHARES",
    "quantity": "10",
    "price": "0.5",
    "fee_upper_bps": 1000
  }
}"#,
    )
    .unwrap()
}
fn confirmation(r: &Json) -> Json {
    Json::object()
        .set("request_id", r.get("request_id").unwrap().clone())
        .set("terms_sha256", Json::str(Digest::of_json(r).hex()))
}

fn fixture() -> (EconomicCore, LogicalTime, MonoTime) {
    let mut cfg = config(Product::PredictionClaim, "fixture-yes");
    cfg.descriptor.mode = myrmeon_core::Mode::LiveControlled;
    cfg.base = asset("fixture-yes");
    cfg.quote = asset("pUSD");
    cfg.descriptor.settlement_assets = vec![cfg.base.clone(), cfg.quote.clone()];
    cfg.descriptor.account = AccountId::new("fixture-wallet").unwrap();
    cfg.descriptor.venue = VenueId::new("polymarket").unwrap();
    let t = TimelineId::new("paper").unwrap();
    (
        EconomicCore::new(cfg, t.clone()).unwrap(),
        LogicalTime::new(t, 1),
        MonoTime::new("boot", 1),
    )
}

mod c4 {
    use super::*;
    use myrmeon_core::{
        event::{Action, ApprovedOrderRef, Disposition, TransportKind, VenueReportKind},
        ids::{InstrumentId, Side},
        native_order::NativeOrder,
        Bps, Cash, Mode, Price, Qty,
    };

    fn cash(s: &str) -> Cash {
        Cash::parse(s).unwrap()
    }

    fn claims(default: i64, owner: &str) -> common::Fixture {
        let (core, logical, mono) = fixture();
        let timeline = logical.timeline_id.clone();
        let mut cfg = core.config().clone();
        cfg.risk_contract_version = "myrmeon-risk/2".into();
        cfg.limits.max_position_notional = cash("102");
        cfg.limits.max_account_position_notional = cash("102");
        cfg.fee_bps = Bps(default);
        let mut core = EconomicCore::new(cfg, timeline.clone()).unwrap();
        let strategy = common::strategy(owner);
        core.install_balance(&asset("pUSD"), cash("1000")).unwrap();
        core.allocate(&strategy, &asset("pUSD"), cash("1000")).unwrap();
        for (symbol, rate) in [("pm.high", 500), ("pm.low", 100)] {
            let spec = Json::object()
                .set("market", Json::object())
                .set("asset_id", Json::str(rate.to_string()))
                .set("tick_size", Json::str("0.001"))
                .set("fee_upper_bps", Json::int(rate));
            core.register_personal_market(&InstrumentId::new(symbol).unwrap(), &spec, &logical, &mono).unwrap();
        }
        common::Fixture { core, strategy, logical, mono, timeline }
    }

    fn ticket(f: &mut common::Fixture, id: &str, symbol: &str, qty: &str, fee: i64, budget: bool)
        -> Option<ApprovedOrderRef>
    {
        let market = &f.core.personal_markets()[&InstrumentId::new(symbol).unwrap()];
        let mut order = request().get("order").unwrap().clone()
            .set("instrument", Json::str(symbol))
            .set("market_spec", market.clone())
            .set("quantity", Json::str(qty))
            .set("fee_upper_bps", Json::int(fee));
        if budget {
            order = order.set("order_type", Json::str("FAK")).set("quantity_kind", Json::str("TOTAL_PUSD"));
        }
        let r = request().set("request_id", Json::str(id)).set("order", order);
        f.core.submit_personal_request(&r, &confirmation(&r), &f.logical, &f.mono).unwrap();
        f.core.admit_personal_request(id, &f.strategy, 1, Price::parse("0.5").unwrap(),
            &Default::default(), &f.logical, &f.mono).unwrap()
    }

    #[test]
    fn c4_registered_quantity_ceiling_and_inclusive_budget() {
        for default in [100, 500] {
            let mut f = claims(default, "desk-tickets");
            assert!(ticket(&mut f, "low-fee", "pm.high", "10", 499, false).is_none());
            assert_eq!(f.core.personal_request("low-fee").unwrap().str_field("reason"), Ok("FEE_LIMIT"));
            assert!(ticket(&mut f, "high", "pm.high", "200", 500, false).is_none());
            let rejection = f.core.personal_request("high").unwrap();
            assert_eq!(rejection.str_field("reason"), Ok("POSITION_LIMIT"));
            assert!(rejection.str_field("detail").unwrap().contains("increment=105 "));
            let low = ticket(&mut f, "low", "pm.low", "200", 700, false).unwrap();
            assert_eq!(low.reserved_cash, cash("101"));
            let budget = ticket(&mut f, "budget", "pm.high", "102", 500, true).unwrap();
            assert_eq!(budget.reserved_cash, cash("102"));
            assert_eq!(budget.buy_budget.unwrap().max_principal, cash("97.142857"));
        }
    }

    #[test]
    fn c4_batch_includes_registered_fee_before_install() {
        for (default, symbol, expected) in [
            (100, "pm.high", Disposition::Rejected { code: "POSITION_LIMIT".into() }),
            (500, "pm.low", Disposition::Accepted),
        ] {
            let mut f = claims(default, "s1");
            let mut p = common::make_proposal(&f, &f.strategy, 1, Side::Buy, "0.5", "197", Product::PredictionClaim, symbol);
            p.trigger_key.mode = Mode::LiveControlled;
            p.decision_key.trigger_digest = p.trigger_key.digest();
            // The larger order is provisional when the second one is checked.
            p.actions = ["197", "3"].into_iter().map(|qty| Action::PlaceNative {
                venue: VenueId::new("polymarket").unwrap(),
                instrument: InstrumentId::new(symbol).unwrap(),
                product: Product::PredictionClaim,
                side: Side::Buy,
                price: Price::parse("0.5").unwrap(),
                qty: Qty::parse(qty).unwrap(),
                total_pusd: None,
                reduce_only: false,
                native_order: NativeOrder { order_type: "GTC".into(), ..Default::default() },
            }).collect();
            let receipt = f.core.admit(&p, &f.logical, &f.mono, Some(Price::parse("0.5").unwrap())).unwrap();
            assert_eq!(receipt.disposition, expected);
            assert_eq!(f.core.orders().count(), if expected == Disposition::Accepted { 2 } else { 0 });
        }
    }

    #[test]
    fn c4_partial_pending_and_restored_exposure() {
        let mut f = claims(100, "desk-tickets");
        let order = ticket(&mut f, "first", "pm.high", "170", 500, false).unwrap();
        assert_eq!(order.reserved_cash, cash("89.25"));
        let mut start = common::transport_start(&f, &order, "writer", 1);
        f.core.install_transport_fact(&start, &f.logical, &f.mono).unwrap();
        start.kind = TransportKind::PossiblySent;
        start.writer_sequence = 2;
        f.core.install_transport_fact(&start, &f.logical, &f.mono).unwrap();
        let mut fill = common::fill_report(&f, &order, VenueReportKind::PartiallyFilled,
            "30", "0.5", "0.75", "trade", "pm.high");
        fill.account = AccountId::new("fixture-wallet").unwrap();
        fill.venue = order.venue.clone();
        fill.venue_order_id = format!("0x{:064x}", 0x9101u64);
        fill.fee_asset = asset("pUSD");
        fill.gross_quote = Some(cash("15"));
        f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
        let state = f.core.to_state_json();
        for restore in [false, true] {
            if restore {
                f.core = EconomicCore::from_state_json(&state).unwrap();
            }
            // 140 unfilled shares at 0.50 plus 500 bps still consume 73.50.
            assert!(ticket(&mut f, "over", "pm.high", "26", 500, false).is_none());
            let rejection = f.core.personal_request("over").unwrap();
            assert_eq!(rejection.str_field("reason"), Ok("POSITION_LIMIT"));
            assert!(rejection.str_field("detail").unwrap().contains("pending=73.5 "));
            assert!(ticket(&mut f, "under", "pm.high", "24", 500, false).is_some());
        }
    }
}

#[test]
fn registered_claim_fee_survives_recovery_and_respects_ticket_ceiling() {
    use myrmeon_core::{Cash, Price, ids::InstrumentId};
    let (mut core, t, m) = fixture();
    let book = common::strategy("desk-tickets");
    let cash = Cash::parse("20").unwrap();
    core.install_balance(&asset("pUSD"), cash).unwrap();
    core.allocate(&book, &asset("pUSD"), cash).unwrap();
    let id = InstrumentId::new("pm.additional").unwrap();
    let spec = Json::object().set("market", Json::object()).set("asset_id", Json::str("512"))
        .set("tick_size", Json::str("0.001")).set("fee_upper_bps", Json::int(500));
    core.register_personal_market(&id, &spec, &t, &m).unwrap();
    for cap in [200, 500] {
        let mut restored = EconomicCore::from_state_json(&core.to_state_json()).unwrap();
        let order = request().get("order").unwrap().clone().set("instrument", Json::str(id.as_str()))
            .set("market_spec", spec.clone()).set("fee_upper_bps", Json::int(cap));
        let terms = request().set("order", order);
        restored.submit_personal_request(&terms, &confirmation(&terms), &t, &m).unwrap();
        let approved = restored.admit_personal_request(terms.str_field("request_id").unwrap(),
            &book, 1, Price::parse("0.5").unwrap(), &Default::default(), &t, &m).unwrap();
        assert_eq!(approved.is_some(), cap == 500);
        if let Some(order) = approved {
            assert_eq!(order.reserved_cash, Cash::parse("5.25").unwrap());
        }
    }
}

#[test]
fn t05_bound_terms_deduplicate_without_a_strategy_or_reservation() {
    let (mut core, t, m) = fixture();
    let r = request();
    let c = confirmation(&r);
    assert_eq!(
        c.str_field("terms_sha256").unwrap(),
        "a24f15ccb02229b98cdee896985fe737aea04e6567fa923555e89b6eff2721b5"
    );
    let status = core.submit_personal_request(&r, &c, &t, &m).unwrap();
    assert_eq!(status.str_field("request").unwrap(), "WAITING");
    assert_eq!(status.get("strategy_decision"), Some(&Json::Null));
    assert_eq!(
        status,
        core.submit_personal_request(&r, &c, &t, &m).unwrap()
    );
    let changed = r.clone().set("policy_version", Json::int(2));
    assert!(core.submit_personal_request(&changed, &c, &t, &m).is_err());
    assert!(matches!(
        core.submit_personal_request(&changed, &confirmation(&changed), &t, &m),
        Err(EconError::DuplicateConflict { .. })
    ));
    assert_eq!(core.pending_event_count(), 1);
    let second = r.set("request_id", Json::str("second"));
    core.submit_personal_request(&second, &confirmation(&second), &t, &m)
        .unwrap();
    assert_eq!(core.pending_event_count(), 2);
    assert_eq!(core.orders().count(), 0);
    assert_eq!(core.financial_revision(), 0);
    assert_eq!(core.decision_origin_count(), 0);
}

#[test]
fn t04_withdrawal_is_terminal_across_event_replay_and_checkpoints() {
    let (mut core, t, m) = fixture();
    let mut replay = EconomicCore::from_state_json(&core.to_state_json()).unwrap();
    let r = request();
    let c = confirmation(&r);
    let id = r.str_field("request_id").unwrap();
    core.submit_personal_request(&r, &c, &t, &m).unwrap();
    assert!(core.compact_recovery_image().is_err());
    let pending = core.drain_events();
    let mut restored =
        EconomicCore::from_recovery_image(core.compact_recovery_image().unwrap()).unwrap();
    assert_eq!(restored.personal_request(id), core.personal_request(id));
    let terminal = restored.withdraw_personal_request(id, &t, &m).unwrap();
    assert_eq!(terminal.str_field("request").unwrap(), "WITHDRAWN");
    assert_eq!(terminal.str_field("write").unwrap(), "PROVEN_NOT_SENT");
    assert_eq!(
        terminal,
        restored.withdraw_personal_request(id, &t, &m).unwrap()
    );
    let tail = restored.drain_events();
    assert_eq!((pending.len(), tail.len()), (1, 1));
    for e in pending.into_iter().chain(tail) {
        assert_eq!(e.event_type, DomainEventType::PersonalRequestChanged);
        assert!(e.strategy_instance.is_none() && e.order_ref.is_none());
        let decoded =
            DomainEvent::from_json(&Json::parse(&e.to_json().canonical_string()).unwrap()).unwrap();
        replay.replay_event(&decoded).unwrap();
        replay.replay_event(&decoded).unwrap();
    }
    assert_eq!(replay.semantic_digest(), restored.semantic_digest());
    let mut recovered =
        EconomicCore::from_recovery_image(restored.recovery_image().unwrap()).unwrap();
    assert_eq!(
        terminal,
        recovered.submit_personal_request(&r, &c, &t, &m).unwrap()
    );
    assert_eq!(recovered.pending_event_count(), 0);
}

#[test]
fn t04_expiry_wins_at_deadline_even_when_withdrawal_arrives_first() {
    for action in ["submit", "expire", "withdraw"] {
        let (mut core, mut t, m) = fixture();
        let r = request();
        let c = confirmation(&r);
        let id = r.str_field("request_id").unwrap();
        if action != "submit" {
            core.submit_personal_request(&r, &c, &t, &m).unwrap();
            t.ticks_ns = 59_999_999_999;
            assert_eq!(
                core.expire_personal_request(id, &t, &m)
                    .unwrap()
                    .str_field("request")
                    .unwrap(),
                "WAITING"
            );
            assert_eq!(core.pending_event_count(), 1);
        }
        t.ticks_ns = 60_000_000_000;
        let result = match action {
            "submit" => core.submit_personal_request(&r, &c, &t, &m),
            "withdraw" => core.withdraw_personal_request(id, &t, &m),
            _ => core.expire_personal_request(id, &t, &m),
        }
        .unwrap();
        assert_eq!(result.str_field("request").unwrap(), "EXPIRED");
        assert_eq!(core.withdraw_personal_request(id, &t, &m).unwrap(), result);
        assert_eq!(core.orders().count(), 0);
    }
}

#[test]
fn mismatched_scope_or_authorization_never_produces_a_request() {
    let (mut core, t, m) = fixture();
    for r in [
        request().set("account_scope", Json::str("other")),
        request().set("authorization_generation", Json::int(2)),
        request().set("origin", Json::str("STRATEGY")),
        request().set("extra", Json::Null),
    ] {
        assert!(core
            .submit_personal_request(&r, &confirmation(&r), &t, &m)
            .is_err());
    }
    assert_eq!(core.pending_event_count(), 0);
}
#[test]
fn personal_admission_is_once_and_partial_cancel_replays_after_unknown() {
    use myrmeon_core::event::{TransportKind, VenueReportKind};
    use myrmeon_core::{Cash, Price};
    let cash = |s: &str| Cash::parse(s).unwrap();
    let (mut core, t, m) = fixture();
    let owner = common::strategy("desk-tickets");
    let quote = asset("pUSD");
    core.install_balance(&quote, cash("8")).unwrap();
    core.allocate(&owner, &quote, cash("8")).unwrap();
    let mut replay = EconomicCore::from_state_json(&core.to_state_json()).unwrap();
    let r = request();
    let id = r.str_field("request_id").unwrap();
    let admit = |c: &mut EconomicCore, id: &str| {
        c.admit_personal_request(
            id,
            &owner,
            1,
            Price::parse("0.5").unwrap(),
            &Default::default(),
            &t,
            &m,
        )
        .unwrap()
    };
    core.submit_personal_request(&r, &confirmation(&r), &t, &m)
        .unwrap();
    let approved =
        admit(&mut core, id).unwrap_or_else(|| panic!("{:?}", core.personal_request(id)));
    assert_eq!(Some(core.seq()), core.personal_order_sequence(id));
    assert!(admit(&mut core, id).is_none());
    let next = r.clone().set("request_id", Json::str("next"));
    core.submit_personal_request(&next, &confirmation(&next), &t, &m)
        .unwrap();
    assert!(admit(&mut core, "next").is_none());
    assert_eq!(
        core.personal_request("next")
            .unwrap()
            .str_field("reason")
            .unwrap(),
        "INSUFFICIENT_FUNDS"
    );
    assert_eq!(core.orders().count(), 1);
    assert_eq!(core.decision_origin_count(), 0);
    let events = core.drain_events();
    assert!(events.iter().all(|e| e.strategy_instance.is_none()));
    replay.replay_events(&events).unwrap();
    assert_eq!(core.semantic_digest(), replay.semantic_digest());
    let mut f = common::Fixture {
        core,
        logical: t.clone(),
        mono: m.clone(),
        timeline: t.timeline_id.clone(),
        strategy: owner.clone(),
    };
    let mut start = common::transport_start(&f, &approved, "writer", 1);
    f.core.install_transport_fact(&start, &t, &m).unwrap();
    start.kind = TransportKind::PossiblySent;
    start.writer_sequence = 2;
    f.core.install_transport_fact(&start, &t, &m).unwrap();
    replay.replay_events(&f.core.drain_events()).unwrap();
    assert_eq!(
        replay
            .personal_request(id)
            .unwrap()
            .str_field("write")
            .unwrap(),
        "POSSIBLY_SENT"
    );
    f.core = EconomicCore::from_recovery_image(replay.compact_recovery_image().unwrap()).unwrap();
    assert!(admit(&mut f.core, id).is_none());
    let mut report = common::fill_report(
        &f,
        &approved,
        VenueReportKind::PartiallyFilled,
        "4",
        "0.5",
        "0.001",
        "one",
        "fixture-yes",
    );
    report.account = AccountId::new("fixture-wallet").unwrap();
    report.venue = approved.venue.clone();
    report.venue_order_id = format!("0x{:064x}", 0x9101u64);
    report.fee_asset = quote.clone();
    report.gross_quote = Some(cash("2"));
    f.core.apply_report(&report, &t, &m).unwrap();
    f.core.apply_report(&report, &t, &m).unwrap();
    assert_eq!(
        f.core
            .personal_request(id)
            .unwrap()
            .str_field("order")
            .unwrap(),
        "PARTIALLY_FILLED"
    );
    report.kind = VenueReportKind::Canceled;
    report.native_trade_id = None;
    report.gross_quote = None;
    report.fee = Cash::ZERO;
    f.core.apply_report(&report, &t, &m).unwrap();
    replay.replay_events(&f.core.drain_events()).unwrap();
    assert_eq!(f.core.semantic_digest(), replay.semantic_digest());
    let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    for model in [&f.core, &replay, &restored] {
        let rows = model.account_activity_page(None, 25).unwrap().0;
        assert_eq!(rows.iter().filter(|row| row.1 == id).count(), 1);
        assert!(rows.iter().all(|row| row.2.is_none()));
    }
    let book = replay.ledger().strategy(&owner).unwrap();
    assert_eq!(book.assets.balance(&quote).reserved, Cash::ZERO);
    assert_eq!(book.assets.balance(&quote).free, cash("5.999"));
    assert_eq!(book.assets.balance(&asset("fixture-yes")).free, cash("4"));
    assert!(admit(&mut replay, "next").is_none());
}


fn spot_ticket(funds: &str) -> (common::Fixture, Json) {
    spot_ticket_with_limits(funds, true, "0")
}

fn spot_ticket_with_limits(funds: &str, band: bool, position_cap: &str) -> (common::Fixture, Json) {
    spot_ticket_caps(funds, band, position_cap, "0")
}

fn spot_ticket_caps(funds: &str, band: bool, position_cap: &str, account: &str) -> (common::Fixture, Json) {
    use myrmeon_core::Cash;
    let mut cfg = config(Product::Spot, "ETHUSDT");
    cfg.descriptor.mode = myrmeon_core::Mode::Live;
    cfg.descriptor.venue = VenueId::new("binance").unwrap();
    cfg.descriptor.account = AccountId::new("fixture-wallet").unwrap();
    cfg.base = asset("ETH");
    cfg.descriptor.settlement_assets = vec![cfg.base.clone(), cfg.quote.clone()];
    if !band {
        cfg.limits.price_band_bps = None;
    }
    cfg.limits.max_position_notional = Cash::parse(position_cap).unwrap();
    cfg.limits.max_account_position_notional = Cash::parse(account).unwrap();
    cfg.risk_contract_version = "myrmeon-risk/2".into();
    let timeline = TimelineId::new("spot-test").unwrap();
    let mut core = EconomicCore::new(cfg, timeline.clone()).unwrap();
    let strategy = common::strategy("desk-tickets");
    let q = asset("USDT");
    core.install_balance(&q, Cash::parse(funds).unwrap()).unwrap();
    core.allocate(&strategy, &q, Cash::parse(funds).unwrap()).unwrap();
    let terms = request().set("order", Json::parse(r#"{
        "venue":"binance","product":"SPOT","instrument":"ETHUSDT",
        "side":"BUY","order_type":"MARKET","quantity_kind":"BASE",
        "quantity":"0.02","max_order":"50","fee_upper_bps":10
    }"#).unwrap());
    (common::Fixture { core, strategy, logical: LogicalTime::new(timeline.clone(), 1),
        mono: MonoTime::new("boot", 1), timeline }, terms)
}

#[test]
fn spot_quantity_market_buy_needs_a_real_payment_cap() {
    let (mut f, terms) = spot_ticket("100");
    for cap in ["0", "999999999999999999.99999999", "1000000000000000000"] {
        let order = terms.get("order").unwrap().clone().set("max_order", Json::str(cap));
        let bad = terms.clone().set("order", order);
        assert!(f.core.validate_personal_terms(&bad).is_err(), "{cap}");
        assert!(f.core.submit_personal_request(&bad, &confirmation(&bad), &f.logical, &f.mono).is_err());
        assert_eq!(f.core.pending_event_count(), 0);
    }
}

#[test]
fn direct_ticket_cannot_exceed_either_reviewed_value_or_account_limit() {
    use myrmeon_core::Price;
    for (reference, payment_cap) in [("2500.01", "50"), ("2000", "100001")] {
        let (mut f, terms) = spot_ticket("120000");
        let order = terms.get("order").unwrap().clone().set("max_order", Json::str(payment_cap));
        let terms = terms.set("order", order);
        let id = terms.str_field("request_id").unwrap();
        f.core.submit_personal_request(&terms, &confirmation(&terms), &f.logical, &f.mono).unwrap();
        assert!(f.core.admit_personal_request(id, &f.strategy, 1, Price::parse(reference).unwrap(),
            &Default::default(), &f.logical, &f.mono).unwrap().is_none());
        assert_eq!(f.core.personal_request(id).unwrap().str_field("reason"), Ok("RISK_LIMIT"));
        assert!(f.core.personal_order_ref(id).is_none());
    }
}

#[test]
fn spot_quantity_market_buy_reserves_cap_plus_fee_then_releases_only_remainder() {
    use myrmeon_core::{Cash, Price, Qty};
    use myrmeon_core::event::VenueReportKind;
    let cash = |s: &str| Cash::parse(s).unwrap();
    for funds in ["50.04999999", "50.05"] {
        let (mut f, terms) = spot_ticket(funds);
        let id = terms.str_field("request_id").unwrap();
        let mut replay = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        f.core.submit_personal_request(&terms, &confirmation(&terms), &f.logical, &f.mono).unwrap();
        assert_eq!(f.core.personal_spot_buy_reserve(&terms).unwrap(),
            Some((cash("50"), cash("0.05"), cash("50.05"))));
        let result = f.core.admit_personal_request(id, &f.strategy, 1, Price::parse("2000").unwrap(),
            &Default::default(), &f.logical, &f.mono).unwrap();
        if funds == "50.04999999" {
            assert!(result.is_none());
            assert_eq!(f.core.personal_request(id).unwrap().str_field("reason").unwrap(), "INSUFFICIENT_FUNDS");
            continue;
        }
        let approved = result.unwrap();
        assert_eq!(approved.reserved_cash, cash("50.05"));
        assert_eq!(approved.qty, Qty::parse("0.02").unwrap());
        assert!(approved.buy_budget.is_none());
        assert_eq!(approved.native_order.as_ref().unwrap().quote_notional_limit, Some(cash("50")));
        let start = common::transport_start(&f, &approved, "writer", 1);
        f.core.install_transport_fact(&start, &f.logical, &f.mono).unwrap();
        let mut report = common::fill_report(&f, &approved, VenueReportKind::PartiallyFilled,
            "0.01", "2000", "0.02", "17", "ETHUSDT");
        report.account = AccountId::new("fixture-wallet").unwrap();
        report.venue = approved.venue.clone();
        report.gross_quote = Some(cash("20"));
        f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
        let balance = |c: &EconomicCore| c.ledger().strategy(&f.strategy).unwrap().assets.balance(&asset("USDT"));
        assert_eq!(balance(&f.core).reserved, cash("30.03"));
        report.kind = VenueReportKind::Canceled;
        report.native_trade_id = None;
        report.gross_quote = None;
        report.fee = Cash::ZERO;
        f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
        assert_eq!(balance(&f.core).reserved, Cash::ZERO);
        assert_eq!(balance(&f.core).free, cash("30.03"));
        replay.replay_events(&f.core.drain_events()).unwrap();
        assert_eq!(f.core.semantic_digest(), replay.semantic_digest());
    }
}

#[test]
fn binance_fixed_limit_only_needs_a_quote_for_market_based_rules() {
    use myrmeon_core::{Cash, Price};
    for (band, cap, allowed) in [(false, "0", true), (true, "0", false), (false, "200", false)] {
        let (mut f, terms) = spot_ticket_with_limits("100.1", band, cap);
        let market = terms.get("order").unwrap();
        assert!(!f.core.personal_limit_independent(market).unwrap());
        let order = market.clone().set("order_type", Json::str("LIMIT"))
            .set("time_in_force", Json::str("GTC")).set("quantity", Json::str("1"))
            .set("price", Json::str("100")).set("max_order", Json::str("120"));
        assert_eq!(f.core.personal_limit_independent(&order).unwrap(), allowed);
        let terms = terms.set("order", order);
        let id = terms.str_field("request_id").unwrap();
        f.core.submit_personal_request(&terms, &confirmation(&terms), &f.logical, &f.mono).unwrap();
        let approved = f.core.admit_personal_request(id, &f.strategy, 1, Price::ZERO,
            &Default::default(), &f.logical, &f.mono).unwrap();
        assert_eq!(approved.is_some(), allowed);
        if let Some(order) = approved {
            assert_eq!(order.reserved_cash, Cash::parse("100.1").unwrap());
        } else {
            assert_eq!(f.core.personal_request(id).unwrap().str_field("reason"), Ok("MARKET_REFERENCE_REQUIRED"));
        }
    }
}

#[test]
fn l2_l3_explicit_position_limits_need_a_mark_without_creating_ticket_caps() {
    use myrmeon_core::{Cash, Price};
    let exact = "999999999999999999.99999999";
    for (band, strategy, account, independent) in [
        (false, "0", "0", true),
        (true, "0", "0", false),
        (false, exact, "0", false),
        (false, "0", exact, false),
    ] {
        for quoted in [false, true] {
            let (mut f, template) = spot_ticket_caps("100", band, strategy, account);
            let mut replay = f.core.clone();
            let order = Json::parse(r#"{
                "venue":"binance","product":"SPOT","instrument":"ETHUSDT","side":"BUY",
                "order_type":"LIMIT","time_in_force":"GTC","quantity_kind":"BASE",
                "quantity":"1","price":"10","fee_upper_bps":10
            }"#).unwrap();
            assert_eq!(f.core.personal_limit_independent(&order).unwrap(), independent);
            let terms = template.set("order", order);
            let id = terms.str_field("request_id").unwrap();
            f.core.submit_personal_request(&terms, &confirmation(&terms), &f.logical, &f.mono).unwrap();
            let px = if quoted { Price::parse("10").unwrap() } else { Price::ZERO };
            if quoted {
                f.core.set_spot_position_mark(&myrmeon_core::ids::InstrumentId::new("ETHUSDT").unwrap(), px);
            }
            let admitted = f.core.admit_personal_request(id, &f.strategy, 1, px,
                &Default::default(), &f.logical, &f.mono).unwrap();
            assert_eq!(admitted.is_some(), independent || quoted,
                "band={band}, strategy={strategy}, account={account}, quoted={quoted}, state={:?}",
                f.core.personal_request(id));
            if let Some(order) = admitted {
                assert_eq!(order.reserved_cash, Cash::parse("10.01").unwrap());
            } else {
                assert_eq!(f.core.personal_request(id).unwrap().str_field("reason"), Ok("MARKET_REFERENCE_REQUIRED"));
            }
            assert_eq!(f.core.personal_terms(id), Some(&terms));
            replay.replay_events(&f.core.drain_events()).unwrap();
            assert_eq!(replay.personal_terms(id), Some(&terms));
            let restored = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
            assert_eq!(restored.personal_terms(id), Some(&terms));
        }
    }
}

#[test]
fn spot_limit_preview_matches_exact_hold_at_admission() {
    use myrmeon_core::{Cash, Price};
    let cash = |v| Cash::parse(v).unwrap();
    for (funds, allowed) in [("100.09999999", false), ("100.1", true)] {
        let (mut f, terms) = spot_ticket(funds);
        let order = terms.get("order").unwrap().clone().set("order_type", Json::str("LIMIT"))
            .set("time_in_force", Json::str("GTC")).set("quantity", Json::str("1"))
            .set("price", Json::str("100")).set("max_order", Json::str("120"));
        let terms = terms.set("order", order);
        let id = terms.str_field("request_id").unwrap();
        assert_eq!(f.core.personal_spot_buy_reserve(&terms).unwrap(),
            Some((cash("100"), cash("0.1"), cash("100.1"))));
        f.core.submit_personal_request(&terms, &confirmation(&terms), &f.logical, &f.mono).unwrap();
        let approved = f.core.admit_personal_request(id, &f.strategy, 1, Price::parse("101").unwrap(),
            &Default::default(), &f.logical, &f.mono).unwrap();
        assert_eq!(approved.is_some(), allowed);
        if let Some(order) = approved {
            assert_eq!(order.reserved_cash, cash("100.1"));
        } else {
            assert_eq!(f.core.personal_request(id).unwrap().str_field("reason"), Ok("INSUFFICIENT_FUNDS"));
        }
    }
}

#[test]
fn terminal_spot_order_discloses_book_debt_after_fee_overrun() {
    use myrmeon_core::{Cash, Price};
    use myrmeon_core::event::VenueReportKind;
    for (fee, due, expected) in [("0.05", "0", "NONE"), ("0.15", "0.1", "BOOK_SETTLEMENT_DUE")] {
        let (mut f, terms) = spot_ticket("50.05");
        let id = terms.str_field("request_id").unwrap();
        let mut replay = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        f.core.submit_personal_request(&terms, &confirmation(&terms), &f.logical, &f.mono).unwrap();
        let order = f.core.admit_personal_request(id, &f.strategy, 1, Price::parse("2500").unwrap(),
            &Default::default(), &f.logical, &f.mono).unwrap().unwrap();
        let start = common::transport_start(&f, &order, "writer", 1);
        f.core.install_transport_fact(&start, &f.logical, &f.mono).unwrap();
        let mut report = common::fill_report(&f, &order, VenueReportKind::Filled,
            "0.02", "2500", fee, "17", "ETHUSDT");
        report.account = AccountId::new("fixture-wallet").unwrap();
        report.venue = order.venue.clone();
        report.gross_quote = Some(Cash::parse("50").unwrap());
        f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
        replay.replay_events(&f.core.drain_events()).unwrap();
        let restored = EconomicCore::from_state_json(&replay.to_state_json()).unwrap();
        for core in [&f.core, &replay, &restored] {
            let entry = core.order(&order.logical_order_id).unwrap();
            assert_eq!(entry.state.as_str(), "FILLED");
            let assets = &core.ledger().strategy(&f.strategy).unwrap().assets;
            assert_eq!(assets.balance(&asset("USDT")).settlement_due, Cash::parse(due).unwrap());
            assert_eq!(core.order_liability(entry), expected);
            assert_eq!(core.personal_request(id).unwrap().str_field("liability"), Ok(expected));
            assert_eq!(core.settlement_blocked(&f.strategy), due != "0");
        }
    }
}

#[test]
fn partial_spot_cancel_unknown_keeps_reserve_until_late_fill_and_settlement() {
    use myrmeon_core::event::{TransportKind, VenueReportKind};
    use myrmeon_core::{Cash, Price, Qty};
    let cash = |s: &str| Cash::parse(s).unwrap();
    for fills_all in [false, true] {
        let (mut f, ticket) = spot_ticket("100.1");
        let terms = ticket.clone().set("order", ticket.get("order").unwrap().clone()
            .set("order_type", Json::str("LIMIT")).set("price", Json::str("100"))
            .set("quantity", Json::str("1")).set("max_order", Json::str("100"))
            .set("time_in_force", Json::str("GTC")));
        let id = terms.str_field("request_id").unwrap();
        let mut replay = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        let (t, m) = (&f.logical, &f.mono);
        f.core.submit_personal_request(&terms, &confirmation(&terms), t, m).unwrap();
        let approved = f.core.admit_personal_request(id, &f.strategy, 1, Price::parse("100").unwrap(),
            &Default::default(), t, m).unwrap().unwrap();
        let target = approved.logical_order_id;
        let mut fact = common::transport_start(&f, &approved, "writer", 1);
        f.core.install_transport_fact(&fact, t, m).unwrap();
        let mut fill = common::fill_report(&f, &approved, VenueReportKind::PartiallyFilled,
            "0.2", "100", "0.02", "17", "ETHUSDT");
        fill.account = AccountId::new("fixture-wallet").unwrap();
        fill.venue = approved.venue.clone();
        fill.venue_order_id = "123".into();
        fill.gross_quote = Some(cash("20"));
        f.core.apply_report(&fill, t, m).unwrap();
        let fingerprint = |c: &EconomicCore| Digest::of_json(&c.order(&target).unwrap().to_state_json());
        let req = Digest::of(b"cancel remainder");
        let deadline = m.ticks_ns + 100;
        let (_, cancel) = f.core.operator_cancel(&f.strategy, target, 1, fingerprint(&f.core),
            "cancel-1", req, deadline, t, m).unwrap();
        fact.attempt_id = cancel.unwrap().attempt();
        for kind in [TransportKind::CancelWriterStarted, TransportKind::CancelPossiblySent] {
            fact.kind = kind;
            fact.writer_sequence += 1;
            f.core.install_transport_fact(&fact, t, m).unwrap();
        }
        assert!(f.core.operator_cancel(&f.strategy, target, 1, fingerprint(&f.core),
            "cancel-2", req, deadline, t, m).is_err());
        let partial = f.core.order(&target).unwrap();
        assert_eq!(partial.filled_qty, cash("0.2"));
        assert_eq!(partial.reserved_cash, cash("80.08"));
        assert_eq!(f.core.order_liability(partial), "PARTIAL_AND_RESERVED");
        replay.replay_events(&f.core.drain_events()).unwrap();
        assert_eq!(f.core.semantic_digest(), replay.semantic_digest());
        if fills_all {
            fill.kind = VenueReportKind::Filled;
            fill.qty = Qty::parse("0.8").unwrap();
            fill.gross_quote = Some(cash("80"));
            fill.fee = cash("0.08");
        } else {
            // Cancellation is known before the missing 0.1 fill arrives.
            let mut canceled = fill.clone();
            canceled.kind = VenueReportKind::Canceled;
            canceled.native_trade_id = None;
            canceled.gross_quote = None;
            canceled.fee = Cash::ZERO;
            canceled.qty = Qty::parse("0.3").unwrap();
            f.core.apply_report(&canceled, t, m).unwrap();
            let pending = f.core.order(&target).unwrap();
            assert_eq!(f.core.order_liability(pending), "SETTLEMENT_PENDING");
            assert_eq!(pending.reserved_cash, cash("80.08"));
            fill.qty = Qty::parse("0.1").unwrap();
            fill.gross_quote = Some(cash("10"));
            fill.fee = cash("0.01");
        }
        fill.native_trade_id = Some("18".into());
        f.core.apply_report(&fill, t, m).unwrap();
        f.core.apply_report(&fill, t, m).unwrap();
        let end = f.core.order(&target).unwrap();
        assert_eq!(end.state.as_str(), if fills_all { "FILLED" } else { "CANCELED" });
        assert_eq!(f.core.order_liability(end), "NONE");
        assert_eq!(end.reserved_cash, Cash::ZERO);
        assert_eq!(end.released, if fills_all { Cash::ZERO } else { cash("70.07") });
        assert_eq!(end.fills.len(), 2);
        replay.replay_events(&f.core.drain_events()).unwrap();
        assert_eq!(f.core.semantic_digest(), replay.semantic_digest());
    }
}

#[test]
fn t08_wait_consent_is_versioned_and_bound_to_the_reviewed_resting_order() {
    let (mut core, t, m) = fixture();
    let now = request();
    let wait = now.clone().set("wait_policy", Json::str("UNTIL_DEADLINE"));
    let legacy = wait.clone().set("schema", Json::str("myrmeon-order-request/1"));
    assert!(core.validate_personal_terms(&legacy).is_err());
    assert!(!EconomicCore::personal_wait_allowed(&legacy));
    let before = core.to_state_json();
    assert!(core.submit_personal_request(&legacy, &confirmation(&legacy), &t, &m).is_err());
    assert_eq!(core.to_state_json(), before);
    assert!(EconomicCore::personal_wait_allowed(&wait));
    assert!(!EconomicCore::personal_wait_allowed(&now));
    assert!(core.validate_personal_terms(&now).is_ok());
    assert!(core.submit_personal_request(&wait, &confirmation(&now), &t, &m).is_err());
    assert!(core.submit_personal_request(&wait, &confirmation(&wait), &t, &m).is_ok());
    assert!(core.submit_personal_request(&now, &confirmation(&now), &t, &m).is_err());
    let mut replay = fixture().0;
    for event in core.drain_events() {
        replay.replay_event(&event).unwrap();
    }
    assert_eq!(replay.semantic_digest(), core.semantic_digest());
    for kind in ["FAK", "FOK"] {
        let order = wait.get("order").unwrap().clone().set("order_type", Json::str(kind));
        let invalid = wait.clone().set("order", order);
        assert!(core.validate_personal_terms(&invalid).is_err());
        assert!(!EconomicCore::personal_wait_allowed(&invalid));
    }
    let (f, now) = spot_ticket("100");
    assert!(f.core.validate_personal_terms(&now).is_ok());
    assert!(!EconomicCore::personal_wait_allowed(&now));
    let market = now.set("wait_policy", Json::str("UNTIL_DEADLINE"));
    assert!(f.core.validate_personal_terms(&market).is_err());
    for tif in ["IOC", "FOK", "GTC"] {
        let order = market.get("order").unwrap().clone().set("order_type", Json::str("LIMIT"))
            .set("price", Json::str("2000")).set("time_in_force", Json::str(tif));
        let versioned = market.clone().set("order", order);
        assert_eq!(f.core.validate_personal_terms(&versioned).is_ok(), tif == "GTC");
        assert_eq!(EconomicCore::personal_wait_allowed(&versioned), tif == "GTC");
    }
}

#[test]
fn t08_journal_ack_cannot_restart_an_immediate_send_window() {
    let (mut f, market) = spot_ticket("100");
    let id = market.str_field("request_id").unwrap();
    let before = f.core.ledger().to_state_json();
    f.core.submit_personal_request(&market, &confirmation(&market), &f.logical, &f.mono).unwrap();
    let later = f.logical.ticks_ns + f.core.config().order_deadline_ns;
    for at in [later, later + 1] {
        let order = f.core.admit_personal_request(id, &f.strategy, 1,
            myrmeon_core::Price::parse("2000").unwrap(), &Default::default(),
            &LogicalTime::new(f.timeline.clone(), at), &MonoTime::new("boot", at)).unwrap();
        assert!(order.is_none());
    }
    let receipt = f.core.personal_request(id).unwrap();
    assert_eq!(receipt.str_field("request"), Ok("REJECTED"));
    assert_eq!(receipt.str_field("write"), Ok("PROVEN_NOT_SENT"));
    assert_eq!(f.core.ledger().to_state_json(), before);
}

#[test]
fn obsolete_wait_consent_is_rejected_on_replay_and_snapshot_restore() {
    let (mut source, t, m) = fixture();
    let terms = request();
    source.submit_personal_request(&terms, &confirmation(&terms), &t, &m).unwrap();
    let mut event = source.drain_events().remove(0);
    let (mut replay, _, _) = fixture();
    let before = replay.to_state_json();
    let old = terms.set("schema", Json::str("myrmeon-order-request/1"))
        .set("wait_policy", Json::str("UNTIL_DEADLINE"));
    event.payload = event.payload
        .set("terms_sha256", Json::str(Digest::of_json(&old).hex()))
        .set("terms", old);
    event.payload_digest = Digest::of_json(&event.payload);
    event.event_id = event.compute_event_id();
    assert!(replay.replay_event(&event).unwrap_err().to_string().contains("REINITIALIZE_REQUIRED"));
    assert_eq!(replay.to_state_json(), before);
    let body = source.semantic_snapshot().set("personal_requests_v1", Json::array(vec![event.payload]));
    let digest = Digest::of_json(&body);
    let err = EconomicCore::from_state_json(&body.set("digest", Json::str(digest.hex()))).err().unwrap();
    assert!(err.to_string().contains("REINITIALIZE_REQUIRED"), "{err}");
}

#[test]
fn activity_preserves_submission_order_through_snapshot_and_replay() {
    let (mut core, t, m) = fixture();
    let mut replay = EconomicCore::from_state_json(&core.to_state_json()).unwrap();
    let ids: Vec<_> = (0..129).map(|i| format!("req-{i}")).collect();
    for id in &ids {
        let terms = request().set("request_id", Json::str(id.as_str()));
        core.submit_personal_request(&terms, &confirmation(&terms), &t, &m).unwrap();
    }
    for id in ids.iter().step_by(3) {
        core.withdraw_personal_request(id, &t, &m).unwrap();
    }
    for event in core.drain_events() {
        replay.replay_event(&event).unwrap();
        replay.replay_event(&event).unwrap();
    }
    let restored = EconomicCore::from_state_json(&core.to_state_json()).unwrap();
    let expected: Vec<_> = ids.iter().rev().map(String::as_str).collect();
    for model in [&core, &restored, &replay] {
        let mut actual = Vec::new();
        let mut cursor = None;
        loop {
            let (page, next) = model.account_activity_page(cursor.as_deref(), 25).unwrap();
            assert!(page.len() <= 25);
            actual.extend(page.into_iter().map(|(_, id, _)| id));
            cursor = next;
            if cursor.is_none() { break; }
        }
        assert_eq!(actual, expected);
        assert!(model.account_activity_page(Some("invalid"), 25).is_err());
    }
}
