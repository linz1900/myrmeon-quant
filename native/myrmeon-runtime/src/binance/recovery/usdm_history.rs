//! Finite loopback USD-M history. Bind the peer index to the test parent's
//! pre-loss execution record, including contracts outside the local book.
//! This comparison can only add refusals. It never installs orders or fills.
use super::*;
use myrmeon_core::Digest;

const ACCOUNT: &str = "/fapi/v3/account";
const LIMIT: usize = 1000;

#[cfg(test)]
mod tests;

fn bad() -> EconError {
    invalid("unverified controlled USD-M history")
}
fn list(doc: &Json) -> Result<&[Json]> {
    doc.as_array()
        .filter(|rows| rows.len() < LIMIT)
        .map(Vec::as_slice)
        .ok_or_else(bad)
}
fn field<'a>(doc: &'a Json, key: &str) -> Result<&'a Json> {
    doc.get(key).ok_or_else(bad)
}
fn get(path: &'static str) -> RequestSpec {
    RequestSpec {
        method: Method::GET,
        path,
        fields: vec![],
    }
}
fn page(path: &'static str, symbol: &str, cursor: &'static str) -> RequestSpec {
    RequestSpec {
        method: Method::GET,
        path,
        fields: vec![
            ("symbol", symbol.into()),
            (cursor, "0".into()),
            ("limit", LIMIT.to_string()),
        ],
    }
}
fn amount(row: &Json, key: &str) -> Result<Cash> {
    Cash::parse(row.str_field(key)?)
}
fn id(row: &Json, key: &str) -> Result<i64> {
    row.int_field(key)
        .and_then(|n| if n > 0 { Ok(n) } else { Err(bad()) })
}

struct Page {
    symbol: String,
    orders: Json,
    trades: Json,
    algos: Option<Json>,
}
struct History {
    orders: usize,
    trades: usize,
    external: Vec<Json>,
}

// The before and after observations must include the same ordered manifest.
// A bounded fixture never treats a full first page as complete.
fn read(mut query: impl FnMut(RequestSpec) -> Result<Json>) -> Result<Vec<Page>> {
    let before = query(get(ACCOUNT))?;
    let manifest = field(&before, "controlledHistory")?;
    manifest.config_fields("controlled USD-M history", &["schema", "symbols"])?;
    let symbols = list(field(manifest, "symbols")?)?;
    let with_algos = match manifest.str_field("schema")? {
        "controlled-usdm-history/1" => false,
        "controlled-usdm-history/2" => true,
        _ => return Err(bad()),
    };
    if !(1..=32).contains(&symbols.len()) {
        return Err(bad());
    }
    let mut pages = BTreeMap::new();
    for row in symbols {
        row.config_fields(
            "controlled contract",
            if with_algos {
                &["symbol", "orders_sha256", "trades_sha256", "algos_sha256"]
            } else {
                &["symbol", "orders_sha256", "trades_sha256"]
            },
        )?;
        let symbol = row.str_field("symbol")?;
        if symbol.is_empty()
            || symbol.len() > 64
            || !symbol
                .bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
            || pages.contains_key(symbol)
        {
            return Err(bad());
        }
        let orders = query(page("/fapi/v1/allOrders", symbol, "orderId"))?;
        let trades = query(page("/fapi/v1/userTrades", symbol, "fromId"))?;
        let algos = if with_algos {
            Some(query(page("/fapi/v1/allAlgoOrders", symbol, "algoId"))?)
        } else {
            None
        };
        pages.insert(
            symbol,
            Page {
                symbol: symbol.into(),
                orders,
                trades,
                algos,
            },
        );
    }
    let open = query(get("/fapi/v1/openOrders"))?;
    let conditional = query(get("/fapi/v1/openAlgoOrders"))?;
    let after = query(get(ACCOUNT))?;
    if before != after || !list(&open)?.is_empty() || !list(&conditional)?.is_empty() {
        return Err(bad());
    }
    for row in symbols {
        let p = pages.get(row.str_field("symbol")?).ok_or_else(bad)?;
        if let Some(algos) = &p.algos {
            if Digest::of_json(algos).hex() != row.str_field("algos_sha256")? {
                return Err(bad());
            }
        }
        if Digest::of_json(&p.orders).hex() != row.str_field("orders_sha256")?
            || Digest::of_json(&p.trades).hex() != row.str_field("trades_sha256")?
        {
            return Err(bad());
        }
    }
    Ok(pages.into_values().collect())
}

// The trusted parent captures each acceptance before the response, including
// lost ACKs. Never learn the expected digest from the recovery peer or Journal.
fn require_custody(pages: &[Page], core: &EconomicCore, scope: &Scope) -> Result<()> {
    let symbols = pages
        .iter()
        .map(|p| {
            let row = Json::object()
                .set("symbol", Json::str(&p.symbol))
                .set("orders_sha256", Json::str(Digest::of_json(&p.orders).hex()))
                .set("trades_sha256", Json::str(Digest::of_json(&p.trades).hex()));
            match &p.algos {
                Some(a) => row.set("algos_sha256", Json::str(Digest::of_json(a).hex())),
                None => row,
            }
        })
        .collect();
    let schema = if pages.first().ok_or_else(bad)?.algos.is_some() {
        "controlled-usdm-executions/2"
    } else {
        "controlled-usdm-executions/1"
    };
    let config = core.config();
    let original = Json::object()
        .set("schema", Json::str(schema))
        .set("venue", Json::str(scope.venue.as_str()))
        .set("account", Json::str(scope.account.as_str()))
        .set("quote", Json::str(scope.quote.as_str()))
        .set(
            "risk_domain",
            Json::str(config.descriptor.risk_domain.as_str()),
        )
        .set("logical_run", Json::str(config.logical_run.as_str()))
        .set("symbols", Json::array(symbols));
    let pin = std::env::var("MYRMEON_RV1_USDM_EXECUTIONS").map_err(|_| bad())?;
    if pin != Digest::of_json(&original).hex() {
        return Err(bad());
    }
    Ok(())
}

// A terminal child is a distinct exchange order. Only a pinned, triggered
// parent can connect its numeric identity to an existing algorithmic order.
fn child_links(page: &Page) -> Result<BTreeMap<i64, &Json>> {
    let mut children = BTreeMap::new();
    let Some(algos) = &page.algos else {
        return Ok(children);
    };
    let mut last = 0;
    for parent in list(algos)? {
        let algo = id(parent, "algoId")?;
        let raw = parent.str_field("actualOrderId")?;
        let child = raw.parse::<i64>().map_err(|_| bad())?;
        if algo <= last
            || child <= 0
            || child.to_string() != raw
            || parent.str_field("symbol")? != page.symbol
            || parent.str_field("algoStatus")? != "TRIGGERED"
            || parent.str_field("algoType")? != "CONDITIONAL"
            || parent.str_field("orderType")? != "STOP_MARKET"
            || parent.str_field("positionSide")? != "BOTH"
            || parent.str_field("timeInForce")? != "GTC"
            || parent.str_field("clientAlgoId")?.is_empty()
            || !parent.bool_field("closePosition")?
            || parent.bool_field("reduceOnly")?
            || !amount(parent, "price")?.is_zero()
            || !amount(parent, "quantity")?.is_zero()
            || !amount(parent, "triggerPrice")?.is_positive()
            || children.insert(child, parent).is_some()
        {
            return Err(bad());
        }
        last = algo;
    }
    Ok(children)
}

fn verify(pages: &[Page], core: &EconomicCore, scope: &Scope) -> Result<History> {
    if scope
        .symbols()?
        .iter()
        .any(|s| !pages.iter().any(|p| p.symbol == s.as_str()))
    {
        return Err(bad());
    }
    let mut local = BTreeMap::new();
    for (_, order) in core.orders() {
        if order.product != Product::Perpetual || order.venue != scope.venue {
            return Err(bad());
        }
        let Some(native) = order.venue_order_id.as_deref() else {
            if !order.fills.is_empty() || !order.filled_qty.is_zero() {
                return Err(bad());
            }
            continue;
        };
        if local
            .insert(
                (order.instrument.as_str().to_owned(), native.to_owned()),
                order,
            )
            .is_some()
        {
            return Err(bad());
        }
    }
    let mut result = History {
        orders: 0,
        trades: 0,
        external: Vec::new(),
    };
    for p in pages {
        let symbol = p.symbol.as_str();
        let mut children = child_links(p)?;
        let mut fills: BTreeMap<i64, Vec<&Json>> = BTreeMap::new();
        let mut last = 0;
        for f in list(&p.trades)? {
            let trade = id(f, "id")?;
            if trade <= last
                || f.str_field("symbol")? != symbol
                || f.str_field("positionSide")? != "BOTH"
                || !amount(f, "qty")?.is_positive()
                || !amount(f, "price")?.is_positive()
                || amount(f, "commission")?.is_negative()
                || f.str_field("commissionAsset")? != scope.quote.as_str()
            {
                return Err(bad());
            }
            last = trade;
            fills.entry(id(f, "orderId")?).or_default().push(f);
            result.trades += 1;
        }
        let mut last = 0;
        for row in list(&p.orders)? {
            let order_id = id(row, "orderId")?;
            let parent = children.remove(&order_id);
            let native = match parent {
                Some(a) => format!("algo:{}", id(a, "algoId")?),
                None => order_id.to_string(),
            };
            let qty = amount(row, "origQty")?;
            let executed = amount(row, "executedQty")?;
            let price = Price::parse(row.str_field("price")?)?;
            let side = row.str_field("side")?;
            let status = row.str_field("status")?;
            let client = row.str_field("clientOrderId")?;
            let reduced = row.bool_field("reduceOnly")?;
            let market = p.algos.is_some() && row.str_field("type")? == "MARKET";
            let known = local.remove(&(symbol.to_owned(), native.clone()));
            if market {
                if row.str_field("timeInForce")? != "GTC" || !price.is_zero() {
                    return Err(bad());
                }
                // A canceled MARKET is admissible only for a linked, locally
                // settled close. The independent catalog proves the child and
                // its trades. The operator receipt proves the original attempt.
                if status != "FILLED"
                    && (status != "CANCELED"
                        || parent.is_none()
                        || !executed.is_positive()
                        || executed >= qty
                        || known.and_then(|o| core.terminal_operator_cancel_sequence(&o.id)).is_none())
                {
                    return Err(bad());
                }
            } else if row.str_field("type")? != "LIMIT"
                || row.str_field("timeInForce")? != "IOC"
                || !price.is_positive()
            {
                return Err(bad());
            }
            if let Some(a) = parent {
                if !market || !reduced || a.str_field("side")? != side {
                    return Err(bad());
                }
            }
            if order_id <= last
                || row.str_field("symbol")? != symbol
                || row.str_field("positionSide")? != "BOTH"
                || !matches!(side, "BUY" | "SELL")
                || client.is_empty()
                || !qty.is_positive()
                || executed.is_negative()
                || executed > qty
                || !matches!(status, "FILLED" | "CANCELED" | "EXPIRED")
                || (status == "FILLED") != (executed == qty)
            {
                return Err(bad());
            }
            last = order_id;
            let trades = fills.remove(&order_id).unwrap_or_default();
            if let Some(o) = known {
                let terms =
                    OrderTerms::new(o.product, o.side, o.reduce_only, o.native_order.clone())?;
                if let Some(a) = parent {
                    let tracked = recovery_tracker(scope, o)?;
                    let (_, child) = tracked.algo_link(a)?;
                    if child != Some(order_id)
                        || !terms.close_position()
                        || o.close_authority_ref
                            .as_deref()
                            .is_none_or(|v| v.trim().is_empty())
                        || o.close_activation_qty != Some(qty)
                        || o.close_position_discrepancy
                    {
                        return Err(bad());
                    }
                } else {
                    terms.check_echoes(row, false)?;
                    if o.client_order_id.as_str() != client
                        || terms.approved.order_type != row.str_field("type")?
                        || (!market
                            && (terms.approved.time_in_force.as_deref() != Some("IOC")
                                || o.price != price))
                    {
                        return Err(bad());
                    }
                }
                if !terms.matches_position_intent(row, o.reduce_only)
                    || o.side.as_str() != side
                    || o.qty != qty
                    || o.reduce_only != reduced
                    || o.state.as_str() != status
                    || o.filled_qty != executed
                    || o.fills.len() != trades.len()
                {
                    return Err(bad());
                }
            }
            let mut ids = Vec::new();
            let mut total = Cash::ZERO;
            for fill in trades {
                let trade = id(fill, "id")?.to_string();
                let ns = id(fill, "time")?.checked_mul(1_000_000).ok_or_else(bad)?;
                let size = amount(fill, "qty")?;
                let paid = Price::parse(fill.str_field("price")?)?;
                if fill.str_field("side")? != side
                    || fill.bool_field("isBuyer")? != (side == "BUY")
                    || (!market && side == "BUY" && paid > price)
                    || (!market && side == "SELL" && paid < price)
                {
                    return Err(bad());
                }
                if let Some(o) = known {
                    let f = o.has_fill(&trade).ok_or_else(bad)?;
                    if f.venue_order_id != native
                        || f.qty != size
                        || f.price != paid
                        || f.fee != amount(fill, "commission")?
                        || f.fee_asset != scope.quote
                        || f.trade_occurrence_ns.is_some_and(|t| t != ns)
                    {
                        return Err(bad());
                    }
                }
                total = total.checked_add(size)?;
                ids.push(Json::str(trade));
            }
            if total != executed {
                return Err(bad());
            }
            if known.is_none() {
                result.external.push(
                    Json::object()
                        .set("symbol", Json::str(symbol))
                        .set("order_id", Json::str(native))
                        .set("trade_ids", Json::array(ids))
                        .set("disposition", Json::str("EXTERNAL")),
                );
            }
            result.orders += 1;
        }
        if !fills.is_empty() || !children.is_empty() {
            return Err(bad());
        }
    }
    if !local.is_empty() {
        return Err(bad());
    }
    Ok(result)
}

pub(super) fn check(client: &Client, core: &EconomicCore, report: &mut NativeRecoveryReport) {
    let scope = &client.scope;
    let result = if !scope.live && scope.product == Product::Perpetual && !scope.perp_hedge_mode {
        // A point lookup may just have discovered an identity absent from
        // the pre-apply ledger. Preserve its evidence without classifying
        // that row as external or certifying a different enumeration.
        read(|request| client.read_query(request)).and_then(|pages| {
            if !report.orders.is_empty() {
                return Err(bad());
            }
            require_custody(&pages, core, scope)?;
            verify(&pages, core, scope)
        })
    } else {
        Err(bad())
    };
    report.usdm_history = Some(match result {
        Err(_) => {
            report.issues.push("USD_M_HISTORY_UNVERIFIED".into());
            Json::object().set("status", Json::str("UNVERIFIED"))
        }
        Ok(history) => {
            for row in &history.external {
                if let (Ok(symbol), Ok(id)) = (row.str_field("symbol"), row.str_field("order_id")) {
                    report
                        .issues
                        .push(format!("USD_M_EXTERNAL_ORDER {symbol}:{id}"));
                }
            }
            Json::object()
                .set("status", Json::str("OBSERVED"))
                .set("orders", Json::int(history.orders as i64))
                .set("trades", Json::int(history.trades as i64))
                .set("external_orders", Json::array(history.external))
        }
    });
}
