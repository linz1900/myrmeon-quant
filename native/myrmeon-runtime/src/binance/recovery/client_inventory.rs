//! Reverse discovery and local reconciliation at native range registration.
//! A tag cannot supply an order, native identity, account, fee or trade.
mod matching;
mod unmatched;
mod origin;
mod pages;
#[cfg(test)]
mod tests;

pub(crate) use origin::NativeHistoryOrigin;
use origin::Opening;
use pages::History;
use super::*;
use myrmeon_core::ids::Digest;

fn missing() -> EconError {
    invalid("NATIVE_CLIENT_INVENTORY_UNVERIFIED")
}

pub(super) fn verify(
    client: &Arc<Client>, c: &ServiceConfig, core: &EconomicCore,
    unmatched: &mut Option<(Digest, Json)>,
) -> Result<Digest> {
    let witness = bound(client, c, core, false, unmatched)?;
    Ok(Digest::of_json(witness.get("inventory").ok_or_else(missing)?))
}

pub(in crate::binance) fn client_bound(
    client: &Arc<Client>, c: &ServiceConfig, core: &EconomicCore,
) -> Result<Json> {
    bound(client, c, core, true, &mut None)
}

// A non-ranged Spot lane may use the same independent origin for B3.
// Verify the opening while its actual writer is still fenced. Never make
// this optional when a pin was supplied, even if its file has disappeared.
pub(in crate::binance) fn check_unranged_opening(
    client: &Arc<Client>, c: &ServiceConfig, native: &NativeConfig,
) -> Result<()> {
    if Opening::configured(c)
        && !c.recovery.as_ref().is_some_and(|r| r.bool_field("native_client_range") == Ok(true))
    {
        let opening = Opening::load(c, client)?;
        let history = History::collect(client, &opening)?;
        if opening.origin.upper_exclusive != 1 || !history.empty() {
            return Err(missing());
        }
        opening.publish(client, native)?;
    }
    Ok(())
}

fn bound(
    client: &Arc<Client>, c: &ServiceConfig, core: &EconomicCore, writer: bool,
    unmatched: &mut Option<(Digest, Json)>,
) -> Result<Json> {
    let native = c.binance.as_ref().ok_or_else(missing)?;
    if native.local_synthetic() && !Opening::configured(c) {
        let row = client.local_client_bound(&c.account, &c.client_namespace)?;
        // A fresh opening is validated directly at Service registration.
        if !writer || core.stream_epoch() > 1 {
            verify_legacy(&row, c, core)?;
        }
        return Ok(row);
    }
    if core.external_order_obligations().len() != 0 || core.pending_installations() != 0
        || core.held_historical_input().is_some()
    {
        return Err(missing());
    }
    let opening = Opening::load(c, client)?;
    let bound = opening.bound(core)?;
    let history = History::collect(client, &opening)?;
    let inventory = history.verify(client, c, core, &opening, bound, (!writer).then_some(unmatched))?;
    if writer {
        opening.publish(client, native)?;
    }
    Ok(Json::object()
        .set("schema", Json::str("myrmeon-native-client-bound/1"))
        .set("account", Json::str(&c.account))
        .set("venue", Json::str(&c.venue_name))
        .set("namespace", Json::str(&c.client_namespace))
        .set("exclusive", Json::Bool(true))
        .set("complete", Json::Bool(true))
        .set("upper_exclusive", Json::int(i64::try_from(bound).map_err(|_| missing())?))
        .set("inventory", inventory))
}

// Legacy synthetic TLS peers supplied one finite IOC inventory. Never
// dispatch their custom challenge endpoint on an ordinary native transport.
fn verify_legacy(row: &Json, c: &ServiceConfig, core: &EconomicCore) -> Result<()> {
    let history = row.get("inventory").ok_or_else(missing)?;
    let orders = history.get("orders").and_then(Json::as_array).ok_or_else(missing)?;
    if row.str_field("schema")? != "myrmeon-local-client-bound/1"
        || row.str_field("venue")? != c.venue_name || row.str_field("account")? != c.account
        || row.str_field("namespace")? != c.client_namespace || !row.bool_field("complete")?
        || !row.bool_field("exclusive")? || history.str_field("product")? != c.product.as_str()
        || history.uint_field::<u64>("upper_exclusive")? != row.uint_field::<u64>("upper_exclusive")?
        || history.uint_field::<usize>("count")? != orders.len()
        || history.get("next") != Some(&Json::Null)
        || history.get("settlements") != Some(&Json::array(vec![]))
        || core.external_order_obligations().len() != 0 || core.held_historical_input().is_some()
        || core.pending_installations() != 0
        || core.orders().filter(|(_, o)| o.state != OrderState::ProvenNotSent).count() != orders.len()
        || core.recovery_obligations().next().is_some()
    {
        return Err(missing());
    }
    let mut clients = BTreeSet::new();
    let mut natives = BTreeSet::new();
    let mut trades = BTreeSet::new();
    for entry in orders {
        let id = entry.str_field("clientOrderId")?;
        let local = core.order_by_client_id(id).ok_or_else(missing)?;
        let native = entry.uint_field::<u64>("orderId")?;
        let fills = entry.get("trades").and_then(Json::as_array).ok_or_else(missing)?;
        let symbol = entry.str_field("symbol")?;
        if native == 0 || !clients.insert(id) || !natives.insert((symbol, native))
            || local.client_order_id.as_str() != id || local.venue_order_id != Some(native.to_string())
            || local.product != c.product || local.instrument.as_str() != symbol
            || !matches!(local.state, OrderState::Filled | OrderState::Expired | OrderState::Canceled)
            || !local.terminal_fills_complete() || local.state.as_str() != entry.str_field("status")?
            || local.side.as_str() != entry.str_field("side")? || local.native_order.is_some()
            || entry.str_field("type")? != "LIMIT" || entry.str_field("timeInForce")? != "IOC"
            || local.qty != Cash::parse(entry.str_field("origQty")?)?
            || local.price != Price::parse(entry.str_field("price")?)?
            || local.filled_qty != Cash::parse(entry.str_field("executedQty")?)?
            || fills.len() != local.fills.len()
            || local.client_order_id.decode_in(&c.client_namespace)?.0 >= row.uint_field::<u64>("upper_exclusive")?
            || c.product == Product::Perpetual && (entry.str_field("positionSide")? != "BOTH"
                || entry.bool_field("reduceOnly")? != local.reduce_only)
        {
            return Err(missing());
        }
        for fill in fills {
            let trade = fill.uint_field::<u64>("id")?;
            let f = local.has_fill(&trade.to_string()).ok_or_else(missing)?;
            if !trades.insert((symbol, trade)) || fill.str_field("symbol")? != symbol
                || fill.str_field("side")? != local.side.as_str()
                || fill.uint_field::<u64>("orderId")? != native || f.venue_order_id != native.to_string()
                || fill.int_field("time")?.checked_mul(1_000_000) != Some(f.at_ns)
                || f.qty != Cash::parse(fill.str_field("qty")?)? || f.price != Price::parse(fill.str_field("price")?)?
                || f.fee != Cash::parse(fill.str_field("commission")?)? || f.fee_asset.as_str() != fill.str_field("commissionAsset")?
            {
                return Err(missing());
            }
        }
    }
    Ok(())
}
