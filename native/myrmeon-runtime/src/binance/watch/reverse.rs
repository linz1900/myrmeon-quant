//! Compare account-wide open identities with the signed point reads from this boot.
//! A matching set is never a certificate of complete execution history.
use super::*;
use crate::recovery::{NativeRecoveryReport, RecoveryOrderState};
use myrmeon_core::core::EconomicCore;

type Key = (String, String);

#[derive(Default)]
struct OpenPage<'a> {
    orders: BTreeMap<Key, &'a Json>,
    lists: BTreeSet<(String, i64)>,
}

fn list_id(native: &str) -> Option<i64> {
    let (tag, id) = native.split_once(':')?;
    if !matches!(tag, "oco" | "oto" | "otoco") {
        return None;
    }
    id.parse().ok()
}

impl OpenPage<'_> {
    fn ambiguous_lists<'a>(&'a self, expected: &BTreeSet<Key>) -> BTreeSet<&'a str> {
        self.orders
            .iter()
            .filter_map(|(key, row)| {
                (row.get("orderListId").is_none() && !expected.contains(key))
                    .then_some(key.0.as_str())
            })
            .collect()
    }

    fn contains_leg(&self, symbol: &str, legs: &[i64]) -> bool {
        legs.iter().any(|id| self.orders.contains_key(&(symbol.to_owned(), id.to_string())))
    }

    fn contains(&self, key: &Key) -> bool {
        if let Some(id) = list_id(&key.1) {
            return self.lists.contains(&(key.0.clone(), id));
        }
        self.orders.contains_key(key)
    }
}

fn keys(page: &Json) -> Result<OpenPage<'_>> {
    let mut ids = OpenPage::default();
    for row in rows(page)? {
        let symbol = InstrumentId::new(row.str_field("symbol")?)?
            .as_str()
            .to_owned();
        let id = row.int_field("orderId")?;
        if id <= 0
            || ids
                .orders
                .insert((symbol.clone(), id.to_string()), row)
                .is_some()
        {
            return Err(unavailable());
        }
        if row.get("orderListId").is_some() {
            match row.int_field("orderListId")? {
                -1 => (),
                list if list >= 0 => {
                    ids.lists.insert((symbol, list));
                }
                _ => return Err(unavailable()),
            }
        }
    }
    Ok(ids)
}

// A key-only row cannot validate economic terms. Check supplied membership,
// side, type, size, limit, time in force and execution totals against the
// signed point read and its complete, deduplicated trade tape.
fn verify_open(
    row: &Json,
    order: &myrmeon_core::oms::OrderEntry,
    filled: Qty,
    quote: Option<Cash>,
) -> Result<()> {
    let terms = OrderTerms::new(
        order.product,
        order.side,
        order.reduce_only,
        order.native_order.clone(),
    )?;
    let approved = &terms.approved;
    let differs = |name, value: &str| row.get(name).is_some() && row.str_field(name) != Ok(value);
    if differs("side", order.side.as_str())
        || differs("type", &approved.order_type)
        || approved
            .time_in_force
            .as_deref()
            .is_some_and(|v| differs("timeInForce", v))
        || row.get("orderListId").is_some() && row.int_field("orderListId")? != -1
        || row.get("origQty").is_some()
            && approved.quote_order_qty.is_none()
            && decimal(row, "origQty")? != order.qty
        || row.get("origQuoteOrderQty").is_some()
            && decimal(row, "origQuoteOrderQty")? != approved.quote_order_qty.unwrap_or(Cash::ZERO)
        || ["cumQuote", "cummulativeQuoteQty", "cumulativeQuoteQty"]
            .iter()
            .any(|k| row.get(k).is_some() && decimal(row, k).ok().is_none_or(|q| Some(q) != quote))
        || terms.priced
            && row.get("price").is_some()
            && Price::parse(row.str_field("price")?)? != order.price
        || row.get("executedQty").is_some() && Qty::parse(row.str_field("executedQty")?)? != filled
        || row.get("status").is_some()
            && !matches!(
                (row.str_field("status")?, filled.is_zero()),
                ("NEW" | "PENDING_NEW", true) | ("PARTIALLY_FILLED", false)
            )
    {
        return Err(unavailable());
    }
    Ok(())
}

// An unreadable or internally inconsistent page can hide conflicts even in
// later rows. Do not let the monitor reapply an unverified terminal either.
pub(super) fn refuse(report: &mut NativeRecoveryReport, issue: &'static str) {
    report.issues.push(issue.into());
    for order in &mut report.orders {
        order.state = RecoveryOrderState::Conflict;
        order.issue.get_or_insert_with(|| issue.into());
    }
}

pub(super) fn check(
    client: &Client,
    core: &EconomicCore,
    report: &mut NativeRecoveryReport,
    wallet: &Json,
    page: &Json,
    spot_legs: &BTreeMap<String, Vec<i64>>,
) -> Result<()> {
    if let Some(lease) = &client.credential {
        lease.require_scope(&wallet.int_field("uid")?.to_string())?;
    }
    let actual = keys(page)?;
    let mut filled = BTreeMap::new();
    for trade in &report.evidence.trades {
        let (quantity, quote) = filled
            .entry(&trade.client_order_id)
            .or_insert((Qty::ZERO, Some(Cash::ZERO)));
        *quantity = quantity.checked_add(trade.qty)?;
        *quote = match (*quote, trade.gross_quote) {
            (Some(total), Some(value)) => Some(total.checked_add(value)?),
            _ => None,
        };
    }
    let mut expected = BTreeSet::new();
    for row in &mut report.orders {
        let local = core
            .order_by_client_id(&row.client_order_id)
            .ok_or_else(unavailable)?;
        let symbol = local.instrument.as_str();
        let Some(native) = &row.venue_order_id else {
            if actual.orders.keys().any(|(market, _)| market == symbol) {
                row.state = RecoveryOrderState::Conflict;
                row.issue = Some("SPOT_OPEN_IDENTITY_UNVERIFIED".into());
            }
            continue;
        };
        let key = (symbol.to_owned(), native.clone());
        // A child cannot reappear under a different list or as a standalone
        // order while its verified original parent is being closed.
        let child_open = spot_legs.get(&row.client_order_id)
            .is_some_and(|legs| actual.contains_leg(symbol, legs));
        // A missed point read cannot revoke a previously durable native ID.
        // A complete, unchanged open row can corroborate the existing hold;
        // never convert that observation to an ACK or a terminal result.
        if row.state == RecoveryOrderState::Unknown && !child_open
            && local.venue_order_id.as_ref() == Some(native)
            && local.is_open() && local.writer_started && local.handed_off
            && local.filled_qty.is_zero() && local.fills.is_empty()
            && row.native_trade_ids.is_empty() && !filled.contains_key(&row.client_order_id)
            && actual.orders.get(&key).is_some_and(|open|
                open.str_field("clientOrderId") == Ok(row.client_order_id.as_str())
                && open.int_field("orderListId") == Ok(-1)
                && open.str_field("type") == Ok("LIMIT") && open.str_field("timeInForce") == Ok("GTC")
                && open.str_field("status") == Ok("NEW")
                && open.str_field("side") == Ok(local.side.as_str())
                && ["price","origQty","executedQty","cummulativeQuoteQty"].iter().all(|k| open.get(k).is_some())
                && verify_open(open, local, Qty::ZERO, Some(Cash::ZERO)).is_ok())
        {
            expected.insert(key);
            continue;
        }
        if row.state != RecoveryOrderState::Open && (actual.contains(&key) || child_open) {
            row.issue = Some(
                if row.state == RecoveryOrderState::Terminal {
                    "SPOT_TERMINAL_STILL_OPEN"
                } else {
                    "SPOT_OPEN_IDENTITY_UNVERIFIED"
                }
                .into(),
            );
            row.state = RecoveryOrderState::Conflict;
        }
        if row.state == RecoveryOrderState::Open && row.issue.is_none() {
            if let Some(parent) = list_id(native) {
                // Only the indexed startup route can surface a list OPEN.
                // Compare each signed working leg by matching-engine identity.
                let legs = spot_legs.get(&row.client_order_id).ok_or_else(unavailable)?;
                if legs.is_empty() || local.venue_order_id.as_deref() != Some(native.as_str())
                    || legs.iter().any(|child| {
                        let entry = (symbol.to_owned(), child.to_string());
                        actual.orders.get(&entry).is_none_or(|r| r.int_field("orderListId") != Ok(parent)
                            || !matches!(r.str_field("status"), Ok("NEW" | "PARTIALLY_FILLED")))
                            || !expected.insert(entry)
                    })
                {
                    row.state = RecoveryOrderState::Conflict;
                    row.issue = Some("SPOT_OPEN_LIST_EVIDENCE_CONFLICT".into());
                }
                continue;
            }
            let (cumulative, quote) = filled
                .get(&row.client_order_id)
                .copied()
                .unwrap_or((Qty::ZERO, Some(Cash::ZERO)));
            if actual
                .orders
                .get(&key)
                .is_none_or(|r| verify_open(r, local, cumulative, quote).is_err())
            {
                row.state = RecoveryOrderState::Conflict;
                row.issue = Some("SPOT_OPEN_EVIDENCE_CONFLICT".into());
            }
            expected.insert(key);
        }
    }
    if !actual.orders.keys().eq(expected.iter()) {
        report.issues.push("SPOT_OPEN_SET_MISMATCH".into());
        // A legacy key-only orphan may still be a child of a supposedly
        // closed list. Do not equate the numeric order and list namespaces.
        let ambiguous = actual.ambiguous_lists(&expected);
        for row in &mut report.orders {
            if row.venue_order_id.as_deref().and_then(list_id).is_some()
                && core
                    .order_by_client_id(&row.client_order_id)
                    .is_some_and(|local| ambiguous.contains(local.instrument.as_str()))
            {
                row.state = RecoveryOrderState::Conflict;
                row.issue = Some("SPOT_LIST_MEMBERSHIP_UNVERIFIED".into());
            }
        }
    }
    if wallet
        .get("openOrdersComplete")
        .is_some_and(|v| v != &Json::Bool(true))
        || wallet.get("nextCursor").is_some_and(|v| v != &Json::Null)
        || (wallet.get("openOrderCount").is_some()
            && wallet.uint_field::<usize>("openOrderCount")? != actual.orders.len())
    {
        refuse(report, "SPOT_OPEN_PAGE_INCOMPLETE");
        return Ok(());
    }
    #[cfg(feature = "client-range-fixtures")]
    if core.client_range_head().is_none()
        && (core.seq() > 0 || cfg!(feature = "capital-controlled-fixtures"))
        && (actual.orders.keys().any(|key| !expected.contains(key))
            || core.external_order_obligations().len() > 0)
        && report.order_coverage_complete
        && report.orders.iter().all(|row| {
            // Only previously installed bindings belong in the local part of
            // this cut. A new acceptance or fill first needs a durable prefix.
            row.state == RecoveryOrderState::Open
                && row.issue.is_none()
                && core
                    .order_by_client_id(&row.client_order_id)
                    .is_some_and(|local| {
                        local.venue_order_id.is_some()
                            && local.venue_order_id == row.venue_order_id
                            && local.filled_qty
                                == Cash::from(
                                    filled
                                        .get(&row.client_order_id)
                                        .map_or(Qty::ZERO, |(qty, _)| *qty),
                                )
                    })
        })
    {
        use myrmeon_core::core::{SpotInventoryPage, SpotInventoryScan};
        // Restrict the experimental writer to the supervised synthetic account.
        // Its read-only lease pins the UID independently of the response.
        if client.credential.is_none() {
            return Ok(());
        }
        let uid = wallet.int_field("uid")?;
        let observed_ms = wallet.int_field("updateTime")?;
        if uid <= 0 || observed_ms <= 0 || wallet.str_field("accountType")? != "SPOT" {
            return Err(unavailable());
        }
        let after = client.read_query(get("/api/v3/account"))?;
        if after.int_field("uid")? != uid || after.str_field("accountType")? != "SPOT" {
            return Err(unavailable());
        }
        report.unranged_spot = Some(SpotInventoryScan {
            account: client.scope.account.clone(),
            venue: client.scope.venue.clone(),
            native_uid: uid,
            wallet: wallet.clone(),
            after: Some(after),
            pages: vec![SpotInventoryPage {
                cursor: None,
                next_cursor: None,
                observed_ms,
                orders: rows(page)?.clone(),
            }],
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b1_reverse_key_keeps_other_symbols_and_rejects_duplicate_or_invalid_ids() {
        let row = |market: &str, id| {
            Json::object()
                .set("symbol", Json::str(market))
                .set("orderId", Json::int(id))
        };
        let btc = row("BTCUSDT", 9);
        let page = Json::array(vec![
            btc.clone().set("orderListId", Json::int(78)),
            row("ETHUSDT", 9),
        ]);
        let ids = keys(&page).unwrap();
        assert_eq!(ids.orders.len(), 2);
        assert_eq!(
            ids.ambiguous_lists(&BTreeSet::new()),
            BTreeSet::from(["ETHUSDT"])
        );
        let expected = BTreeSet::from([("ETHUSDT".into(), "9".into())]);
        assert!(ids.ambiguous_lists(&expected).is_empty());
        for parent in ["oco:78", "oto:78", "otoco:78"] {
            assert!(ids.contains(&("BTCUSDT".into(), parent.into())));
            assert!(!ids.contains(&("ETHUSDT".into(), parent.into())));
        }
        assert!(!ids.contains(&("BTCUSDT".into(), "78".into())));
        assert!(ids.contains_leg("BTCUSDT", &[8, 9]));
        assert!(!ids.contains_leg("BTCUSDT", &[78, 79]));
        assert!(!ids.contains_leg("SOLUSDT", &[9]));
        let foreign = Json::array(vec![btc.clone().set("orderListId", Json::int(-1))]);
        let standalone = keys(&foreign).unwrap();
        assert!(standalone.contains_leg("BTCUSDT", &[9]));
        assert!(!standalone.contains(&("BTCUSDT".into(), "oco:78".into())));
        assert!(keys(&Json::array(vec![btc.clone(), btc])).is_err());
        assert!(keys(&Json::array(vec![row("BTCUSDT", 0)])).is_err());
    }

    #[test]
    fn b1_reverse_key_rejects_contradictory_quote_amounts() {
        use crate::history::order_metrics_tests::fixture_order;
        use myrmeon_core::oms::OrderState;
        let order = fixture_order(1, OrderState::Acked);
        for key in [
            "origQuoteOrderQty",
            "cummulativeQuoteQty",
            "cumulativeQuoteQty",
            "cumQuote",
        ] {
            let zero = Json::object().set(key, Json::str("0"));
            assert!(verify_open(&zero, &order, Qty::ZERO, Some(Cash::ZERO)).is_ok());
            let positive = Json::object().set(key, Json::str("100"));
            assert!(verify_open(&positive, &order, Qty::ZERO, Some(Cash::ZERO)).is_err());
        }
    }
}
