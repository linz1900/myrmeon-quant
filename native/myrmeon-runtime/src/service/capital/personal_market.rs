//! Account-owned execution data. No worker, lease, trading grant or order dispatch.
use super::*;

pub(super) struct Probe {
    key: Digest,
    request_id: String,
    rx: mpsc::Receiver<Result<()>>,
}

// Use the exact signer arithmetic before requesting any external observations.
fn check_claim_amount(order: &Json, row: &Json, fee: Bps) -> Result<()> {
    use crate::polymarket::amounts::{wire_amounts, OrderTarget};
    use myrmeon_core::{event::BuyBudget, ids::Side};
    let side = Side::parse(order.str_field("side")?)?;
    let quantity = order.str_field("quantity")?;
    let target = match order.str_field("quantity_kind")? {
        "SHARES" => OrderTarget::Shares(side, Qty::parse(quantity)?),
        "TOTAL_PUSD" if side == Side::Buy => {
            OrderTarget::BuyCollateral(BuyBudget::fund(Cash::parse(quantity)?, fee)?.max_principal)
        }
        _ => return Err(invalid("INVALID_CLAIM_UNIT")),
    };
    wire_amounts(
        target,
        Price::parse(order.str_field("price")?)?,
        Price::parse(row.str_field("tick_size")?)?,
    )?;
    Ok(())
}

fn binding(rt: &Runtime, id: &InstrumentId, spec: &Json) -> Result<Json> {
    let c = &rt.config;
    let fee = Bps::new(spec.int_field("fee_upper_bps")?)?;
    if c.product != Product::PredictionClaim && fee.0 > c.fee_bps.0 {
        return Err(invalid("MARKET_FEE_EXCEEDS_ACCOUNT_POLICY"));
    }
    match c.product {
        Product::PredictionClaim => {
            spec.config_fields(
                "market_spec",
                &["market", "asset_id", "tick_size", "fee_upper_bps"],
            )?;
            let tick = Price::parse(spec.str_field("tick_size")?)?;
            if !tick.is_positive() || tick.raw() >= 100_000_000 {
                return Err(invalid("INVALID_PRICE_GRID"));
            }
            let token = spec.str_field("asset_id")?;
            let market = spec
                .get("market")
                .ok_or_else(|| invalid("MISSING_MARKET"))?;
            if !crate::polymarket::market_outcomes(market)?
                .iter()
                .any(|a| a.instrument == *id && a.asset_id == token)
            {
                return Err(invalid("OUTCOME_BINDING_MISMATCH"));
            }
            Ok(spec.clone())
        }
        Product::Spot | Product::Perpetual => {
            spec.config_fields("market_spec", &["base", "quote", "fee_upper_bps"])?;
            if c.binance.is_none()
                || spec.str_field("quote")? != c.quote
                || c.fee_bps != fee
                || c.perp_hedge_mode
            {
                return Err(invalid("BINANCE_ACCOUNT_TERMS_MISMATCH"));
            }
            let base = AssetId::new(spec.str_field("base")?)?;
            myrmeon_core::core::validate_instrument_assets(
                "binance",
                c.product,
                id.as_str(),
                base.as_str(),
                &c.quote,
            )?;
            Ok(spec
                .clone()
                .set("owner", Json::str("desk-tickets"))
                .set("primary_owner", Json::str("desk-tickets")))
        }
    }
}

// The existing venue has one staging slot. Keep it serialized, including
// when the initiating request was withdrawn while the venue was responding.
fn verified(
    rt: &mut Runtime,
    id: &InstrumentId,
    row: &Json,
    key: Digest,
    request_id: &str,
) -> Result<bool> {
    // A different waiting request cannot consume the completed proof.
    if let Some(probe) = rt
        .capital_owner
        .as_ref()
        .and_then(|o| o.market_probe.as_ref())
    {
        if probe.key != key
            && rt
                .core()
                .personal_request(&probe.request_id)
                .is_some_and(|v| v.str_field("request") == Ok("WAITING"))
        {
            return Ok(false);
        }
    }
    let owner = rt
        .capital_owner
        .as_mut()
        .ok_or_else(|| invalid("NO_BOOK_OWNER"))?;
    if let Some(probe) = &owner.market_probe {
        let result = match probe.rx.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return Ok(false),
            Err(mpsc::TryRecvError::Disconnected) => Err(invalid("MARKET_CHECK_INTERRUPTED")),
            Ok(outcome) => outcome,
        };
        let matches = probe.key == key;
        owner.market_probe = None;
        if matches {
            return result.map(|_| true);
        }
    }
    let config = rt.config.clone();
    let binance = owner.binance.clone();
    #[cfg(feature = "polymarket-native")]
    let pm = owner.ticket_transport.clone();
    let id = id.clone();
    let row = row.clone();
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("market-check".into())
        .spawn(move || {
            let verify = || -> Result<()> {
                if config.product == Product::PredictionClaim {
                    #[cfg(feature = "polymarket-native")]
                    return pm
                        .ok_or_else(|| invalid("TICKET_TRANSPORT_REQUIRED"))?
                        .verify_ticket_market(&id, &row);
                    #[cfg(not(feature = "polymarket-native"))]
                    return Err(invalid("POLYMARKET_NATIVE_REQUIRED"));
                }
                binance
                    .ok_or_else(|| invalid("BINANCE_OWNER_REQUIRED"))?
                    .stage_symbol(&config, &id, row.str_field("base")?)
            };
            let _ = tx.send(verify());
        })
        .map_err(|_| invalid("MARKET_CHECK_UNAVAILABLE"))?;
    owner.market_probe = Some(Probe {
        key,
        request_id: request_id.to_owned(),
        rx,
    });
    Ok(false)
}

pub(in crate::service) fn subscribed(rt: &Runtime, id: &InstrumentId) -> bool {
    rt.capital_owner.as_ref().is_some_and(|owner| {
        owner.symbol_readers.get(id.as_str())
            .is_some_and(|stopped| !stopped.load(std::sync::atomic::Ordering::Acquire))
    })
}

pub(super) fn subscribe(rt: &mut Runtime, id: &InstrumentId, row: &Json, key: Digest) -> Result<()> {
    if rt.config.mode != Mode::Live || subscribed(rt, id) {
        return Ok(());
    }
    #[cfg(feature = "polymarket-native")]
    if rt.config.product == Product::PredictionClaim {
        return subscribe_claim_book(rt, id, row, key);
    }
    let _ = row;
    subscribe_symbol_book(rt, id.as_str(), key)
}

/// A market review grants no permission to create an order. Reuse the
/// normal route and account checks, without starting a probe during preview.
pub(in crate::service) fn review(rt: &Runtime, terms: &Json) -> Result<Option<Digest>> {
    let order = terms.get("order").ok_or_else(|| invalid("MISSING_ORDER"))?;
    let id = InstrumentId::new(order.str_field("instrument")?)?;
    let prior = rt.core().personal_markets().get(&id);
    if terms.str_field("wait_policy")? != "NO_WAIT"
        || (prior.is_none() && rt.core().instrument_base(&id).is_some())
        || rt.config.product == Product::Perpetual
        || !super::super::protection::watching(&rt.config)?
        || rt.core().personal_terms(terms.str_field("request_id")?).is_some()
    {
        return Ok(None);
    }
    let Some(spec) = order.get("market_spec") else { return Ok(None) };
    let row = binding(rt, &id, spec)?;
    if prior.is_some_and(|original| original != &row) {
        return Err(invalid("MARKET_BINDING_CHANGED"));
    }
    ticket_source(&rt.config, id.as_str())?;
    Ok(Some(Digest::of_json(&Json::array(vec![
        Json::str("myrmeon-prepare-market/1"), Json::str(&rt.config.timeline),
        Json::str(rt.config.mode.as_str()), terms.clone(), row,
    ]))))
}

/// Only called for requests whose identity, account and authority were checked.
/// A newly registered symbol always waits for a fresh account observation.
pub(in crate::service) fn prepare(
    rt: &mut Runtime,
    request: &Json,
    book: &StrategyId,
    logical: &LogicalTime,
    mono: &MonoTime,
) -> Result<bool> {
    let c = &rt.config;
    let order = request
        .get("order")
        .ok_or_else(|| invalid("MISSING_ORDER"))?;
    if !c.manual_orders_authorized()
        || book.as_str() != "desk-tickets"
        || order.str_field("venue")? != c.venue_name
        || order.str_field("product")? != c.product.as_str()
    {
        return Err(invalid("PERSONAL_MARKET_SCOPE_MISMATCH"));
    }
    let id = InstrumentId::new(order.str_field("instrument")?)?;
    let spec = order
        .get("market_spec")
        .map(|m| binding(rt, &id, m))
        .transpose()?;
    let prior = rt.core().personal_markets().get(&id);
    let cap = Bps::new(order.int_field("fee_upper_bps")?)?;
    if prior.is_none() && rt.core().instrument_base(&id).is_some() {
        if cap.0 < c.fee_bps.0 {
            return Err(invalid("ORDER_FEE_LIMIT"));
        }
        if let Some(row) = spec {
            if c.product == Product::PredictionClaim {
                check_claim_amount(order, &row, c.fee_bps)?;
                let claims = c
                    .polymarket
                    .as_ref()
                    .and_then(|p| p.get("claims"))
                    .and_then(Json::as_array)
                    .ok_or_else(|| invalid("MISSING_CLAIM_TERMS"))?;
                if !claims.iter().any(|claim| {
                    ["market", "asset_id", "tick_size", "fee_upper_bps"]
                        .iter()
                        .all(|k| claim.get(k) == row.get(k))
                }) {
                    return Err(invalid("OUTCOME_BINDING_MISMATCH"));
                }
            } else if rt.core().instrument_base(&id) != Some(&AssetId::new(row.str_field("base")?)?)
            {
                return Err(invalid("BASE_ASSET_MISMATCH"));
            }
        }
        return Ok(true);
    }
    let row = spec
        .or_else(|| prior.cloned())
        .ok_or_else(|| invalid("MARKET_SPEC_REQUIRED"))?;
    if row.int_field("fee_upper_bps")? > cap.0 {
        return Err(invalid("ORDER_FEE_LIMIT"));
    }
    if c.product == Product::PredictionClaim {
        check_claim_amount(order, &row, Bps::new(row.int_field("fee_upper_bps")?)?)?;
    }
    let key = Digest::of_json(&Json::array(vec![Json::str(id.as_str()), row.clone()]));
    if let Some(old) = prior {
        if old != &row {
            return Err(invalid("MARKET_BINDING_CHANGED"));
        }
        if !c.spot_instruments.contains_key(id.as_str()) {
            return Err(invalid("MARKET_PUBLICATION_INCOMPLETE"));
        }
        subscribe(rt, &id, &row, key)?;
        return Ok(true);
    }
    let source = ticket_source(c, id.as_str())?;
    if !super::super::protection::watching(c)? {
        return Err(invalid("ACCOUNT_WATCH_REQUIRED"));
    }
    if !verified(rt, &id, &row, key, request.str_field("request_id")?)? {
        return Ok(false);
    }
    rt.core_mut()
        .register_personal_market(&id, &row, logical, mono)?;
    super::super::protection::registered_pair(rt);
    let owner = rt
        .capital_owner
        .as_ref()
        .ok_or_else(|| invalid("NO_BOOK_OWNER"))?;
    if rt.config.product == Product::PredictionClaim {
        #[cfg(feature = "polymarket-native")]
        {
            owner
                .ticket_transport
                .as_ref()
                .ok_or_else(|| invalid("TICKET_TRANSPORT_REQUIRED"))?
                .install_ticket_market(&id, &row)?;
            expose_ticket_market(rt, &id)?;
        }
        #[cfg(not(feature = "polymarket-native"))]
        return Err(invalid("POLYMARKET_NATIVE_REQUIRED"));
    } else {
        owner
            .binance
            .as_ref()
            .ok_or_else(|| invalid("BINANCE_OWNER_REQUIRED"))?
            .publish_symbol(&id)?;
        add_binance_route(&mut rt.config, &id, &row)?;
        rt.authorized_sources.push(source);
    }
    super::super::protection::loss::published(rt, &id)?;
    subscribe(rt, &id, &row, key)?;
    Ok(false)
}

pub(in crate::service) fn quote(
    rt: &Runtime,
    id: &InstrumentId,
) -> Result<(
    Price,
    BTreeMap<InstrumentId, MarketCut>,
    Option<MarketTicket>,
)> {

    let (session, until) = rt.execution_book_sources.get(id).ok_or_else(||invalid("EXECUTION_BOOK_SOURCE_PENDING"))?;
    let reader = rt
        .sessions
        .get(session)
        .filter(|s| s.role == PeerRole::Reader)
        .ok_or_else(||invalid("EXECUTION_BOOK_SESSION_PENDING"))?;
    #[cfg(feature = "interval")]
    if reader.reader_closed.load(Ordering::Acquire) {
        return Err(invalid("EXECUTION_BOOK_CLOSED"));
    }
    let _ = reader;
    let cut = rt.execution_books.get(id).ok_or_else(||invalid("EXECUTION_BOOK_CUT_PENDING"))?;
    let now = rt.authority.now().ticks_ns;
    if Instant::now() >= *until
        || rt.risk_time(&cut.cut_ref, now).is_none()
        || rt.max_book_age_ns.is_some_and(|limit| {
            crate::lag_sample::book_deadline(
                rt.start_mono,
                rt.start_wall,
                now,
                cut.cut_ref.received_at_ns,
                limit,
                i64::MAX,
            )
            .is_none()
        })
    {
        return Err(invalid("EXECUTION_BOOK_STALE"));
    }
    if !matches!((cut.bids.first(),cut.asks.first()),(Some(b),Some(a)) if b.price.is_positive() && b.price<a.price)
    {
        return Err(invalid("EXECUTION_BOOK_INCOMPLETE"));
    }
    let key = protocol::execution_price_ref(cut, rt.config.product);
    let basis = rt
        .execution_prices
        .get(&key)
        .filter(|p| p.instrument == *id && p.cut == cut.cut_ref && p.price.is_positive())
        .ok_or_else(||invalid("EXECUTION_BOOK_BASIS_PENDING"))?;
    Ok((
        basis.price,
        BTreeMap::from([(id.clone(), cut.clone())]),
        basis.market.clone(),
    ))
}
