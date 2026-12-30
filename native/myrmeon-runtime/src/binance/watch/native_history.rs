//! An origin-bound native Spot read. The independent inventory is mandatory
//! even when both venue indexes and both wallet observations agree.
use super::*;
use myrmeon_core::core::{IndependentSpotEvidence, SpotInventoryPage, SpotInventoryScan};
use myrmeon_core::fixed::SCALE;

pub(in crate::binance::watch) struct NativePrefix {
    uid: i64,
    origin: Arc<NativeHistoryOrigin>,
    local: Vec<OrderEntry>,
    expected: BTreeMap<String, Cash>,
}

type Cut = (IndependentSpotEvidence, Json, Vec<Json>, Json);

impl NativePrefix {
    pub(in crate::binance::watch) fn capture(
        cfg: &ServiceConfig,
        core: &EconomicCore,
        client: &Arc<Client>,
        uid: i64,
    ) -> Result<Self> {
        let native = cfg.binance.as_ref().ok_or_else(unavailable)?;
        let origin = independent_spot::writer_origin(cfg, native, client, uid)?;
        let grant = core.capital().confirmed_grant().ok_or_else(unavailable)?;
        if origin.pin == Digest::ZERO
            || origin.first_ms <= 0
            || origin.symbols != grant.instruments
            || origin.opening == Digest::ZERO
            || origin.upper_exclusive == 0
        {
            return Err(unavailable());
        }
        let mut expected = BTreeMap::new();
        for asset in std::iter::once(&core.config().quote)
            .chain(std::iter::once(&core.config().base))
            .chain(core.additional_instrument_bases().map(|(_, base)| base))
        {
            if expected
                .insert(asset.as_str().to_owned(), core.ledger().total(asset)?)
                .is_some()
            {
                return Err(unavailable());
            }
        }
        // The immutable reference set contains every retained order including
        // zero-effect terminal orders. No decision or service state is shared.
        let local = core.independent_history_orders()?;
        Ok(Self {
            uid,
            origin,
            local,
            expected,
        })
    }

    pub(in crate::binance::watch) fn collect(
        self,
        cfg: &ServiceConfig,
        client: &Arc<Client>,
        clock: &AuthorityClockHandle,
        head: Digest,
        binding: Digest,
    ) -> Result<Cut> {
        let native = cfg.binance.as_ref().ok_or_else(unavailable)?;
        let lane = match cfg.mode {
            myrmeon_core::ids::Mode::Live => cfg.live_config_digest,
            myrmeon_core::ids::Mode::LiveControlled => cfg.controlled_spot_digest,
            _ => None,
        }
        .ok_or_else(unavailable)?;
        let revision = native
            .credential
            .as_ref()
            .ok_or_else(unavailable)?
            .revision();
        let observed = clock.now();
        let started = clock.utc_now_ns() / 1_000_000;
        let current = || -> Result<i64> {
            let ms = clock.utc_now_ns() / 1_000_000;
            if !(0..1000).contains(&ms.saturating_sub(started))
                || !(0..1_000_000_000).contains(&clock.now().checked_diff(&observed)?)
            {
                return Err(unavailable());
            }
            Ok(ms)
        };
        let mut read = |request| {
            current()?;
            let page = client.strict_spot_query(request)?;
            current()?;
            Ok(page)
        };
        let wallet = read(get("/api/v3/account"))?;
        let wallet_read_ms = current()?;
        // updateTime is the last account change, not the request timestamp.
        // Authenticate freshness using the read window, then ensure the
        // account does not predate any debit or lock in the projection.
        let updated = wallet.int_field("updateTime")?;
        if wallet.int_field("uid")? != self.uid
            || !wallet.bool_field("canTrade")?
            || wallet.str_field("accountType")? != "SPOT"
            || !(self.origin.first_ms..=wallet_read_ms).contains(&updated)
            || wallet.int_field("makerCommission")? != cfg.fee_bps.0
            || wallet.int_field("takerCommission")? != cfg.fee_bps.0
            || [
                "openOrdersComplete",
                "openOrderCount",
                "historyFromId",
                "tradeCounts",
                "nextCursor",
            ]
            .iter()
            .any(|k| wallet.get(k).is_some())
        {
            return Err(unavailable());
        }
        let opens = read(get("/api/v3/openOrders"))?;
        if !rows(&read(get("/api/v3/openOrderList"))?)?.is_empty() {
            return Err(unavailable());
        }
        let indexes = read_indexes(
            client.scope.instruments.iter().map(|s| s.as_str()),
            &mut read,
        )?;
        for symbol in &client.scope.instruments {
            let commission = read(BinanceTransport::commission_request(symbol))?;
            independent_spot::check_fee_scope(symbol, &commission, self.uid)?;
            verify_commission(&commission, cfg.fee_bps.0)?;
        }
        let closing = read(get("/api/v3/openOrders"))?;
        if !rows(&read(get("/api/v3/openOrderList"))?)?.is_empty()
            || read(get("/api/v3/account"))? != wallet
        {
            return Err(unavailable());
        }
        let origin = independent_spot::writer_origin(cfg, native, client, self.uid)?;
        if !Arc::ptr_eq(&origin, &self.origin) {
            return Err(unavailable());
        }
        check_index_scope(&origin.symbols, &indexes)?;
        let mut pending = stable_opens(&opens, &closing)?;
        let mut executions = BTreeMap::new();
        let mut bases = BTreeMap::new();
        for (symbol, orders, trades) in &indexes {
            let base = if *symbol == cfg.instrument {
                cfg.base.as_str()
            } else {
                cfg.spot_instruments
                    .get(*symbol)
                    .ok_or_else(unavailable)?
                    .0
                    .as_str()
            };
            bases.insert(*symbol, base);
            for page in orders.iter().chain(trades) {
                for row in rows(page)? {
                    check_row(row, self.uid, self.origin.first_ms)?;
                }
            }
            executions.extend(reconcile_profile(
                orders,
                trades,
                &cfg.quote,
                updated,
                &mut pending,
                Some(base),
            )?);
        }
        if !pending.is_empty() {
            return Err(unavailable());
        }
        // Check the independent inventory as well as the current Journal.
        // A missing pre-existing terminal may have no visible wallet effect.
        for ((symbol, id), (client_id, trade_ids)) in &origin.prior {
            let item = executions
                .get(&(symbol.clone(), id.to_string()))
                .ok_or_else(unavailable)?;
            check_opening_order(item, client_id, trade_ids)?;
        }
        verify_entries(self.local.iter(), executions, true)?;
        let balances = check_balances(&self.expected, &cfg.quote, &bases, &wallet, &opens)?;
        let mut symbols = Json::object();
        let mut counts = Json::object();
        let mut history = Vec::new();
        // Normalize only after all three sources agree. The receipt binds
        // the derived evidence, not any asserted peer page count.
        let envelope = Json::object()
            .set("uid", Json::int(self.uid))
            .set("updateTime", Json::int(wallet_read_ms))
            .set("nextCursor", Json::Null);
        for (symbol, orders, trades) in indexes {
            let mut executions = Vec::new();
            for page in &trades {
                for trade in rows(page)? {
                    executions.push(fields(
                        trade,
                        &[
                            "symbol",
                            "id",
                            "orderId",
                            "price",
                            "qty",
                            "quoteQty",
                            "commission",
                            "commissionAsset",
                            "time",
                            "isBuyer",
                        ],
                    ));
                }
            }
            counts = counts.set(symbol, Json::int(executions.len() as i64));
            history.push(
                envelope
                    .clone()
                    .set("symbol", Json::str(symbol))
                    .set("fromId", Json::int(0))
                    .set("limit", Json::int(4000))
                    .set("trades", Json::array(executions)),
            );
            symbols = symbols.set(
                symbol,
                Json::object()
                    .set("allOrders", Json::array(orders))
                    .set("myTrades", Json::array(trades)),
            );
        }
        let inventory: Vec<_> = rows(&opens)?
            .iter()
            .map(|order| {
                fields(
                    order,
                    &[
                        "symbol",
                        "orderId",
                        "price",
                        "origQty",
                        "executedQty",
                        "status",
                        "orderListId",
                        "side",
                        "type",
                        "timeInForce",
                        "updateTime",
                        "clientOrderId",
                        "origClientOrderId",
                    ],
                )
            })
            .collect();
        let statement = envelope
            .set("accountType", Json::str("SPOT"))
            .set("balances", balances.clone())
            .set("makerCommission", Json::int(cfg.fee_bps.0))
            .set("takerCommission", Json::int(cfg.fee_bps.0))
            .set("openOrdersComplete", Json::Bool(true))
            .set("openOrderCount", Json::int(inventory.len() as i64))
            .set("historyFromId", Json::int(0))
            .set("tradeCounts", counts);
        let scan = SpotInventoryScan {
            account: client.scope.account.clone(),
            venue: client.scope.venue.clone(),
            native_uid: self.uid,
            wallet: statement.clone(),
            after: Some(statement),
            pages: vec![SpotInventoryPage {
                cursor: None,
                next_cursor: None,
                observed_ms: wallet_read_ms,
                orders: inventory,
            }],
        };
        let cut = IndependentSpotEvidence::new_bounded(
            scan,
            history.clone(),
            binding,
            head,
            observed.clone(),
        )?;
        let commitment = cut.native_commitment(revision, lane);
        let cut = cut.with_native_identity(revision, lane, binding, commitment)?;
        current()?;
        let coverage = Json::object()
            .set("orders", opens)
            .set("native_symbols", symbols);
        Ok((cut, coverage, history, balances))
    }
}

// A single authenticated symbol is complete only when both native indexes
// supplied pages for that exact scope. An empty terminal page still counts.
fn check_index_scope(scope: &BTreeSet<InstrumentId>, indexes: &[IndexPages<'_>]) -> Result<()> {
    if scope.is_empty()
        || !scope
            .iter()
            .map(InstrumentId::as_str)
            .eq(indexes.iter().map(|v| v.0))
        || indexes
            .iter()
            .any(|(_, orders, trades)| orders.is_empty() || trades.is_empty())
    {
        return Err(unavailable());
    }
    Ok(())
}

fn check_row(row: &Json, uid: i64, first_ms: i64) -> Result<()> {
    if (row.get("uid").is_some() && row.int_field("uid")? != uid)
        || row.int_field("time")? < first_ms
        || ["usedSor", "isIsolated", "commissionPending"]
            .iter()
            .any(|k| row.get(k).is_some() && row.bool_field(k) != Ok(false))
        || ["icebergQty", "stopPrice", "origQuoteOrderQty"]
            .iter()
            .any(|k| row.get(k).is_some() && decimal(row, k) != Ok(Cash::ZERO))
    {
        return Err(unavailable());
    }
    Ok(())
}

// A verified opening can include working orders. Keep every opening trade.
// Later partial fills must also agree with the retained Journal in verify_entries,
// which rejects any execution remaining after that exact identity join.
fn check_opening_order(item: &Execution<'_>, client: &str, trades: &BTreeSet<i64>) -> Result<()> {
    if item.order.str_field("clientOrderId")? != client
        || trades
            .iter()
            .any(|id| !item.trades.contains_key(&id.to_string()))
    {
        return Err(unavailable());
    }
    Ok(())
}

// Reject aliases reused by a different order anywhere on this account,
// including a terminal row on a different symbol. A matching name alone
// cannot promote an anonymous order to an acknowledged local obligation.
pub(super) fn aliases(native: &BTreeMap<Key, Execution<'_>>) -> Result<BTreeSet<String>> {
    let mut aliases = BTreeSet::new();
    for item in native.values() {
        let mut names = BTreeSet::new();
        for field in ["clientOrderId", "origClientOrderId"] {
            if !matches!(item.order.get(field), None | Some(Json::Null)) {
                names.insert(item.order.str_field(field)?);
            }
            for trade in item.trades.values() {
                if trade.get(field).is_some()
                    && trade.str_field(field)? != item.order.str_field("clientOrderId")?
                {
                    return Err(unavailable());
                }
            }
        }
        for name in names {
            if name.is_empty()
                || !name.is_ascii()
                || name.len() > myrmeon_core::ids::CLIENT_ORDER_ID_MAX_LEN
                || !aliases.insert(name.to_owned())
            {
                return Err(unavailable());
            }
        }
    }
    Ok(aliases)
}

// An installed sibling still owns its reservation. A sealed no-send owns
// none. Neither may have a transport attempt or a native identity.
pub(super) fn check_unsent(local: &OrderEntry, aliases: &BTreeSet<String>) -> Result<()> {
    if local.writer_started
        || local.handed_off
        || local.attempt_id.is_some()
        || local.cancel_attempt.is_some()
        || local.cancel_transport.is_some()
        || local.venue_order_id.is_some()
        || !local.fills.is_empty()
        || !local.filled_qty.is_zero()
        || !local.fees.is_zero()
        || !local.reserved_fee.is_zero()
        || aliases.contains(local.client_order_id.as_str())
        || (local.state == OrderState::ProvenNotSent
            && (!local.reserved_cash.is_zero() || !local.reserved_qty.is_zero()))
    {
        return Err(unavailable());
    }
    Ok(())
}

// Only validated open LIMIT GTC rows reach this point. Venue locks reflect
// remaining principal. The Journal also reserves fees and possible additional
// anonymous obligations. Core checks those separately against the same totals.
fn check_balances(
    expected: &BTreeMap<String, Cash>,
    quote: &str,
    bases: &BTreeMap<&str, &str>,
    wallet: &Json,
    opens: &Json,
) -> Result<Json> {
    let mut locks = BTreeMap::<&str, Cash>::new();
    for order in rows(opens)? {
        let base = *bases
            .get(order.str_field("symbol")?)
            .ok_or_else(unavailable)?;
        let left = decimal(order, "origQty")?.checked_sub(decimal(order, "executedQty")?)?;
        if !left.is_positive() {
            return Err(unavailable());
        }
        let (asset, held) = match order.str_field("side")? {
            "BUY" => (
                quote,
                Price::parse(order.str_field("price")?)?.mul_qty_ceil(left.to_qty()?)?,
            ),
            "SELL" => (base, left),
            _ => return Err(unavailable()),
        };
        let locked = locks.entry(asset).or_default();
        *locked = locked.checked_add(held)?;
    }
    let mut seen = BTreeSet::new();
    let mut balances = Vec::new();
    for row in rows(wallet.get("balances").ok_or_else(unavailable)?)? {
        let asset = row.str_field("asset")?;
        let free = decimal(row, "free")?;
        let held = decimal(row, "locked")?;
        if !seen.insert(asset)
            || free.is_negative()
            || held.is_negative()
            || held != locks.remove(asset).unwrap_or_default()
        {
            return Err(unavailable());
        }
        match expected.get(asset) {
            Some(total) if free.checked_add(held)? == *total => balances.push(row.clone()),
            None if free.is_zero() && held.is_zero() => (),
            _ => return Err(unavailable()),
        }
    }
    if balances.len() != expected.len() || !locks.is_empty() {
        return Err(unavailable());
    }
    Ok(Json::array(balances))
}

fn fields(row: &Json, keys: &[&str]) -> Json {
    keys.iter()
        .fold(Json::object(), |out, &name| match row.get(name) {
            Some(value) => out.set(name, value.clone()),
            None => out,
        })
}

fn verify_commission(row: &Json, bps: i64) -> Result<()> {
    if !(1..10_000).contains(&bps) {
        return Err(unavailable());
    }
    let expected = Cash::from_raw(i128::from(bps) * (SCALE / 10_000));
    let standard = row.get("standardCommission").ok_or_else(unavailable)?;
    for role in ["maker", "taker"] {
        for side in ["buyer", "seller"] {
            let base = decimal(standard, role)?;
            let surcharge = decimal(standard, side)?;
            if base.is_negative()
                || surcharge.is_negative()
                || base.checked_add(surcharge)? != expected
            {
                return Err(unavailable());
            }
        }
    }
    for category in ["taxCommission", "specialCommission"] {
        let charges = row.get(category).ok_or_else(unavailable)?;
        for field in ["maker", "taker", "buyer", "seller"] {
            if !decimal(charges, field)?.is_zero() {
                return Err(unavailable());
            }
        }
    }
    Ok(())
}

#[test]
fn native_commission_requires_both_sides_and_all_surcharges() {
    let zero = Json::parse(r#"{"maker":"0","taker":"0","buyer":"0","seller":"0"}"#).unwrap();
    let standard = zero
        .clone()
        .set("maker", Json::str("0.001"))
        .set("taker", Json::str("0.001"));
    let fee = Json::object()
        .set("standardCommission", standard.clone())
        .set("taxCommission", zero.clone())
        .set("specialCommission", zero.clone());
    assert!(verify_commission(&fee, 10).is_ok());
    assert!(verify_commission(&fee, 11).is_err());
    for (name, base) in [
        ("standardCommission", standard),
        ("taxCommission", zero.clone()),
        ("specialCommission", zero),
    ] {
        let changed = fee
            .clone()
            .set(name, base.set("seller", Json::str("0.0001")));
        assert!(verify_commission(&changed, 10).is_err());
        assert!(verify_commission(&fee.clone().set(name, Json::Null), 10).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use myrmeon_core::ids::{LogicalOrderId, SendAttemptId, StrategyId};
    use myrmeon_core::native_order::NativeOrder;
    use myrmeon_core::oms::FillRecord;

    #[test]
    fn bounded_history_singleton_cannot_mask_missing_pages() {
        let btc = InstrumentId::new("BTCUSDT").unwrap();
        let eth = InstrumentId::new("ETHUSDT").unwrap();
        let one = BTreeSet::from([btc.clone()]);
        let both = BTreeSet::from([btc, eth]);
        let pages = || vec![Json::array(vec![])];
        let single = [("BTCUSDT", pages(), pages())];
        assert!(check_index_scope(&one, &single).is_ok());
        assert!(check_index_scope(&both, &single).is_err());
        for (orders, trades, ok) in [
            (vec![], pages(), false),
            (pages(), vec![], false),
            (pages(), pages(), true),
        ] {
            let indexes = [single[0].clone(), ("ETHUSDT", orders, trades)];
            assert_eq!(check_index_scope(&both, &indexes).is_ok(), ok);
        }
        let row = Json::object()
            .set("time", Json::int(102))
            .set("uid", Json::int(17));
        assert!(check_row(&row, 17, 102).is_ok());
        assert!(check_row(&row, 18, 102).is_err());
        assert!(check_row(&row, 17, 103).is_err());
        assert!(check_row(&row.set("commissionPending", Json::Bool(true)), 17, 102).is_err());
    }

    #[test]
    fn bounded_history_wallet_uses_exact_remaining_locks_per_asset() {
        let assets = BTreeMap::from([
            ("BTC".to_owned(), Cash::parse("0.09").unwrap()),
            ("ETH".to_owned(), Cash::parse("1").unwrap()),
            ("USDT".to_owned(), Cash::parse("100").unwrap()),
        ]);
        let symbols = BTreeMap::from([("BTCUSDT", "BTC"), ("ETHUSDT", "ETH")]);
        let orders = Json::parse(r#"[
            {"symbol":"BTCUSDT","side":"BUY","price":"100","origQty":"0.1","executedQty":"0"},
            {"symbol":"BTCUSDT","side":"BUY","price":"100","origQty":"0.1","executedQty":"0"},
            {"symbol":"BTCUSDT","side":"SELL","price":"105","origQty":"0.04","executedQty":"0.01"},
            {"symbol":"ETHUSDT","side":"SELL","price":"40","origQty":"0.2","executedQty":"0"},
            {"symbol":"ETHUSDT","side":"BUY","price":"10.1","origQty":"0.10000001","executedQty":"0.1"}
        ]"#).unwrap();
        let check = |b: &str, e: &str, q: &str| {
            let mut balances = Vec::new();
            for (asset, lock) in [("BTC", b), ("ETH", e), ("USDT", q)] {
                let free = assets[asset]
                    .checked_sub(Cash::parse(lock).unwrap())
                    .unwrap();
                balances.push(
                    Json::object()
                        .set("asset", Json::str(asset))
                        .set("free", Json::str(free.to_canonical()))
                        .set("locked", Json::str(lock)),
                );
            }
            let wallet = Json::object().set("balances", Json::array(balances));
            check_balances(&assets, "USDT", &symbols, &wallet, &orders)
        };
        assert!(check("0.03", "0.2", "20.00000011").is_ok());
        assert!(check("0.04", "0.2", "20.00000011").is_err());
        assert!(check("0.03", "0", "20.00000011").is_err());
        assert!(check("0.03", "0.2", "20.00000010").is_err());
        assert!(check("0.03", "0.2", "20.02000011").is_err());
    }

    fn local(ordinal: u64) -> OrderEntry {
        let mut local = OrderEntry::install(
            LogicalOrderId(Digest::of(&ordinal.to_be_bytes())),
            ClientOrderId::new("book", ordinal).unwrap(),
            StrategyId::new("C").unwrap(),
            VenueId::new("binance").unwrap(),
            InstrumentId::new("BTCUSDT").unwrap(),
            Product::Spot,
            Side::Buy,
            Price::parse("100").unwrap(),
            Cash::parse("0.1").unwrap(),
            Cash::parse("10.01").unwrap(),
            Cash::ZERO,
            1,
            i64::MAX,
            1,
        );
        local.native_order = Some(NativeOrder {
            order_type: "LIMIT".into(),
            time_in_force: Some("GTC".into()),
            ..Default::default()
        });
        local
    }

    fn bid(id: i64, name: &str) -> Json {
        Json::parse(
            r#"{"symbol":"BTCUSDT","side":"BUY","price":"100","origQty":"0.1",
            "executedQty":"0","cummulativeQuoteQty":"0","status":"NEW","orderListId":-1,
            "time":100,"updateTime":104,"type":"LIMIT","timeInForce":"GTC"}"#,
        )
        .unwrap()
        .set("clientOrderId", Json::str(name))
        .set("orderId", Json::int(id))
    }

    fn verify(local: &[OrderEntry], history: Vec<Json>, trades: Vec<Json>) -> Result<()> {
        let opens = Json::array(
            history
                .iter()
                .filter(|r| matches!(r.str_field("status"), Ok("NEW" | "PARTIALLY_FILLED")))
                .cloned()
                .collect(),
        );
        let mut active = stable_opens(&opens, &opens)?;
        let orders = [Json::array(history)];
        let fills = [Json::array(trades)];
        let index = reconcile_profile(&orders, &fills, "USDT", 105, &mut active, Some("BTC"))?;
        assert!(active.is_empty());
        verify_entries(local.iter(), index, true)
    }

    #[test]
    fn bounded_history_rejects_aliases_and_inflight_siblings() {
        let mut entries = [local(1), local(2), local(3)];
        for order in &mut entries[..2] {
            order.state = OrderState::Unknown;
            order.handed_off = true;
            order.writer_started = true;
            order.attempt_id = Some(SendAttemptId(order.id.0));
        }
        let a = bid(701, "external-a");
        let b = bid(702, "external-b");
        let check = |entries: &[OrderEntry], b: Json| verify(entries, vec![a.clone(), b], vec![]);
        assert!(check(&entries, b.clone()).is_ok());
        assert!(verify(&entries, vec![a.clone()], vec![]).is_err());
        assert!(check(&entries, b.clone().set("side", Json::str("SELL"))).is_err());
        assert!(check(&entries, bid(702, "external-a")).is_err());
        assert!(check(&entries, bid(702, "book-1")).is_err());
        assert!(check(&entries, bid(702, "book-3")).is_err());
        entries[2].attempt_id = Some(SendAttemptId(Digest::of(b"attempt")));
        assert!(check(&entries, b.clone()).is_err());
        entries[2] = local(3);
        entries[2].writer_started = true;
        assert!(check(&entries, b.clone()).is_err());
        entries[2] = local(3);
        entries[2].state = OrderState::ProvenNotSent;
        entries[2].reserved_cash = Cash::ZERO;
        assert!(check(&entries, b.clone()).is_ok());
        let remote = bid(703, "external-c")
            .set("symbol", Json::str("ETHUSDT"))
            .set("origClientOrderId", Json::str("book-3"));
        assert!(verify(&entries, vec![a, b, remote], vec![]).is_err());
    }

    #[test]
    fn bounded_history_requires_exact_partial_sale_and_ioc_fees() {
        let mut order = local(3);
        order.state = OrderState::PartiallyFilled;
        order.side = Side::Sell;
        order.venue_order_id = Some("703".into());
        order.filled_qty = Cash::parse("0.03").unwrap();
        order.fees = Cash::parse("0.003").unwrap();
        order.reserved_cash = Cash::ZERO;
        order.reserved_qty = Cash::parse("0.07").unwrap();
        order.writer_started = true;
        order.handed_off = true;
        order.attempt_id = Some(SendAttemptId(order.id.0));
        order.fills.push(FillRecord {
            claim_position: None,
            gross_quote: Some(Cash::parse("3").unwrap()),
            native_trade_id: "800".into(),
            fill_digest: Digest::of(b"fill"),
            qty: order.filled_qty,
            price: order.price,
            fee: order.fees,
            fee_asset: AssetId::new("USDT").unwrap(),
            at_ns: 102_000_000,
            order_transaction_ns: None,
            trade_occurrence_ns: Some(102_000_000),
            venue_order_id: "703".into(),
            source_report_digest: Digest::of(b"report"),
        });
        let row = bid(703, "book-3")
            .set("side", Json::str("SELL"))
            .set("status", Json::str("PARTIALLY_FILLED"))
            .set("executedQty", Json::str("0.03"))
            .set("cummulativeQuoteQty", Json::str("3"));
        let trade = Json::parse(
            r#"{"symbol":"BTCUSDT","orderId":703,"id":800,"isBuyer":false,
            "qty":"0.03","price":"100","quoteQty":"3","time":102,"commission":"0.003",
            "commissionAsset":"USDT"}"#,
        )
        .unwrap();
        let check = |local: &OrderEntry, row: Json, trade: Json| {
            verify(std::slice::from_ref(local), vec![row], vec![trade])
        };
        assert!(check(&order, row.clone(), trade.clone()).is_ok());
        let execution = Execution {
            order: &row,
            trades: BTreeMap::from([("800".into(), &trade)]),
            filled: order.filled_qty,
            gross: Cash::parse("3").unwrap(),
        };
        assert!(check_opening_order(&execution, "book-3", &BTreeSet::new()).is_ok());
        assert!(check_opening_order(&execution, "book-3", &BTreeSet::from([800])).is_ok());
        assert!(check_opening_order(&execution, "book-3", &BTreeSet::from([799])).is_err());
        assert!(check_opening_order(&execution, "book-1", &BTreeSet::new()).is_err());
        assert!(check(
            &order,
            row.clone(),
            trade.clone().set("clientOrderId", Json::str("book-2"))
        )
        .is_err());
        assert!(verify(&[], vec![row.clone()], vec![trade.clone()]).is_err());
        assert!(check(
            &order,
            row.clone().set("clientOrderId", Json::str("alien")),
            trade.clone()
        )
        .is_err());
        assert!(check(
            &order,
            row.clone(),
            trade.clone().set("commission", Json::str("0"))
        )
        .is_err());
        let expired = row
            .set("timeInForce", Json::str("IOC"))
            .set("status", Json::str("EXPIRED"));
        order.state = OrderState::Expired;
        order.terminal_cumulative_qty = Some(order.filled_qty);
        order.reserved_qty = Cash::ZERO;
        assert!(check(&order, expired.clone(), trade.clone()).is_err());
        order.native_order = None;
        assert!(check(&order, expired, trade).is_ok());
    }
}
