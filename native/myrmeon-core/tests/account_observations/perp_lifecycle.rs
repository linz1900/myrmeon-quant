//! A complete one-way linear perpetual lifecycle with booked cash evidence.
use super::*;
use myrmeon_core::{event::Disposition, ids::InstrumentId, perp::PerpOrderOptions};

const SYMBOL: &str = "BTCUSDT-PERP";

fn wallet(f: &Fixture, free: &str, margin: &str, qty: &str, facts: Vec<Json>) -> Json {
    let position = Json::object()
        .set("instrument", Json::str(SYMBOL))
        .set("qty", Json::str(qty))
        .set("margin", Json::str(margin));
    witness(
        f,
        vec![row("BTC", "2", "0"), row("USDT", free, margin)],
        facts,
        vec![position],
    )
}

fn trade(
    f: &mut Fixture,
    slot: u32,
    side: Side,
    price: &str,
    qty: &str,
    fee: &str,
    options: Option<PerpOrderOptions>,
) {
    let p = make_proposal(
        f,
        &strategy("s1"),
        slot,
        side,
        price,
        qty,
        Product::Perpetual,
        SYMBOL,
    );
    let receipt = if let Some(flag) = options {
        f.core
            .admit_perp(&p, &f.logical, &f.mono, None, &[flag])
            .unwrap()
    } else {
        f.core.admit(&p, &f.logical, &f.mono, None).unwrap()
    };
    assert_eq!(receipt.disposition, Disposition::Accepted);
    let order = &receipt.order_refs[0];
    assert_eq!(order.reserved_qty.raw(), 0);
    run_report(
        f,
        order,
        VenueReportKind::Filled,
        qty,
        price,
        fee,
        &slot.to_string(),
        SYMBOL,
        "linear-writer",
        u64::from(slot),
    );
}

fn check_result(
    core: &EconomicCore,
    free: &str,
    margin: &str,
    gross: &str,
    fees: &str,
    funding: &str,
    net: Option<&str>,
) {
    let owner = strategy("s1");
    let perf = core.realized_performance(&owner).unwrap();
    assert_eq!(core.ledger().total(&asset("BTC")).unwrap(), c("2"));
    let quote = core
        .ledger()
        .strategy(&owner)
        .unwrap()
        .assets
        .balance(&asset("USDT"));
    assert_eq!(quote.free, c(free));
    assert_eq!(quote.reserved, Cash::ZERO);
    assert_eq!(core.perp().total_margin().unwrap(), c(margin));
    assert_eq!(perf.str_field("gross_realized_pnl"), Ok(gross));
    assert_eq!(perf.str_field("realized_fees"), Ok(fees));
    assert_eq!(perf.str_field("funding_cashflow"), Ok(funding));
    for key in ["realized_pnl", "net_realized_pnl"] {
        assert_eq!(perf.get(key), Some(&net.map_or(Json::Null, Json::str)));
    }
    assert_eq!(
        perf.str_field("realized_pnl_status"),
        Ok(if net.is_some() { "VALUED" } else { "PARTIAL" })
    );
    if net.is_none() {
        assert!(perf
            .config_array("unavailable_reasons")
            .unwrap()
            .unwrap()
            .contains(&Json::str("PERP_ACCOUNT_RECONCILIATION_PENDING")));
    }
}

fn reconcile(f: &mut Fixture, observation: &Json, clean: bool) {
    let issues = f
        .core
        .reconcile_account_witness(observation, &f.logical, &f.mono)
        .unwrap();
    assert_eq!(issues.is_empty(), clean, "{issues:?}");
    assert_eq!(f.core.has_unresolved_settlement(), !clean);
}

#[test]
fn funding_and_deferred_fees_survive_reduce_close_and_disputed_cash() {
    let mut f = perp_core();
    let owner = strategy("s1");
    f.core.allocate(&owner, &asset("USDT"), c("1000")).unwrap();
    let opening = f.core.to_state_json();
    f.core.drain_events();
    trade(&mut f, 1, Side::Buy, "100", "2", "0.2", None);
    let symbol = InstrumentId::new(SYMBOL).unwrap();
    let position = f.core.perp().position(&owner, &symbol).unwrap();
    assert_eq!(
        position
            .unrealized_pnl(Price::parse("110").unwrap())
            .unwrap(),
        c("20")
    );
    assert_eq!(
        position.to_state_json().str_field("open_entry_fees"),
        Ok("0.2")
    );
    check_result(&f.core, "979.8", "20", "0", "0", "0", Some("0"));

    let payment =
        settlement("native-debit", "FUNDING", "-0.3").set("instrument", Json::str(SYMBOL));
    let fee = |slot: &str, value: &str| {
        settlement(&format!("fee-{slot}"), "TRADE_FEE", value)
            .set("native_trade_id", Json::str(slot))
            .set("instrument", Json::str(SYMBOL))
    };
    let buy_fee = fee("1", "-0.2");
    let reported = wallet(
        &f,
        "9979.5",
        "20",
        "2",
        vec![payment.clone(), buy_fee.clone()],
    );
    let mixed = wallet(
        &f,
        "9979.5",
        "20",
        "2",
        vec![payment.clone(), payment.clone().set("strategy", Json::Null)],
    );
    reconcile(&mut f, &mixed, false);
    check_result(&f.core, "979.8", "20", "0", "0", "0", None);
    reconcile(&mut f, &reported, true);
    let seq = f.core.seq();
    reconcile(&mut f, &reported, true);
    assert_eq!(seq, f.core.seq());
    check_result(&f.core, "979.5", "20", "0", "0", "-0.3", Some("-0.3"));

    trade(
        &mut f,
        2,
        Side::Sell,
        "120",
        "1",
        "0.12",
        Some(PerpOrderOptions::reduce_only()),
    );
    check_result(
        &f.core,
        "1009.38",
        "10",
        "20",
        "0.22",
        "-0.3",
        Some("19.48"),
    );
    let remaining = f.core.perp().position(&owner, &symbol).unwrap();
    assert_eq!(remaining.qty, c("1"));
    assert_eq!(
        remaining.to_state_json().str_field("open_entry_fees"),
        Ok("0.1")
    );
    assert_eq!(
        remaining
            .unrealized_pnl(Price::parse("90").unwrap())
            .unwrap(),
        c("-10")
    );
    let first = f.core.drain_events();
    let checkpoint = f.core.to_state_json();
    f.core = EconomicCore::from_state_json(&checkpoint).unwrap();
    trade(
        &mut f,
        3,
        Side::Sell,
        "90",
        "1",
        "0.09",
        Some(PerpOrderOptions::close_only()),
    );
    assert!(f.core.perp().position(&owner, &symbol).unwrap().is_flat());
    check_result(&f.core, "1009.29", "0", "10", "0.41", "-0.3", Some("9.29"));
    let fees = vec![buy_fee, fee("2", "-0.12"), fee("3", "-0.09")];
    let missing = wallet(&f, "10009.29", "0", "0", fees.clone());
    reconcile(&mut f, &missing, false);
    check_result(&f.core, "1009.29", "0", "10", "0.41", "-0.3", None);
    let mut complete = fees;
    complete.push(payment);
    let confirmed = wallet(&f, "10009.29", "0", "0", complete);
    let second = f.core.drain_events();
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&first).unwrap();
    assert_eq!(replay.to_state_json(), checkpoint);
    replay.replay_events(&second).unwrap();
    let mut tail = EconomicCore::from_state_json(&checkpoint).unwrap();
    tail.replay_events(&second).unwrap();
    for core in [&replay, &tail] {
        assert_eq!(core.to_state_json(), f.core.to_state_json());
        check_result(core, "1009.29", "0", "10", "0.41", "-0.3", None);
    }
    reconcile(&mut f, &confirmed, true);
    let suffix = f.core.drain_events();
    for core in [&mut replay, &mut tail] {
        core.replay_events(&suffix).unwrap();
        assert_eq!(core.to_state_json(), f.core.to_state_json());
        check_result(core, "1009.29", "0", "10", "0.41", "-0.3", Some("9.29"));
    }
    println!(
        "linear BTC position 2 -> 1 -> 0, USDT gross 10, fees 0.41, funding -0.3, settled net 9.29"
    );
}
