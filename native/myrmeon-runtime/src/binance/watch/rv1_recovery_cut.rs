//! Leased recovery observation only. The caller verifies the prior writer's
//! zero watermark and supplies a statement digest sealed outside this read.
use super::*;
use myrmeon_core::core::{SpotInventoryPage, SpotInventoryScan};
use myrmeon_core::ids::Mode;

const UID: i64 = 7819;

fn flatten(pages: Vec<Json>) -> Result<Json> {
    let mut flat = Vec::new();
    for page in pages {
        let Json::Array(entries) = page else {
            return Err(unavailable());
        };
        flat.extend(entries);
    }
    Ok(Json::array(flat))
}

// Match every open native key exactly once. Only absent fields can be
// supplied from allOrders. A present null or a different value must fail.
// Return the verified full rows for reconcile, leaving the raw scan intact.
fn matched_opens<'a>(
    history: &'a [IndexPages<'_>],
    mut observed: BTreeMap<Key, &Json>,
) -> Result<BTreeMap<Key, &'a Json>> {
    let mut matched = BTreeMap::new();
    for (_, orders, _) in history {
        for page in orders {
            for order in rows(page)? {
                if !matches!(order.str_field("status")?, "NEW" | "PARTIALLY_FILLED") {
                    continue;
                }
                let id = key(order)?;
                let mut row = observed.remove(&id).ok_or_else(unavailable)?.clone();
                for field in ["time", "cummulativeQuoteQty"] {
                    if row.get(field).is_none() {
                        row = row.set(field, order.get(field).ok_or_else(unavailable)?.clone());
                    }
                }
                if &row != order {
                    return Err(unavailable());
                }
                matched.insert(id, order);
            }
        }
    }
    if !observed.is_empty() {
        return Err(unavailable());
    }
    Ok(matched)
}

impl BinanceTransport {
    pub(crate) fn leased_rv1_cut(
        config: &ServiceConfig,
        core: &EconomicCore,
        pin: Digest,
    ) -> Result<(SpotInventoryScan, Json)> {
        // connect itself queries account identity. Reject other targets first.
        require_opening(core, pin)?;
        let native = config.binance.as_ref().ok_or_else(unavailable)?;
        if config.mode != Mode::LiveControlled
            || config.product != Product::Spot
            || config.account != "synthetic"
            || config.venue_name != "binance"
            || native.credential.is_none()
            || native.fixture_credentials.is_some()
            || !matches!(&native.endpoint, Endpoint::Local(addr, _) if addr.ip().is_loopback())
        {
            return Err(unavailable());
        }
        let client = Self::connect(config, native, Arc::new(|_| true), true, false)?;
        if requires_history_check(&client, config, core)
            || client
                .credential
                .as_ref()
                .is_none_or(|lease| lease.can_write)
        {
            return Err(unavailable());
        }
        client
            .credential
            .as_ref()
            .ok_or_else(unavailable)?
            .require_scope("7819")?;
        let wallet = independent_spot::read(&client, get("/api/v3/account"))?;
        let opens = independent_spot::read(&client, get("/api/v3/openOrders"))?;
        read_cut(&client, core, &wallet, &opens, pin)
    }
}

fn require_opening(core: &EconomicCore, statement_pin: Digest) -> Result<()> {
    let config = core.config();
    if statement_pin == Digest::ZERO
        || core.seq() != 0
        || core.financial_revision() != 0
        || core.last_event_id().is_some()
        || core.client_range_head().is_some()
        || core.client_range_pending()
        || core.next_client_ordinal() != config.next_client_ordinal
        || core.orders().next().is_some()
        || core.archived_order_count() != 0
        || core.last_spot_inventory().is_some()
        || core.has_unresolved_settlement()
        || core.capital().confirmed_grant().is_some()
        || core.pending_capital_receipt().is_some()
    {
        return Err(unavailable());
    }
    Ok(())
}

// The opening pair must be the account-wide GETs from this recovery probe.
// Never derive a pin from a reply or use local identities as query filters.
pub(in crate::binance::watch) fn read_cut(
    client: &Client,
    core: &EconomicCore,
    wallet: &Json,
    opens: &Json,
    statement_pin: Digest,
) -> Result<(SpotInventoryScan, Json)> {
    let scope = &client.scope;
    let config = core.config();
    let domain = &config.descriptor;
    let lease = client.credential.as_ref().ok_or_else(unavailable)?;
    lease.require_scope("7819")?;
    if scope.live
        || scope.account.as_str() != "synthetic"
        || scope.venue.as_str() != "binance"
        || scope.product != Product::Spot
        || !matches!(client.http.target, wire::Target::Controlled(addr) if addr.ip().is_loopback())
        || domain.mode != Mode::LiveControlled
        || domain.account != scope.account
        || domain.venue != scope.venue
        || domain.product != scope.product
        || config.quote != scope.quote
    {
        return Err(unavailable());
    }
    require_opening(core, statement_pin)?;

    let instruments = scope.symbols()?;
    let observed_ms = wallet.int_field("updateTime")?;
    if instruments.len() != 1 + core.additional_instrument_bases().count()
        || instruments
            .iter()
            .any(|s| core.instrument_base(s).is_none())
        || observed_ms <= 0
        || wallet.int_field("uid")? != UID
        || wallet.str_field("accountType")? != "SPOT"
        || wallet.get("nextCursor") != Some(&Json::Null)
        || !wallet.bool_field("openOrdersComplete")?
        || wallet.uint_field::<usize>("openOrderCount")? != rows(opens)?.len()
    {
        return Err(unavailable());
    }

    let mut read = |req| independent_spot::read(client, req);
    let history = read_indexes(instruments.iter().map(|s| s.as_str()), &mut read)?;
    let closing = read(get("/api/v3/openOrders"))?;
    let after = read(get("/api/v3/account"))?;
    if wallet != &after || scope.symbols()? != instruments {
        return Err(unavailable());
    }
    let mut open = matched_opens(&history, stable_opens(opens, &closing)?)?;
    for (_, orders, trades) in &history {
        for page in orders.iter().chain(trades) {
            for row in rows(page)? {
                if row.get("uid").is_some() && row.int_field("uid")? != UID {
                    return Err(unavailable());
                }
            }
        }
        reconcile(
            orders,
            trades,
            config.quote.as_str(),
            observed_ms,
            &mut open,
        )?;
    }
    if !open.is_empty() {
        return Err(unavailable());
    }
    let mut symbols = Json::object();
    for (symbol, orders, trades) in history {
        symbols = symbols.set(
            symbol,
            Json::object()
                .set("allOrders", flatten(orders)?)
                .set("myTrades", flatten(trades)?),
        );
    }
    let scan = SpotInventoryScan {
        account: scope.account.clone(),
        venue: scope.venue.clone(),
        native_uid: UID,
        wallet: wallet.clone(),
        after: Some(after),
        pages: vec![SpotInventoryPage {
            cursor: None,
            next_cursor: None,
            observed_ms,
            orders: rows(opens)?.clone(),
        }],
    };
    let statement = scan.controlled_statement(symbols)?;
    let binding = statement.get("scope").ok_or_else(unavailable)?;
    if binding.int_field("native_account_uid")? != UID {
        return Err(unavailable());
    }
    if Digest::of_json(&statement) != statement_pin {
        return Err(EconError::Conflict {
            what: "controlled Spot statement commitment mismatch",
        });
    }
    Ok((scan, statement))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rv1_open_set_allows_only_two_omissions() {
        let sparse =
            Json::parse(r#"{"symbol":"BTCUSDT","orderId":701,"status":"NEW","price":"100"}"#)
                .unwrap();
        let full = sparse
            .clone()
            .set("time", Json::int(9))
            .set("cummulativeQuoteQty", Json::str("0"));
        let history = [("BTCUSDT", vec![Json::array(vec![full.clone()])], vec![])];
        let agrees = |rows: Vec<Json>| {
            let page = Json::array(rows);
            let open = stable_opens(&page, &page).unwrap();
            matched_opens(&history, open).is_ok_and(|m| m.get(&key(&full).unwrap()) == Some(&&full))
        };
        for row in [
            full.clone(),
            sparse.clone(),
            sparse.clone().set("time", Json::int(9)),
            sparse.clone().set("cummulativeQuoteQty", Json::str("0")),
        ] {
            assert!(agrees(vec![row]));
        }
        let extra = sparse.clone().set("orderId", Json::int(702));
        assert!(!agrees(vec![]));
        assert!(!agrees(vec![sparse.clone(), extra.clone()]));
        for row in [
            extra,
            sparse.clone().set("symbol", Json::str("ETHUSDT")),
            sparse.clone().set("time", Json::Null),
            sparse.clone().set("cummulativeQuoteQty", Json::str("1")),
            sparse.clone().set("price", Json::str("101")),
            sparse.set("unexpected", Json::Bool(true)),
        ] {
            assert!(!agrees(vec![row]));
        }
    }
}
