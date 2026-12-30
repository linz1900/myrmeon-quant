//! Read-only consistency check for native-shaped responses from the RC4 peer.
//! Two independently paged indexes can expose omissions in either response.
//! They cannot establish retention or rule out matching omissions in both.
use super::*;
use myrmeon_core::core::EconomicCore;
use myrmeon_core::ids::Digest;
use myrmeon_core::oms::{OrderEntry, OrderState};
#[path = "native_history.rs"]
mod native_history;
use myrmeon_core::time::{AuthorityClock, AuthorityClockHandle};
pub(super) use native_history::NativePrefix;

const LIMIT: usize = 1000;
const MAX_PAGES: usize = 4;

fn history_route(orders: bool) -> (&'static str, &'static str, &'static str) {
    if orders {
        ("/api/v3/allOrders", "orderId", "orderId")
    } else {
        ("/api/v3/myTrades", "fromId", "id")
    }
}

fn pages<const N: usize>(
    symbol: &str,
    orders: bool,
    read: &mut impl FnMut(RequestSpec) -> Result<Json>,
) -> Result<Vec<Json>> {
    let (path, cursor, key) = history_route(orders);
    let mut from = 0;
    let mut pages = Vec::new();
    for _ in 0..MAX_PAGES {
        let mut request = get(path);
        request.fields = vec![
            ("symbol", symbol.to_owned()),
            (cursor, from.to_string()),
            ("limit", N.to_string()),
        ];
        let page = read(request)?;
        let entries = rows(&page)?;
        if entries.len() > N {
            return Err(unavailable());
        }
        for row in entries {
            let id = row.int_field(key)?;
            if row.str_field("symbol")? != symbol || id < from || (orders && id == 0) {
                return Err(unavailable());
            }
            from = id.checked_add(1).ok_or_else(unavailable)?;
        }
        let short = entries.len() < N;
        pages.push(page);
        if short {
            return Ok(pages);
        }
    }
    Err(unavailable())
}

// A short forward page can hide a suffix, even when the two indexes and
// wallet agree. Compare a separate latest-window read, without an ID filter,
// against the end of the entire traversal (which can span a page boundary).
// Agreement proves neither retention nor the absence of concurrent writers.
fn check_recent<const N: usize>(
    symbol: &str,
    path: &'static str,
    forward: &[Json],
    read: &mut impl FnMut(RequestSpec) -> Result<Json>,
) -> Result<()> {
    let mut request = get(path);
    request.fields = vec![("symbol", symbol.to_owned()), ("limit", N.to_string())];
    let recent = read(request)?;
    let mut actual = rows(&recent)?.iter().rev();
    let mut remaining = N;
    for page in forward.iter().rev() {
        for row in rows(page)?.iter().rev().take(remaining) {
            if actual.next() != Some(row) {
                return Err(unavailable());
            }
            remaining -= 1;
        }
    }
    if actual.next().is_some() {
        return Err(unavailable());
    }
    Ok(())
}

// Re-read the part outside the latest window, including its first row as
// an overlap. Shift page boundaries so a skipped row at a forward cursor
// cannot hide behind the same page split. This can veto inconsistent reads,
// but cannot prove retention or recover a row omitted by every response.
fn check_earlier<const N: usize>(
    symbol: &str,
    orders: bool,
    forward: &[Json],
    read: &mut impl FnMut(RequestSpec) -> Result<Json>,
) -> Result<()> {
    if forward.len() < 2 {
        return Ok(());
    }
    let mut expected: Vec<&Json> = Vec::new();
    for page in forward {
        expected.extend(rows(page)?.iter());
    }
    // At exactly N rows the latest window can agree with a first page
    // truncated to the newest N, followed by an empty successor. Still
    // probe the first row from origin with a different limit.
    if expected.len() < N {
        return Ok(());
    }
    let (path, cursor, key) = history_route(orders);
    let mut from = 0i64;
    let through_overlap = expected.len() - N + 1;
    let width = N.saturating_sub(1).max(1);
    for chunk in expected[..through_overlap].chunks(width) {
        let mut request = get(path);
        request.fields = vec![
            ("symbol", symbol.to_owned()),
            (cursor, from.to_string()),
            ("limit", chunk.len().to_string()),
        ];
        let response = read(request)?;
        if !rows(&response)?.iter().eq(chunk.iter().copied()) {
            return Err(unavailable());
        }
        from = chunk
            .last()
            .ok_or_else(unavailable)?
            .int_field(key)?
            .checked_add(1)
            .ok_or_else(unavailable)?;
    }
    Ok(())
}

struct Execution<'a> {
    order: &'a Json,
    trades: BTreeMap<String, &'a Json>,
    filled: Cash,
    gross: Cash,
}

type Key = (String, String);
fn key(row: &Json) -> Result<Key> {
    Ok((
        row.str_field("symbol")?.into(),
        row.int_field("orderId")?.to_string(),
    ))
}

// A cancel and a new bid can leave both wallet snapshots identical.
// Compare whole rows by native key, allowing only a change of list order.
// This is a veto, not a venue revision or a lock on another writer.
pub(super) fn stable_opens<'a>(before: &'a Json, after: &Json) -> Result<BTreeMap<Key, &'a Json>> {
    fn inventory(value: &Json) -> Result<BTreeMap<Key, &Json>> {
        let mut index = BTreeMap::new();
        for row in rows(value)? {
            if row.int_field("orderId")? <= 0
                || row.str_field("symbol")?.is_empty()
                || index.insert(key(row)?, row).is_some()
            {
                return Err(unavailable());
            }
        }
        Ok(index)
    }
    let original = inventory(before)?;
    if original != inventory(after)? {
        return Err(unavailable());
    }
    Ok(original)
}

// Array shape, symbol and strict ID ordering were checked during pagination.
fn reconcile<'a>(
    orders: &'a [Json],
    trades: &'a [Json],
    quote: &str,
    cut: i64,
    open: &mut BTreeMap<Key, &Json>,
) -> Result<BTreeMap<Key, Execution<'a>>> {
    reconcile_profile(orders, trades, quote, cut, open, None)
}

fn reconcile_profile<'a>(
    orders: &'a [Json],
    trades: &'a [Json],
    quote: &str,
    cut: i64,
    open: &mut BTreeMap<Key, &Json>,
    native_base: Option<&str>,
) -> Result<BTreeMap<Key, Execution<'a>>> {
    let mut index = BTreeMap::new();
    for page in orders {
        for order in rows(page)? {
            let first = order.int_field("time")?;
            let last = order.int_field("updateTime")?;
            let qty = decimal(order, "origQty")?;
            let executed = decimal(order, "executedQty")?;
            let status = order.str_field("status")?;
            if first <= 0
                || !(first..=cut).contains(&last)
                || !matches!(order.str_field("side")?, "BUY" | "SELL")
                || order.str_field("type")? != "LIMIT"
                || !match order.str_field("timeInForce")? {
                    "GTC" => true,
                    "IOC" => {
                        native_base.is_some() && matches!(status, "FILLED" | "CANCELED" | "EXPIRED")
                    }
                    _ => false,
                }
                || order.int_field("orderListId")? != -1
                || !Price::parse(order.str_field("price")?)?.is_positive()
                || !qty.is_positive()
                || executed.is_negative()
                || executed > qty
                || (order.get("cumQty").is_some() && decimal(order, "cumQty")? != executed)
                || !match status {
                    "NEW" => executed.is_zero(),
                    "PARTIALLY_FILLED" => executed.is_positive() && executed < qty,
                    "FILLED" => executed == qty,
                    "CANCELED" | "EXPIRED" => executed < qty,
                    _ => false,
                }
            {
                return Err(unavailable());
            }
            let id = key(order)?;
            let expected = matches!(status, "NEW" | "PARTIALLY_FILLED").then_some(order);
            if open.remove(&id) != expected
                || index
                    .insert(
                        id,
                        Execution {
                            order,
                            trades: BTreeMap::new(),
                            filled: Cash::ZERO,
                            gross: Cash::ZERO,
                        },
                    )
                    .is_some()
            {
                return Err(unavailable());
            }
        }
    }
    for page in trades {
        for trade in rows(page)? {
            let item = index.get_mut(&key(trade)?).ok_or_else(unavailable)?;
            let order = item.order;
            let buy = order.str_field("side")? == "BUY";
            let limit = Price::parse(order.str_field("price")?)?;
            let price = Price::parse(trade.str_field("price")?)?;
            let qty = Qty::parse(trade.str_field("qty")?)?;
            let gross = decimal(trade, "quoteQty")?;
            let trade_id = trade.int_field("id")?;
            if trade.bool_field("isBuyer")? != buy
                || (trade.get("tradeId").is_some() && trade.int_field("tradeId")? != trade_id)
                || (trade.get("side").is_some()
                    && trade.str_field("side")? != order.str_field("side")?)
                || (trade.get("orderListId").is_some() && trade.int_field("orderListId")? != -1)
                || !price.is_positive()
                || !qty.is_positive()
                || (buy && price > limit)
                || (!buy && price < limit)
                || !gross.is_positive()
                // Native consideration may be rounded by one fixed-point
                // unit. Core and the Journal must agree on the exact debit.
                || gross < price.mul_qty_floor(qty)?
                || gross > price.mul_qty_ceil(qty)?
                || (native_base.is_none() && price.mul_qty_floor(qty)? != price.mul_qty_ceil(qty)?)
                || (trade.str_field("commissionAsset")? != quote
                    && Some(trade.str_field("commissionAsset")?) != native_base)
                || decimal(trade, "commission")?.is_negative()
                || !(order.int_field("time")?..=order.int_field("updateTime")?)
                    .contains(&trade.int_field("time")?)
                || item.trades.insert(trade_id.to_string(), trade).is_some()
            {
                return Err(unavailable());
            }
            item.filled = item.filled.checked_add(Cash::from(qty))?;
            item.gross = item.gross.checked_add(gross)?;
        }
    }
    for item in index.values() {
        if item.filled != decimal(item.order, "executedQty")?
            || item.gross != decimal(item.order, "cummulativeQuoteQty")?
            || ["cumulativeQuoteQty", "cumQuote"].iter().any(|alias| {
                item.order.get(alias).is_some() && decimal(item.order, alias) != Ok(item.gross)
            })
        {
            return Err(unavailable());
        }
    }
    Ok(index)
}

fn legacy_retained(core: &EconomicCore) -> Result<impl Iterator<Item = &OrderEntry>> {
    if core.archived_order_count() != 0
        || core.orders().any(|(_, local)| {
            !local.handed_off
                || local.product != Product::Spot
                || local.native_order.as_ref().is_none_or(|terms| {
                    terms.order_type != "LIMIT" || terms.time_in_force.as_deref() != Some("GTC")
                })
                || core
                    .capital()
                    .order_owner(&local.id)
                    .is_none_or(|owner| owner.strategy != local.strategy)
        })
    {
        return Err(unavailable());
    }
    Ok(core.orders().map(|(_, order)| order))
}

fn verify_local(core: &EconomicCore, native: BTreeMap<Key, Execution<'_>>) -> Result<()> {
    verify_entries(legacy_retained(core)?, native, false)
}

// Compare ambiguous orders only as a multiset. Never assign one to a book.
fn verify_entries<'a>(
    local_orders: impl Iterator<Item = &'a OrderEntry>,
    mut native: BTreeMap<Key, Execution<'_>>,
    allow_external_ids: bool,
) -> Result<()> {
    let mut unknown = Vec::new();
    let aliases = if allow_external_ids {
        native_history::aliases(&native)?
    } else {
        BTreeSet::new()
    };
    for local in local_orders {
        if allow_external_ids {
            if matches!(
                local.state,
                OrderState::Installed | OrderState::ProvenNotSent
            ) {
                native_history::check_unsent(local, &aliases)?;
                continue;
            }
            // An unresolved local request cannot borrow an incompatible
            // remote row, or use a client label as a substitute for an ACK.
            if local.state == OrderState::Unknown
                && (aliases.contains(local.client_order_id.as_str())
                    || local.native_order.as_ref().is_none_or(|terms| {
                        terms.order_type != "LIMIT" || terms.time_in_force.as_deref() != Some("GTC")
                    }))
            {
                return Err(unavailable());
            }
        }
        let Some(id) = &local.venue_order_id else {
            if local.state != OrderState::Unknown
                || !local.fills.is_empty()
                || !local.filled_qty.is_zero()
                || unknown.len() >= native.len()
            {
                return Err(unavailable());
            }
            unknown.push((
                local.instrument.as_str(),
                local.side.as_str(),
                local.price,
                local.qty,
            ));
            continue;
        };
        let mut item = native
            .remove(&(local.instrument.as_str().into(), id.clone()))
            .ok_or_else(unavailable)?;
        let order = item.order;
        let status = if local.state == OrderState::Acked {
            "NEW"
        } else {
            local.state.as_str()
        };
        // PlaceIoc has no explicit native_order but emits a LIMIT IOC.
        let tif = match &local.native_order {
            Some(terms) if terms.order_type == "LIMIT" => {
                terms.time_in_force.as_deref().ok_or_else(unavailable)?
            }
            None => "IOC",
            _ => return Err(unavailable()),
        };
        if order.str_field("side")? != local.side.as_str()
            || order.str_field("timeInForce")? != tif
            || (allow_external_ids
                && order.str_field("clientOrderId")? != local.client_order_id.as_str())
            || order.str_field("status")? != status
            || Price::parse(order.str_field("price")?)? != local.price
            || decimal(order, "origQty")? != local.qty
            || item.filled != local.filled_qty
            || item.trades.len() != local.fills.len()
            || ["clientOrderId", "origClientOrderId"].iter().any(|k| {
                order
                    .get(k)
                    .is_some_and(|v| v.as_str() != Some(local.client_order_id.as_str()))
            })
        {
            return Err(unavailable());
        }
        for fill in &local.fills {
            let row = item
                .trades
                .remove(&fill.native_trade_id)
                .ok_or_else(unavailable)?;
            if &fill.venue_order_id != id
                || fill.qty != decimal(row, "qty")?
                || fill.price != Price::parse(row.str_field("price")?)?
                || fill.fee != decimal(row, "commission")?
                || fill.fee_asset.as_str() != row.str_field("commissionAsset")?
                || fill
                    .gross_quote
                    .is_some_and(|gross| decimal(row, "quoteQty") != Ok(gross))
                || fill
                    .trade_occurrence_ns
                    .is_some_and(|ns| row.int_field("time") != Ok(ns / 1_000_000))
            {
                return Err(unavailable());
            }
        }
    }
    let mut anonymous = Vec::new();
    for item in native.values() {
        let row = item.order;
        if row.str_field("status")? != "NEW"
            || !allow_external_ids
                && ["clientOrderId", "origClientOrderId"]
                    .iter()
                    .any(|k| !matches!(row.get(k), None | Some(Json::Null)))
        {
            return Err(unavailable());
        }
        anonymous.push((
            row.str_field("symbol")?,
            row.str_field("side")?,
            Price::parse(row.str_field("price")?)?,
            decimal(row, "origQty")?,
        ));
    }
    unknown.sort_unstable();
    anonymous.sort_unstable();
    // Native account reads may also contain additional unresolved orders.
    // Never drop one. Core prices every one outside local reservations.
    if allow_external_ids {
        let mut remaining = anonymous.iter();
        for expected in &unknown {
            if !remaining.any(|actual| actual == expected) {
                return Err(unavailable());
            }
        }
    } else if unknown != anonymous {
        return Err(unavailable());
    }
    Ok(())
}

fn verify_wallet(core: &EconomicCore, wallet: &Json, opens: &Json) -> Result<()> {
    let cfg = core.config();
    let mut locks = BTreeMap::from([
        (cfg.base.clone(), Cash::ZERO),
        (cfg.quote.clone(), Cash::ZERO),
    ]);
    for (_, base) in core.additional_instrument_bases() {
        locks.insert(base.clone(), Cash::ZERO);
    }
    for row in rows(opens)? {
        let left = decimal(row, "origQty")?.checked_sub(decimal(row, "executedQty")?)?;
        let (asset, amount) = if row.str_field("side")? == "BUY" {
            (
                &cfg.quote,
                Price::parse(row.str_field("price")?)?.mul_qty_ceil(left.to_qty()?)?,
            )
        } else {
            (
                core.instrument_base(&InstrumentId::new(row.str_field("symbol")?)?)
                    .ok_or_else(unavailable)?,
                left,
            )
        };
        let lock = locks.get_mut(asset).ok_or_else(unavailable)?;
        *lock = lock.checked_add(amount)?;
    }
    for row in rows(wallet.get("balances").ok_or_else(unavailable)?)? {
        let asset = AssetId::new(row.str_field("asset")?)?;
        let free = decimal(row, "free")?;
        let locked = decimal(row, "locked")?;
        if free.is_negative()
            || locks.remove(&asset) != Some(locked)
            || free.checked_add(locked)? != core.ledger().total(&asset)?
        {
            return Err(unavailable());
        }
    }
    if !locks.is_empty() {
        return Err(unavailable());
    }
    Ok(())
}

type IndexPages<'a> = (&'a str, Vec<Json>, Vec<Json>);

fn read_indexes<'a>(
    instruments: impl IntoIterator<Item = &'a str>,
    read: &mut impl FnMut(RequestSpec) -> Result<Json>,
) -> Result<Vec<IndexPages<'a>>> {
    let mut history = Vec::new();
    for symbol in instruments {
        history.push((
            symbol,
            pages::<LIMIT>(symbol, true, read)?,
            pages::<LIMIT>(symbol, false, read)?,
        ));
    }
    for (symbol, orders, trades) in &history {
        check_recent::<LIMIT>(symbol, "/api/v3/allOrders", orders, read)?;
        check_recent::<LIMIT>(symbol, "/api/v3/myTrades", trades, read)?;
        check_earlier::<LIMIT>(symbol, true, orders, read)?;
        check_earlier::<LIMIT>(symbol, false, trades, read)?;
    }
    Ok(history)
}

#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
#[path = "rv1_recovery_cut.rs"]
mod leased_cut;

#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
#[cfg(test)]
#[path = "rv1_signed_cut.rs"]
mod rv1_signed_cut;

impl BinanceTransport {
    /// Diagnostic data only. No Core evidence, permit, or transmission authority.
    pub(crate) fn controlled_spot_history_scan(
        cfg: &ServiceConfig,
        core: &EconomicCore,
        clock: &AuthorityClockHandle,
        credential_revision: Digest,
    ) -> Result<Json> {
        let (client, native, uid, head) =
            Self::controlled_history_client(cfg, core, clock, credential_revision)?;
        let grant = core.capital().confirmed_grant().ok_or_else(unavailable)?;
        let start = clock.now();
        let started_ms = clock.utc_now_ns() / 1_000_000;
        let check_time = || {
            let now = clock.utc_now_ns() / 1_000_000;
            if !(0..1_000_000_000).contains(&clock.now().checked_diff(&start)?)
                || !(0..1000).contains(&(now - started_ms))
                || !grant.contains_time((clock.contract_now_ns() / 1_000_000) as u64)
            {
                return Err(unavailable());
            }
            Ok(now)
        };
        let mut read = |request| {
            check_time()?;
            let page = independent_spot::read(&client, request)?;
            check_time()?;
            Ok(page)
        };
        let wallet = read(get("/api/v3/account"))?;
        let first_ms = check_time()?;
        let opens = read(get("/api/v3/openOrders"))?;
        let history = read_indexes(grant.instruments.iter().map(|s| s.as_str()), &mut read)?;
        let closing_opens = read(get("/api/v3/openOrders"))?;
        let after = read(get("/api/v3/account"))?;
        independent_spot::verify_identity(cfg, native, &client, uid, credential_revision)?;
        let cut = wallet.int_field("updateTime")?;
        if wallet != after
            || wallet.int_field("uid")? != uid
            || wallet.str_field("accountType")? != "SPOT"
            || !(started_ms..=first_ms).contains(&cut)
            || [
                "historyFromId",
                "tradeCounts",
                "openOrderCount",
                "openOrdersComplete",
                "nextCursor",
            ]
            .iter()
            .any(|k| wallet.get(k).is_some())
        {
            return Err(unavailable());
        }
        // Ordinary rows need not carry account identity, but an explicit
        // conflicting UID invalidates even a numerically matching execution.
        let check_uid = |row: &Json| -> Result<()> {
            if row.get("uid").is_some() && row.int_field("uid")? != uid {
                return Err(unavailable());
            }
            Ok(())
        };
        for (_, orders, trades) in &history {
            for page in orders.iter().chain(trades) {
                for row in rows(page)? {
                    check_uid(row)?;
                }
            }
        }
        let mut open = stable_opens(&opens, &closing_opens)?;
        for row in open.values() {
            check_uid(row)?;
        }
        let mut index = BTreeMap::new();
        for (_, orders, trades) in &history {
            index.extend(reconcile(orders, trades, &cfg.quote, cut, &mut open)?);
        }
        if !open.is_empty() {
            return Err(unavailable());
        }
        verify_local(core, index)?;
        verify_wallet(core, &wallet, &opens)?;
        let mut symbols = Json::object();
        for (symbol, orders, trades) in history {
            symbols = symbols.set(
                symbol,
                Json::object()
                    .set("allOrders", Json::array(orders))
                    .set("myTrades", Json::array(trades)),
            );
        }
        let end_ms = check_time()?;
        if end_ms < first_ms {
            return Err(unavailable());
        }
        Ok(Json::object()
            .set(
                "schema",
                Json::str("myrmeon-controlled-spot-history-scan/1"),
            )
            .set("uid", Json::int(uid))
            .set("head", Json::str(head.hex()))
            .set("credential_revision", Json::str(credential_revision.hex()))
            .set("started_ms", Json::int(started_ms))
            .set("finished_ms", Json::int(end_ms))
            .set("wallet", wallet)
            .set("after", after)
            .set("openOrders", opens)
            .set("symbols", symbols))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(orders: Vec<Json>, trades: Vec<Json>, opens: &[Json]) -> bool {
        let mut open = opens.iter().map(|row| (key(row).unwrap(), row)).collect();
        reconcile(
            &[Json::array(orders)],
            &[Json::array(trades)],
            "USDT",
            105,
            &mut open,
        )
        .is_ok()
            && open.is_empty()
    }

    fn order() -> Json {
        Json::parse(r#"{"symbol":"ETHUSDT","orderId":1,"side":"BUY","type":"LIMIT","timeInForce":"GTC","orderListId":-1,"origQty":"1","executedQty":"0.3","cummulativeQuoteQty":"3.03","price":"10.1","time":100,"updateTime":104,"status":"CANCELED"}"#).unwrap()
    }
    fn trade() -> Json {
        Json::parse(r#"{"symbol":"ETHUSDT","orderId":1,"id":10,"isBuyer":true,"qty":"0.3","price":"10.1","quoteQty":"3.03","time":102,"commission":"0","commissionAsset":"USDT"}"#).unwrap()
    }

    #[test]
    fn rc4_open_bracket_uses_both_native_keys_and_exact_rows() {
        let a = order().set("status", Json::str("PARTIALLY_FILLED"));
        let b = a.clone().set("symbol", Json::str("BTCUSDT"));
        let original = Json::array(vec![a.clone(), b.clone()]);
        let reversed = Json::array(vec![b.clone(), a.clone()]);
        assert_eq!(stable_opens(&original, &reversed).unwrap().len(), 2);
        let empty = Json::array(vec![]);
        assert!(stable_opens(&empty, &empty).unwrap().is_empty());
        for changed in [
            vec![a.clone()],
            vec![b.clone(), b.clone()],
            vec![a.clone(), b.clone(), b.clone().set("orderId", Json::int(2))],
            vec![a.clone(), b.clone().set("orderId", Json::int(2))],
            vec![a.clone(), b.clone().set("executedQty", Json::str("0.31"))],
            vec![a.clone(), b.set("updateTime", Json::int(105))],
        ] {
            let changed = Json::array(changed);
            assert!(stable_opens(&original, &changed).is_err());
            assert!(stable_opens(&changed, &original).is_err());
        }
        let duplicate = Json::array(vec![a.clone(), a]);
        assert!(stable_opens(&duplicate, &duplicate).is_err());
    }

    #[test]
    fn native_ioc_history_requires_a_terminal_state_and_complete_fills() {
        let closed = order()
            .set("timeInForce", Json::str("IOC"))
            .set("status", Json::str("EXPIRED"));
        let paged = |row| vec![Json::array(vec![row])];
        let terminal = paged(closed.clone());
        let trades = paged(trade());
        let mut empty = BTreeMap::new();
        assert!(
            reconcile_profile(&terminal, &trades, "USDT", 105, &mut empty, Some("ETH")).is_ok()
        );
        assert!(reconcile_profile(&terminal, &[], "USDT", 105, &mut empty, Some("ETH")).is_err());
        assert!(reconcile(&terminal, &trades, "USDT", 105, &mut empty).is_err());
        let partial = closed.set("status", Json::str("PARTIALLY_FILLED"));
        let open = Json::array(vec![partial.clone()]);
        let mut pending = stable_opens(&open, &open).unwrap();
        let present = paged(partial);
        assert!(
            reconcile_profile(&present, &trades, "USDT", 105, &mut pending, Some("ETH")).is_err()
        );
    }

    #[test]
    fn native_history_fee_asset_must_belong_to_the_exact_symbol() {
        let orders = [Json::array(vec![order()])];
        for (asset, valid) in [
            ("USDT", true),
            ("ETH", true),
            ("BTC", false),
            ("BNB", false),
        ] {
            let row = trade()
                .set("commission", Json::str("0.0003"))
                .set("commissionAsset", Json::str(asset));
            let trades = [Json::array(vec![row])];
            let mut empty = BTreeMap::new();
            assert_eq!(
                reconcile_profile(&orders, &trades, "USDT", 105, &mut empty, Some("ETH")).is_ok(),
                valid
            );
        }
    }

    #[test]
    fn partial_limit_and_canceled_remainder_require_every_fill() {
        let first = trade()
            .set("qty", Json::str("0.1"))
            .set("quoteQty", Json::str("1.01"));
        let last = trade()
            .set("id", Json::int(11))
            .set("qty", Json::str("0.2"))
            .set("quoteQty", Json::str("2.02"));
        let pending = order().set("status", Json::str("PARTIALLY_FILLED"));
        assert!(check(
            vec![pending.clone()],
            vec![first.clone(), last.clone()],
            std::slice::from_ref(&pending)
        ));
        assert!(!check(
            vec![pending],
            vec![first.clone(), last.clone()],
            &[]
        ));
        assert!(check(vec![order()], vec![first.clone(), last], &[]));
        assert!(!check(vec![order()], vec![first], &[]));
        assert!(!check(vec![order()], vec![trade()], &[order()]));
    }

    #[test]
    fn omitted_round_trip_is_detected_even_with_no_net_asset_change() {
        let orders = vec![
            order(),
            order()
                .set("orderId", Json::int(2))
                .set("side", Json::str("SELL")),
        ];
        let sell = trade()
            .set("orderId", Json::int(2))
            .set("id", Json::int(11))
            .set("isBuyer", Json::Bool(false));
        assert!(check(orders.clone(), vec![trade(), sell], &[]));
        assert!(!check(orders, vec![], &[]));
    }

    #[test]
    fn contradictory_native_rows_fail() {
        assert!(check(
            vec![order()
                .set("cumQty", Json::str("0.3000"))
                .set("cumQuote", Json::str("3.0300"))],
            vec![trade()
                .set("tradeId", Json::int(10))
                .set("orderListId", Json::int(-1))
                .set("side", Json::str("BUY"))],
            &[]
        ));
        for changed in [
            trade().set("orderId", Json::int(2)),
            trade().set("tradeId", Json::int(11)),
            trade().set("tradeId", Json::Null),
            trade().set("orderListId", Json::int(9)),
            trade().set("orderListId", Json::Null),
            trade().set("time", Json::int(105)),
            trade().set("price", Json::str("10.2")),
            trade().set("isBuyer", Json::Bool(false)),
            trade().set("side", Json::str("SELL")),
            trade().set("side", Json::Null),
            trade().set("quoteQty", Json::str("3.03000001")),
            trade().set("commissionAsset", Json::str("ETH")),
        ] {
            assert!(!check(vec![order()], vec![changed], &[]));
        }
        for changed in [
            order().set("status", Json::str("FILLED")),
            order().set("updateTime", Json::int(106)),
            order().set("cumQty", Json::str("0")),
            order().set("cumQty", Json::Null),
            order().set("cumQty", Json::str("invalid")),
            order().set("cummulativeQuoteQty", Json::str("3.03000001")),
            order().set("cumulativeQuoteQty", Json::str("3.03000001")),
            order().set("cumQuote", Json::Null),
        ] {
            assert!(!check(vec![changed], vec![trade()], &[]));
        }
    }

    fn page(ids: &[i64]) -> Json {
        Json::array(
            ids.iter()
                .map(|&id| {
                    Json::object()
                        .set("symbol", Json::str("ETHUSDT"))
                        .set("id", Json::int(id))
                        .set("orderId", Json::int(id))
                })
                .collect(),
        )
    }
    #[test]
    fn recent_window_requires_exact_sparse_suffix_across_pages() {
        let forward = [page(&[2, 9, 11]), page(&[17])];
        let compare = |pages: &[Json], recent: Json| {
            check_recent::<3>("ETHUSDT", "/api/v3/myTrades", pages, &mut |request| {
                assert_eq!(
                    request.fields,
                    [("symbol", "ETHUSDT".to_owned()), ("limit", "3".to_owned())]
                );
                Ok(recent.clone())
            })
        };
        assert!(compare(&forward, page(&[9, 11, 17])).is_ok());
        assert!(compare(&[page(&[2, 9, 11]), page(&[])], page(&[2, 9, 11])).is_ok());
        assert!(compare(&[page(&[])], page(&[])).is_ok());
        assert!(compare(&[page(&[])], page(&[9])).is_err());
        for ids in [
            &[11, 17][..],
            &[2, 9, 11, 17],
            &[9, 17, 18],
            &[9, 9, 17],
            &[11, 9, 17],
        ] {
            assert!(compare(&forward, page(ids)).is_err());
        }
        let changed = Json::array(vec![
            page(&[9]).as_array().unwrap()[0]
                .clone()
                .set("uid", Json::int(7)),
            page(&[11]).as_array().unwrap()[0].clone(),
            page(&[17]).as_array().unwrap()[0].clone(),
        ]);
        assert!(compare(&forward, changed).is_err());
    }
    #[test]
    fn earlier_history_rechecks_sparse_ids_and_overlaps_the_latest_window() {
        let forward = [page(&[2, 9, 11]), page(&[17, 21, 32]), page(&[40])];
        for orders in [true, false] {
            let (path, cursor) = if orders {
                ("/api/v3/allOrders", "orderId")
            } else {
                ("/api/v3/myTrades", "fromId")
            };
            let mut replies = [
                ("0", page(&[2, 9])),
                ("10", page(&[11, 17])),
                ("18", page(&[21])),
            ]
            .into_iter();
            check_earlier::<3>("ETHUSDT", orders, &forward, &mut |request| {
                let (from, rows) = replies.next().unwrap();
                assert_eq!(request.path, path);
                assert_eq!(
                    request.fields,
                    [
                        ("symbol", "ETHUSDT".to_owned()),
                        (cursor, from.to_owned()),
                        ("limit", rows.as_array().unwrap().len().to_string()),
                    ]
                );
                Ok(rows)
            })
            .unwrap();
            assert!(replies.next().is_none());
            let mut drift = [page(&[2, 9]), page(&[11, 17]), page(&[32])].into_iter();
            assert!(check_earlier::<3>("ETHUSDT", orders, &forward, &mut |_| {
                Ok(drift.next().unwrap())
            })
            .is_err());
            assert_eq!(drift.len(), 0);
            for wrong in [page(&[11]), page(&[11, 15]), page(&[11, 17, 21])] {
                let mut replies = [page(&[2, 9]), wrong, page(&[21])].into_iter();
                assert!(check_earlier::<3>("ETHUSDT", orders, &forward, &mut |_| {
                    Ok(replies.next().unwrap())
                })
                .is_err());
                assert_eq!(replies.len(), 1);
            }
            check_earlier::<3>("ETHUSDT", orders, &[page(&[2, 9])], &mut |_| {
                panic!("a short first page needs no boundary probe")
            })
            .unwrap();
        }
    }

    #[test]
    fn exact_full_page_rechecks_origin_even_when_latest_matches() {
        for orders in [true, false] {
            let (path, cursor, _) = history_route(orders);
            let latest = page(&[2, 9, 11]);
            let mut replies = [latest.clone(), page(&[])].into_iter();
            let forward =
                pages::<3>("ETHUSDT", orders, &mut |_| Ok(replies.next().unwrap())).unwrap();
            assert_eq!(replies.len(), 0);
            check_recent::<3>("ETHUSDT", path, &forward, &mut |_| Ok(latest.clone())).unwrap();

            // A narrower read can expose an older row missing from both views.
            for (origin, valid) in [(page(&[2]), true), (page(&[1]), false), (page(&[]), false)] {
                let mut calls = 0;
                let result = check_earlier::<3>("ETHUSDT", orders, &forward, &mut |request| {
                    calls += 1;
                    assert_eq!(request.path, path);
                    assert_eq!(
                        request.fields,
                        [
                            ("symbol", "ETHUSDT".to_owned()),
                            (cursor, "0".to_owned()),
                            ("limit", "1".to_owned()),
                        ]
                    );
                    Ok(origin.clone())
                });
                assert_eq!(calls, 1);
                assert_eq!(result.is_ok(), valid);
            }
        }
    }

    #[test]
    fn full_page_requires_a_checked_successor_even_for_sparse_ids() {
        for orders in [true, false] {
            let mut cursors = Vec::new();
            let result = pages::<2>("ETHUSDT", orders, &mut |request| {
                let cursor = if orders { "orderId" } else { "fromId" };
                assert_eq!(request.fields[1].0, cursor);
                cursors.push(request.fields[1].1.clone());
                Ok(if cursors.len() == 1 {
                    page(&[2, 9])
                } else {
                    page(&[])
                })
            })
            .unwrap();
            assert_eq!(cursors, ["0", "10"]);
            assert_eq!(result, vec![page(&[2, 9]), page(&[])]);
        }
    }
    #[test]
    fn rejects_repeated_regressing_oversized_or_unbounded_pages() {
        for bad in [
            page(&[1, 1]),
            page(&[9, 8]),
            page(&[1, 2, 3]),
            page(&[i64::MAX]),
            page(&[-1]),
            page(&[1, 2]),
        ] {
            assert!(pages::<2>("ETHUSDT", false, &mut |_| Ok(bad.clone())).is_err());
        }
        let mut calls = 0;
        assert!(pages::<1>("ETHUSDT", true, &mut |_| {
            calls += 1;
            Ok(page(&[calls]))
        })
        .is_err());
        assert_eq!(calls, MAX_PAGES as i64);
        assert!(pages::<2>("BTCUSDT", false, &mut |_| Ok(page(&[1]))).is_err());
    }
}
