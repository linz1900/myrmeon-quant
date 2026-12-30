//! Preserve open-order cumulative quantities until a full statement covers
//! them. A later refresh must not move earlier executions across a seen cut.
use super::*;

const CUTS: &str = "unverified_open_prefixes";

fn advance(rows: &mut Vec<Json>, seen: i64, update: i64, qty: Cash) -> Result<()> {
    if update <= 0 || seen < update {
        return Err(invalid());
    }
    if let Some(last) = rows.last_mut() {
        let previous = amount(last, "qty")?;
        if seen < last.int_field("seen")? || update < last.int_field("update")? || qty < previous {
            return Err(invalid());
        }
        if qty == previous {
            // Earliest known update bounds execution time. The latest
            // observation extends the interval with no further fills.
            *last = last.clone().set("seen", Json::int(seen));
            return Ok(());
        }
        if update <= last.int_field("seen")? {
            return Err(invalid());
        }
    }
    rows.push(
        Json::object()
            .set("seen", Json::int(seen))
            .set("update", Json::int(update))
            .set("qty", money(qty)),
    );
    Ok(())
}

fn check_history(history: &Json, mut cuts: BTreeMap<String, Json>) -> Result<()> {
    let scope = field(history, "scope")?;
    for listing in field(history, "symbols")?
        .as_object()
        .ok_or_else(invalid)?
        .values()
    {
        let mut tape = BTreeMap::<i64, Vec<(i64, Cash)>>::new();
        for trade in array(listing, "myTrades")? {
            tape.entry(trade.int_field("orderId")?)
                .or_default()
                .push((trade.int_field("time")?, amount(trade, "qty")?));
        }
        for order in array(listing, "allOrders")? {
            let id = Digest::of_json(&native_key(scope, order)?).hex();
            let Some(observations) = cuts.remove(&id) else {
                continue;
            };
            let mut trades = tape
                .remove(&order.int_field("orderId")?)
                .unwrap_or_default();
            trades.sort_by_key(|(at, _)| *at);
            let mut iter = trades.into_iter().peekable();
            let mut total = Cash::ZERO;
            for boundary in observations.as_array().ok_or_else(invalid)? {
                let seen = boundary.int_field("seen")?;
                let update = boundary.int_field("update")?;
                if order.int_field("time")? > update || order.int_field("updateTime")? < update {
                    return Err(invalid());
                }
                while let Some((at, qty)) = iter.next_if(|(at, _)| *at <= seen) {
                    if at > update {
                        return Err(invalid());
                    }
                    total = total.checked_add(qty)?;
                }
                if total != amount(boundary, "qty")? {
                    return Err(invalid());
                }
            }
        }
    }
    if !cuts.is_empty() {
        return Err(invalid());
    }
    Ok(())
}

pub(in super::super) fn bind(
    core: &EconomicCore,
    payload: Json,
    projection: &Json,
    event: Option<&DomainEvent>,
) -> Result<Json> {
    let previous = core.account_observations.spot_inventory.as_deref();
    let saved = event.is_some_and(|e| e.sequence <= core.seq);
    let last = if saved {
        event
    } else {
        previous.map(|i| &i.event)
    };
    let stored = last.and_then(|e| e.payload.get(CUTS));
    // Legacy images did not preserve superseded cuts. Keep their bytes
    // replayable and seed the last surviving open quantities on upgrade.
    if stored.is_none() && event.is_some_and(|e| e.payload.get(CUTS).is_none()) {
        return Ok(payload);
    }
    let mut cuts = BTreeMap::new();
    if let Some(doc) = stored {
        for (id, values) in doc.as_object().ok_or_else(invalid)? {
            let mut rows = Vec::new();
            for v in values.as_array().ok_or_else(invalid)? {
                advance(
                    &mut rows,
                    v.int_field("seen")?,
                    v.int_field("update")?,
                    amount(v, "qty")?,
                )?;
            }
            if rows.is_empty() || values != &Json::array(rows) {
                return Err(invalid());
            }
            cuts.insert(id.clone(), values.clone());
        }
    }
    let mut add = |view: &Json| -> Result<()> {
        for row in array(view, "external_orders")? {
            if row.str_field("execution_state")? != "OPEN" {
                continue;
            }
            let id = Digest::of_json(field(row, "native_key")?).hex();
            let mut rows = match cuts.remove(&id) {
                Some(Json::Array(v)) => v,
                None => vec![],
                _ => return Err(invalid()),
            };
            advance(
                &mut rows,
                row.int_field("observed_at_ms")?,
                row.int_field("order_updated_at_ms")?,
                amount(row, "cumulative_qty")?,
            )?;
            cuts.insert(id, Json::array(rows));
        }
        Ok(())
    };
    if stored.is_none() && !saved {
        if let Some(old) = previous {
            add(&old.projection)?;
        }
    }
    let history = payload
        .get(FIELD)
        .map(|proof| checked(field(proof, "history")?))
        .transpose()?;
    if let Some(history) =
        history.filter(|h| h.get("through_ms") == projection.get("observed_at_ms"))
    {
        check_history(history, cuts)?;
        cuts = BTreeMap::new();
    } else {
        add(projection)?;
        let mut count = 0;
        for values in cuts.values() {
            count += values.as_array().ok_or_else(invalid)?.len();
            if count > MAX_ROWS {
                return Err(invalid());
            }
        }
    }
    Ok(payload.set(CUTS, Json::Object(cuts)))
}
