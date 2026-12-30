//! The first quote charge is an economic change. Only the pending t3
//! execution in the two-owner fixture can supply its identity.
use super::*;
use myrmeon_core::event::SpotFeePolicy;
use myrmeon_core::ids::NativeFillKey;

pub(super) const ROWS: &str = "paper_first_fees";

fn native_key(core: &EconomicCore, trade: &str) -> Digest {
    let scope = &core.config().descriptor;
    NativeFillKey {
        venue: scope.venue.clone(),
        account: scope.account.clone(),
        instrument: scope.instrument.clone(),
        native_trade_id: trade.into(),
    }
    .digest()
}

// Verify actual order and lot attribution on both sides of the debit.
// t3's immutable fee stays zero even after its lot acquires a fee basis.
fn books(core: &EconomicCore, pending: bool) -> Option<()> {
    let config = core.config();
    let scope = &config.descriptor;
    if scope.mode != Mode::Paper
        || scope.product != Product::Spot
        || scope.spot_fees != SpotFeePolicy::Quote
        || config.fee_bps.raw() != 10
        || scope.instrument.as_str() != "BTCUSDT"
        || config.base.as_str() != "BTC"
        || config.quote.as_str() != "USDT"
        || core.orders().count() != 3
        || core.archived_order_count() != 0
        || core.external_order_obligations().len() != 0
        || core.ledger().strategies().count() != 2
        || core.has_unresolved_settlement() != pending
    {
        return None;
    }
    for (owner, free, lots) in [
        ("example-paper", "198.899", 3),
        ("second-paper", "98.899", 1),
    ] {
        let id = StrategyId::new(owner).ok()?;
        let book = core.ledger().strategy(&id)?;
        let held = pending && owner == "example-paper";
        if core.paper_quote_fee_pending(&id) != held
            || core.settlement_blocked(&id) != held
            || book.lots.len() != lots
            || !book.non_quote_fees.is_empty()
            || book.fees_paid != Cash::parse(if held { "0.0808" } else { "0.101" }).ok()?
            || book.lot_cost(&config.base).ok()? != Cash::parse("101").ok()?
        {
            return None;
        }
        for (asset, amount, reserved) in [
            (&config.base, "1", "0"),
            (&config.quote, free, if held { "0.0202" } else { "0" }),
        ] {
            let balance = book.assets.balance(asset);
            if balance.free != Cash::parse(amount).ok()?
                || balance.reserved != Cash::parse(reserved).ok()?
                || !balance.settlement_due.is_zero()
                || !core.ledger().unallocated(asset).is_zero()
                || !core.ledger().suspense(asset).is_zero()
            {
                return None;
            }
        }
    }
    for (n, owner, qty, gross, fee, total) in [
        (1, "second-paper", "1", "101", "0.101", "0.101"),
        (2, "example-paper", "0.2", "20.2", "0.0202", "0.0404"),
        (3, "example-paper", "0.2", "20.2", "0", "0.0404"),
        (4, "example-paper", "0.6", "60.6", "0.0606", "0.0606"),
    ] {
        let trade = format!("{}t{n}", scope.venue.as_str());
        let (_, order) = core.orders().find(|(_, o)| o.has_fill(&trade).is_some())?;
        let fill = order.has_fill(&trade)?;
        let held = pending && matches!(n, 2 | 3);
        let key = native_key(core, &trade);
        let book = core.ledger().strategy(&order.strategy)?;
        let lot = book.lots.iter().find(|l| l.fill_ref == Some(key))?;
        if order.side != Side::Buy
            || order.strategy.as_str() != owner
            || order.state != OrderState::Filled
            || order.instrument != scope.instrument
            || order.venue != scope.venue
            || order.venue_order_id.as_ref() != Some(&fill.venue_order_id)
            || order.fees != Cash::parse(if held { "0.0202" } else { total }).ok()?
            || core.order_obligation_open(order) != held
            || fill.at_ns <= 0
            || fill.price != Price::parse("101").ok()?
            || fill.qty != Cash::parse(qty).ok()?
            || fill.gross_quote != Some(Cash::parse(gross).ok()?)
            || fill.fee_asset != config.quote
            || fill.fee != Cash::parse(fee).ok()?
            || lot.asset != config.base
            || lot.qty != fill.qty
            || Some(lot.cost) != fill.gross_quote
            || lot.open_entry_fee().ok()?
                != Cash::parse(if n == 3 && !pending { "0.0202" } else { fee }).ok()?
        {
            return None;
        }
    }
    Some(())
}

pub(super) fn fact(core: &EconomicCore, one: &DurableEpoch, pending: bool) -> Option<Json> {
    books(core, pending)?;
    let event = one.events.get(one.events.len().checked_sub(4)?)?;
    let order = core.order(&event.order_ref?)?;
    let scope = &core.config().descriptor;
    let trade = format!("{}t3", scope.venue.as_str());
    let fill = order.has_fill(&trade)?;
    let key = native_key(core, &trade);
    let report = VenueReport::from_json(event.payload.get("report")?).ok()?;
    let anchor = Json::object()
        .set("schema", Json::str("myrmeon-paper-quote-hold/1"))
        .set("venue", Json::str(scope.venue.as_str()))
        .set("account", Json::str(scope.account.as_str()))
        .set("instrument", Json::str(scope.instrument.as_str()))
        .set("client_order_id", Json::str(order.client_order_id.as_str()))
        .set("venue_order_id", Json::str(&fill.venue_order_id))
        .set("native_trade_id", Json::str(trade))
        .set("fill_ref", Json::str(key.hex()))
        .set("report_digest", Json::str(fill.source_report_digest.hex()))
        .set(
            "fill_sequence",
            Json::int(i64::try_from(event.sequence).ok()?),
        )
        .set("logical_order_id", Json::str(order.id.hex()))
        .set("strategy", Json::str("example-paper"))
        .set("asset", Json::str("USDT"))
        .set("reserved", Json::str("0.0202"));
    if event.fill_ref != Some(key)
        || event.event_type != DomainEventType::FillApplied
        || event.payload.get("pending_quote_fee_v1")? != &anchor
        || report.report_digest() != fill.source_report_digest
        || report.time.ticks_ns != fill.at_ns
    {
        return None;
    }
    Some(
        Json::object()
            .set("schema", Json::str("myrmeon-paper-first-quote-fee/1"))
            .set("hold", anchor)
            .set("fact_id", Json::str("first-fee-t3"))
            .set("fee", Json::str("0.0202"))
            .set("at_ns", Json::int(fill.at_ns)),
    )
}

pub(super) fn statement_matches(
    core: &EconomicCore,
    statement: &Json,
    fact: &Json,
    previous: i64,
) -> bool {
    let Ok(cut) = statement.int_field("cutoff_ns") else {
        return false;
    };
    let scope = &core.config().descriptor;
    let balance = |asset: &str, cash: &str| {
        Json::object()
            .set("asset", Json::str(asset))
            .set("free", Json::str(cash))
            .set("locked", Json::str("0"))
    };
    let coverage = Json::object()
        .set("complete", Json::Bool(true))
        .set("from_ns", Json::int(0))
        .set("through_ns", Json::int(cut));
    let expected = Json::object()
        .set("schema", Json::str("myrmeon-account-witness/1"))
        .set("risk_domain", Json::str(scope.risk_domain.as_str()))
        .set("venue", Json::str(scope.venue.as_str()))
        .set("account", Json::str(scope.account.as_str()))
        .set("product", Json::str("SPOT"))
        .set("cutoff_ns", Json::int(cut))
        .set("coverage", coverage)
        .set(
            "balances",
            Json::array(vec![balance("BTC", "2"), balance("USDT", "297.798")]),
        )
        .set("positions", Json::array(vec![]))
        .set("settlements", Json::array(vec![]))
        .set(ROWS, Json::array(vec![fact.clone(), fact.clone()]));
    cut > previous
        && core
            .orders()
            .flat_map(|(_, o)| &o.fills)
            .all(|f| f.at_ns <= cut)
        && statement == &expected
}

// Regenerate the actual outbox on an isolated copy, then consume the
// serialized events independently through the durable replay reader.
#[cfg(feature = "paper-fee-fixtures")]
pub(super) fn reconcile(
    image: &mut EconomicCore,
    statement: &Json,
    fact: &Json,
    epoch: u64,
    events: &[DomainEvent],
) -> Option<()> {
    let (account, count) = match (epoch, events) {
        (2, [charge, account])
            if charge.payload.str_field("disposition") == Ok("PAPER_QUOTE_FEE_REPORTED_V1")
                && charge.payload.get("fact") == Some(fact)
                && charge.payload.str_field("consumed") == Ok("0.0202")
                && charge.payload.str_field("released") == Ok("0") =>
        {
            (account, 1)
        }
        (3 | 4, [account]) => (account, 0),
        _ => return None,
    };
    if account.payload.str_field("disposition") != Ok("ACCOUNT_DIFFERENCES")
        || account.payload.get("witness") != Some(statement)
        || account.payload.get("differences") != Some(&Json::array(vec![]))
    {
        return None;
    }
    let page = Json::object()
        .set("schema", Json::str("myrmeon-paper-first-fees/1"))
        .set("statement", statement.clone())
        .set("fees", statement.get(ROWS)?.clone());
    let before = ledger(image);
    let replay = image.clone().replay_owned_batch(events).ok()?;
    image.set_stream_epoch(epoch);
    if image
        .reconcile_paper_first_fees(&page, &account.logical_time, &account.mono_time)
        .ok()?
        != count
        || image.drain_events() != events
        || image.semantic_digest() != replay.semantic_digest()
        || (ledger(image) == before) != (epoch >= 3)
    {
        return None;
    }
    books(image, false)
}

#[cfg(not(feature = "paper-fee-fixtures"))]
pub(super) fn reconcile(
    _: &mut EconomicCore,
    _: &Json,
    _: &Json,
    _: u64,
    _: &[DomainEvent],
) -> Option<()> {
    None
}
