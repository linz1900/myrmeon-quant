//! A bounded statement for controlled standalone Spot LIMIT GTC orders.
//! Each symbol has two flat arrays in strictly increasing native ID order.
use super::*;

type Index<'a> = BTreeMap<(&'a str, i64), &'a Json>;

impl SpotInventoryScan {
    #[cfg(any(test, feature = "client-range-fixtures"))]
    pub fn controlled_statement(&self, symbols: Json) -> Result<Json> {
        Ok(Json::object()
            .set("schema", Json::str("myrmeon-spot-statement/1"))
            .set("scope", self.scope())
            .set("from_id", Json::int(0))
            .set("through_ms", Json::int(self.cut()?))
            .set("symbols", symbols))
    }
}

fn symbols(doc: &Json) -> Result<&BTreeMap<String, Json>> {
    field(doc, "symbols")?.as_object().ok_or_else(invalid)
}

fn unchanged(old: &Json, new: &Json, through: i64) -> Result<()> {
    for k in [
        "symbol",
        "orderId",
        "clientOrderId",
        "origClientOrderId",
        "time",
        "price",
        "side",
        "origQty",
    ] {
        if old.get(k) != new.get(k) {
            return Err(invalid());
        }
    }
    if new.int_field("updateTime")? < old.int_field("updateTime")?
        || amount(new, "executedQty")? < amount(old, "executedQty")?
        || old != new
            && (!matches!(old.str_field("status")?, "NEW" | "PARTIALLY_FILLED")
                || new.int_field("updateTime")? <= through)
    {
        return Err(invalid());
    }
    Ok(())
}

fn sequence<'a>(
    rows: &'a [Json],
    symbol: &str,
    id: &str,
    first: i64,
) -> Result<BTreeMap<i64, &'a Json>> {
    let mut index = BTreeMap::new();
    let mut next = first;
    for row in rows {
        let n = row.int_field(id)?;
        if row.str_field("symbol")? != symbol || n < next {
            return Err(invalid());
        }
        next = n.checked_add(1).ok_or_else(invalid)?;
        index.insert(n, row);
    }
    Ok(index)
}

impl EconomicCore {
    pub(super) fn verify_statement<'a>(
        &self,
        doc: &'a Json,
        scope: &Json,
        projection: Option<&Json>,
        prior: Option<&Json>,
    ) -> Result<Index<'a>> {
        let cut = doc.int_field("through_ms")?;
        let listings = symbols(doc)?;
        if doc.str_field("schema")? != "myrmeon-spot-statement/1"
            || field(doc, "scope")? != scope
            || cut <= 0
            || doc.int_field("from_id")? != 0
            || listings.len() != self.additional_spot_bases.len() + 1
        {
            return Err(invalid());
        }
        let previous = prior.map(|p| checked(field(p, "history")?)).transpose()?;
        let mut opens = BTreeMap::new();
        let mut carried = BTreeMap::new();
        if let Some(view) = projection {
            for row in array(view, "external_orders")? {
                let raw = field(row, "raw")?;
                let seen = row.int_field("observed_at_ms")?;
                let key = (raw.str_field("symbol")?, raw.int_field("orderId")?);
                if row.str_field("execution_state")? != "OPEN"
                    || row.get("unresolved_evidence").is_some()
                    || !(1..=cut).contains(&seen)
                {
                    return Err(invalid());
                }
                if seen < cut {
                    if carried.insert(key, (raw, seen, Cash::ZERO)).is_some() {
                        return Err(invalid());
                    }
                } else if opens.insert(key, raw).is_some() {
                    return Err(invalid());
                }
            }
        }
        let mut index = Index::new();
        let mut count = 0;
        for (symbol, listing) in listings {
            let instrument = InstrumentId::new(symbol)?;
            let base = self.instrument_base(&instrument).ok_or_else(invalid)?;
            let orders = array(listing, "allOrders")?;
            let fills = array(listing, "myTrades")?;
            count += orders.len() + fills.len();
            if count > MAX_ROWS {
                return Err(invalid());
            }
            let orders = sequence(orders, symbol, "orderId", 1)?;
            let trades = sequence(fills, symbol, "id", 0)?;
            if let Some(before) = previous {
                let prior = symbols(before)?.get(symbol).ok_or_else(invalid)?;
                let through = before.int_field("through_ms")?;
                let old_orders = sequence(array(prior, "allOrders")?, symbol, "orderId", 1)?;
                let old_fills = sequence(array(prior, "myTrades")?, symbol, "id", 0)?;
                // Coverage is inclusive. Never silently backfill a closed interval.
                for (now, old) in [(&orders, &old_orders), (&trades, &old_fills)] {
                    for (id, row) in now {
                        if !old.contains_key(id) && row.int_field("time")? <= through {
                            return Err(invalid());
                        }
                    }
                }
                for (id, old) in old_orders {
                    unchanged(old, orders.get(&id).ok_or_else(invalid)?, through)?;
                }
                for (id, old) in old_fills {
                    let now = *trades.get(&id).ok_or_else(invalid)?;
                    // A final zero is final. Only the fixture's explicit pending
                    // marker allows a single change, without rewriting the fill.
                    if old != now
                        && (old.bool_field("commissionPending") != Ok(true)
                            || old
                                .clone()
                                .set("commissionPending", Json::Bool(false))
                                .set("commission", field(now, "commission")?.clone())
                                != *now)
                    {
                        return Err(invalid());
                    }
                }
            }
            let mut totals = BTreeMap::new();
            for t in trades.values() {
                t.config_fields(
                    "controlled Spot execution",
                    &[
                        "symbol",
                        "id",
                        "orderId",
                        "qty",
                        "quoteQty",
                        "commission",
                        "commissionAsset",
                        "commissionPending",
                        "price",
                        "isBuyer",
                        "time",
                    ],
                )?;
                let id = t.int_field("orderId")?;
                let row = orders.get(&id).ok_or_else(invalid)?;
                let buy = row.str_field("side")? == "BUY";
                let limit = Price::parse(row.str_field("price")?)?;
                let price = Price::parse(t.str_field("price")?)?;
                let qty = Qty::parse(t.str_field("qty")?)?;
                let gross = amount(t, "quoteQty")?;
                let fee = amount(t, "commission")?;
                if t.get("commissionPending").is_some()
                    && t.bool_field("commissionPending")?
                    && !fee.is_zero()
                {
                    return Err(invalid());
                }
                if !price.is_positive()
                    || !qty.is_positive()
                    || !gross.is_positive()
                    || t.bool_field("isBuyer")? != buy
                    || buy && price > limit
                    || !buy && price < limit
                    || t.str_field("commissionAsset")? != self.config.quote.as_str()
                    || price.mul_qty_floor(qty)? != gross
                    || price.mul_qty_ceil(qty)? != gross
                    || !(row.int_field("time")?..=row.int_field("updateTime")?)
                        .contains(&t.int_field("time")?)
                {
                    return Err(invalid());
                }
                let (q, g) = totals.entry(id).or_insert((Cash::ZERO, Cash::ZERO));
                *q = q.checked_add(Cash::from(qty))?;
                *g = g.checked_add(gross)?;
                if let Some((old, seen, prefix)) = carried.get_mut(&(symbol.as_str(), id)) {
                    if t.int_field("time")? <= *seen {
                        if t.int_field("time")? > old.int_field("updateTime")? {
                            return Err(invalid());
                        }
                        *prefix = prefix.checked_add(Cash::from(qty))?;
                    }
                }
            }
            for (id, row) in orders {
                let first = row.int_field("time")?;
                let updated = row.int_field("updateTime")?;
                let qty = amount(row, "origQty")?;
                let (filled, gross) = totals.remove(&id).unwrap_or((Cash::ZERO, Cash::ZERO));
                let status = row.str_field("status")?;
                if first <= 0
                    || !(first..=cut).contains(&updated)
                    || !qty.is_positive()
                    || !Price::parse(row.str_field("price")?)?.is_positive()
                    || !matches!(row.str_field("side")?, "BUY" | "SELL")
                    || row.str_field("type")? != "LIMIT"
                    || row.str_field("timeInForce")? != "GTC"
                    || row.int_field("orderListId")? != -1
                    || amount(row, "executedQty")? != filled
                    || amount(row, "cummulativeQuoteQty")? != gross
                    || !match status {
                        "NEW" => filled.is_zero(),
                        "PARTIALLY_FILLED" => filled.is_positive() && filled < qty,
                        "FILLED" => filled == qty,
                        "CANCELED" | "EXPIRED" => filled < qty,
                        _ => false,
                    }
                {
                    return Err(invalid());
                }
                let key = (symbol.as_str(), id);
                let mut raw = row.as_object().ok_or_else(invalid)?.clone();
                raw.remove("time");
                raw.remove("cummulativeQuoteQty");
                let raw = Json::Object(raw);
                if matches!(status, "NEW" | "PARTIALLY_FILLED") {
                    known_order(
                        &raw,
                        &native_key(scope, &raw)?,
                        base,
                        &self.config.quote,
                        &self.config.descriptor.spot_fees,
                        self.config.fee_bps,
                        cut,
                    )?;
                    if projection.is_some() && opens.remove(&key) != Some(&raw) {
                        return Err(invalid());
                    }
                } else {
                    // The last observed open row remains a quarantined hold.
                    // Only a later terminal for the same terms can account for
                    // its absence. Match all executions through the open cut,
                    // even when no historical statement survived that cut.
                    if let Some((old, seen, prefix)) = carried.remove(&key) {
                        if first > old.int_field("updateTime")?
                            || updated <= seen
                            || prefix != amount(old, "executedQty")?
                        {
                            return Err(invalid());
                        }
                        let prior = old.clone().set("time", Json::int(first));
                        unchanged(&prior, row, seen)?;
                    }
                    raw.config_fields(
                        "terminal controlled Spot order",
                        &[
                            "symbol",
                            "clientOrderId",
                            "origClientOrderId",
                            "orderId",
                            "price",
                            "origQty",
                            "executedQty",
                            "side",
                            "status",
                            "timeInForce",
                            "type",
                            "orderListId",
                            "updateTime",
                        ],
                    )?;
                }
                index.insert(key, row);
            }
        }
        if !opens.is_empty() || !carried.is_empty() {
            return Err(invalid());
        }
        Ok(index)
    }
}
