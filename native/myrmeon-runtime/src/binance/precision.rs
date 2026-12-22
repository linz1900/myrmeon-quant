use super::*;
use crate::instrument_precision::{check, quantity};

#[derive(Clone)]
struct Lot {
    step: u64,
    min: u64,
    max: u64,
}

fn field(row: Option<&Json>, name: &str) -> String {
    match row.and_then(|v| v.get(name)) {
        Some(value) => value.as_str().map(str::to_owned).unwrap_or_else(|| value.canonical_string()),
        None => "<missing>".into(),
    }
}

impl Lot {
    fn parse(row: Option<&Json>, kind: &str) -> Result<Self> {
        let read = |name| quantity(&format!("{kind}.{name}"), &field(row, name));
        let lot = Self { step: read("stepSize")?, min: read("minQty")?, max: read("maxQty")? };
        if lot.max != 0 && lot.min > lot.max {
            return Err(EconError::InvalidInput(format!("{kind}.minQty={} exceeds maxQty={}",
                field(row, "minQty"), field(row, "maxQty"))));
        }
        Ok(lot)
    }

    fn allows(&self, qty: Qty) -> bool {
        qty.raw() >= self.min && (self.max == 0 || qty.raw() <= self.max)
            && (self.step == 0 || qty.raw() % self.step == 0)
    }
}

#[derive(Clone)]
pub(super) struct Limits {
    tick: i64,
    min: i64,
    max: i64,
    lot: Lot,
    market: Option<Lot>,
}

impl Limits {
    pub(super) fn parse(row: &Json) -> Result<Self> {
        let filter = |name: &str| row.get("filters").and_then(Json::as_array)
            .and_then(|items| items.iter().find(|item| item.str_field("filterType") == Ok(name)));
        let prices = filter("PRICE_FILTER");
        let price = |name| check(&format!("PRICE_FILTER.{name}"), &field(prices, name));
        let tick = price("tickSize")?;
        let min = price("minPrice")?;
        let max = price("maxPrice")?;
        if max != 0 && min > max {
            return Err(EconError::InvalidInput(format!("PRICE_FILTER.minPrice={} exceeds maxPrice={}",
                field(prices, "minPrice"), field(prices, "maxPrice"))));
        }
        Ok(Self { tick, min, max, lot: Lot::parse(filter("LOT_SIZE"), "LOT_SIZE")?,
            market: filter("MARKET_LOT_SIZE").map(|lot| Lot::parse(Some(lot), "MARKET_LOT_SIZE")).transpose()? })
    }

    pub(super) fn validate(&self, order: &NativeOrder) -> Result<()> {
        let terms = &order.terms;
        let approved = &terms.approved;
        let prices = [terms.priced.then_some(order.price), approved.trigger_price, approved.activation_price];
        if prices.into_iter().flatten().any(|p| p.raw() < self.min || (self.max != 0 && p.raw() > self.max)
            || (self.tick != 0 && p.raw() % self.tick != 0)) {
            return Err(invalid("approved price outside exchange grid"));
        }
        if approved.iceberg_qty.is_some_and(|q| !self.lot.allows(q))
            || (approved.quote_order_qty.is_none() && !terms.close_position()
                && (!self.lot.allows(order.qty) || (!terms.limit_type && self.market.as_ref().is_some_and(|lot| !lot.allows(order.qty))))) {
            return Err(invalid("approved quantity outside exchange grid"));
        }
        Ok(())
    }
}

impl TradingRules {
    pub(super) fn update_precision(&mut self, row: &Json) {
        self.precision = Some(Limits::parse(row).map_err(|e| format!("{} {e}", self.grid.symbol)));
    }
}

pub(super) fn public_agent(client: &Client) -> Result<ureq::Agent> {
    Ok(ureq::Agent::new_with_config(ureq::config::Config::builder()
        .proxy(crate::exchange_network::http_proxy().map_err(|_| invalid("invalid exchange proxy"))?)
        .max_redirects(0).timeout_global(Some(client.http.timeout)).build()))
}

pub(super) fn endpoint(product: Product) -> (&'static str, crate::market_adapter::WireProtocol) {
    if product == Product::Spot {
        ("https://api.binance.com/api/v3/exchangeInfo", crate::market_adapter::WireProtocol::BinanceSpot)
    } else {
        ("https://fapi.binance.com/fapi/v1/exchangeInfo", crate::market_adapter::WireProtocol::BinanceUsdMPerp)
    }
}

pub(super) fn refresh(scope: &Scope, id: &InstrumentId, doc: &Json) -> Result<()> {
    let (base, Some(current)) = scope.extra.read().map_err(|_| invalid("symbol registry unavailable"))?
        .get(id).cloned().ok_or_else(|| invalid("missing Binance symbol"))? else { return Ok(()) };
    let mut next = (*current).clone();
    let row = doc.get("symbols").and_then(Json::as_array)
        .and_then(|items| items.iter().find(|row| row.str_field("symbol") == Ok(id.as_str())));
    if let Some(row) = row.filter(|row| row.str_field("baseAsset") == Ok(base.as_str())
        && row.str_field("quoteAsset") == Ok(scope.quote.as_str())
        && row.str_field("status") == Ok("TRADING")) {
        next.grid = crate::market_adapter::parse_symbol_rules(endpoint(scope.product).1, doc, id.as_str())?;
        next.update_precision(row);
    } else {
        next.precision = Some(Err(format!("{id} exchangeInfo.symbol=<missing or incompatible>: expected TRADING {base}/{}", scope.quote)));
    }
    if next.precision.as_ref().and_then(|v| v.as_ref().err()) != current.precision.as_ref().and_then(|v| v.as_ref().err()) {
        if let Some(Err(reason)) = &next.precision { eprintln!("{reason}"); }
    }
    scope.extra.write().map_err(|_| invalid("symbol registry unavailable"))?
        .insert(id.clone(), (base, Some(Arc::new(next))));
    Ok(())
}

pub(super) fn schedule(scheduler: &crate::reconciliation::Scheduler, client: &Arc<Client>) {
    let weak = Arc::downgrade(client);
    let mut first = true;
    scheduler.submit(true, move || {
        let interval = Duration::from_secs(60);
        if std::mem::take(&mut first) { return Some(interval); }
        let client = weak.upgrade()?;
        if client.stopping.load(Ordering::Acquire) { return None; }
        let Ok(agent) = public_agent(&client) else { return Some(interval) };
        let (url, _) = endpoint(client.scope.product);
        let symbols = client.scope.symbols().ok()?;
        if client.scope.product == Product::Spot {
            for id in symbols {
                if client.stopping.load(Ordering::Acquire) { return None; }
                let target = format!("{url}?symbol={}", utf8_percent_encode(id.as_str(), NON_ALPHANUMERIC));
                if let Ok(doc) = wire::public_document(&agent, &target) {
                    let _ = refresh(&client.scope, &id, &doc);
                }
            }
        } else if let Ok(doc) = wire::public_document(&agent, url) {
            for id in symbols { let _ = refresh(&client.scope, &id, &doc); }
        }
        Some(interval)
    });
}
