//! Negative evidence only. The anonymous venue orders behind equal local
//! terms must not disappear between acquisitions or across owner replacement.
use super::denied;
use myrmeon_core::error::Result;
use myrmeon_core::fixed::{Cash, Price};
use myrmeon_core::ids::Digest;
use myrmeon_core::json::Json;
use std::collections::BTreeMap;

#[path = "known_orders_store.rs"]
mod store;
pub(super) use store::Store;

type Key = (String, i64);

#[derive(PartialEq, Eq)]
struct Terminal {
    order: Digest,
    trades: Digest,
}

pub(super) enum History<'a> {
    Ordinary(&'a Json),
    Counted(&'a [Json]),
}

struct Observed {
    side: String,
    price: Price,
    quantity: Cash,
    created: Option<i64>,
    first_update: i64,
    updated: i64,
    filled: Cash,
}

#[derive(Default)]
struct KnownOrders {
    archive: Option<Digest>,
    binding: Option<(Digest, i64)>,
    at: i64,
    open: BTreeMap<Key, Observed>,
    closed: BTreeMap<Key, Terminal>,
}

// The scan has already checked symbol, associations and ascending trade IDs.
// Bind each terminal to all its trades independently of page boundaries.
fn trade_index(symbol: &Json) -> Result<BTreeMap<Key, Vec<Json>>> {
    let mut index = BTreeMap::<Key, Vec<Json>>::new();
    for page in symbol
        .get("myTrades")
        .and_then(Json::as_array)
        .ok_or_else(denied)?
    {
        for trade in page.as_array().ok_or_else(denied)? {
            index.entry(key(trade)?).or_default().push(trade.clone());
        }
    }
    Ok(index)
}

impl KnownOrders {
    // Counted pages have complete trades for each granted symbol but no
    // historical order index. Require agreement on the shared facts before
    // allowing these pages to replace an earlier acquisition.
    fn compare_trades(&self, pages: &[Json]) -> Result<()> {
        let mut trades = BTreeMap::<Key, Vec<Json>>::new();
        for page in pages {
            let symbol = page.str_field("symbol")?;
            for trade in page
                .get("trades")
                .and_then(Json::as_array)
                .ok_or_else(denied)?
            {
                let key = key(trade)?;
                if key.0 != symbol {
                    return Err(denied());
                }
                trades.entry(key).or_default().push(trade.clone());
            }
        }
        for (id, terminal) in &self.closed {
            let current = Json::array(trades.remove(id).unwrap_or_default());
            if Digest::of_json(&current) != terminal.trades {
                return Err(myrmeon_core::error::EconError::Conflict {
                    what: super::IDENTITY_CONFLICT,
                });
            }
        }
        Ok(())
    }

    // Both callers have checked the wallet, bracket, account and page shape.
    // The ordinary scan additionally matched all orders to the Core and
    // cross-checked each open row against the historical order index.
    pub(super) fn observe(
        &mut self,
        binding: Digest,
        uid: i64,
        at: i64,
        orders: &[Json],
        history: Option<&Json>,
    ) -> Result<()> {
        if self.binding.is_some_and(|old| old != (binding, uid)) || at < self.at {
            return Err(denied());
        }
        let mut open = BTreeMap::new();
        for row in orders {
            let key = key(row)?;
            let value = observed(row, self.open.get(&key), at)?;
            if !matches!(row.str_field("status")?, "NEW" | "PARTIALLY_FILLED")
                || self.closed.contains_key(&key)
                || open.insert(key, value).is_some()
            {
                return Err(denied());
            }
        }
        // A counted open-order list alone cannot prove a prior order closed.
        // Require the exact terminal row in the independently reconciled
        // history before dropping a previously open identity.
        let mut missing: BTreeMap<_, _> = self
            .open
            .iter()
            .filter(|(key, _)| !open.contains_key(*key))
            .collect();
        let mut terminal = BTreeMap::new();
        if let Some(history) = history {
            let symbols = history.as_object().ok_or_else(denied)?;
            for symbol in symbols.values() {
                let mut trades = trade_index(symbol)?;
                for page in symbol
                    .get("allOrders")
                    .and_then(Json::as_array)
                    .ok_or_else(denied)?
                {
                    for row in page.as_array().ok_or_else(denied)? {
                        let id = key(row)?;
                        let closed =
                            matches!(row.str_field("status")?, "FILLED" | "CANCELED" | "EXPIRED");
                        if let Some(old) = missing.remove(&id) {
                            if !closed {
                                return Err(denied());
                            }
                            observed(row, Some(old), at)?;
                        }
                        if closed {
                            let facts = Terminal {
                                order: Digest::of_json(row),
                                trades: Digest::of_json(&Json::array(
                                    trades.remove(&id).unwrap_or_default(),
                                )),
                            };
                            if open.contains_key(&id) || terminal.insert(id, facts).is_some() {
                                return Err(denied());
                            }
                        }
                    }
                }
            }
        }
        // Counted refreshes have no allOrders index. Preserve every recorded
        // terminal fingerprint until the next traversal can recheck it.
        if !missing.is_empty()
            || (history.is_some()
                && self
                    .closed
                    .iter()
                    .any(|(id, digest)| terminal.get(id) != Some(digest)))
        {
            return Err(myrmeon_core::error::EconError::Conflict {
                what: super::IDENTITY_CONFLICT,
            });
        }
        self.closed.extend(terminal);
        // Commit only after the entire new observation agrees. A refused
        // refresh invalidates authorization without destroying prior facts.
        self.binding = Some((binding, uid));
        self.at = at;
        self.open = open;
        Ok(())
    }
}

fn key(row: &Json) -> Result<Key> {
    let id = row.int_field("orderId")?;
    let symbol = row.str_field("symbol")?;
    if id <= 0 || symbol.is_empty() {
        return Err(denied());
    }
    Ok((symbol.to_owned(), id))
}

fn observed(row: &Json, old: Option<&Observed>, at: i64) -> Result<Observed> {
    let mut now = Observed {
        side: row.str_field("side")?.to_owned(),
        price: Price::parse(row.str_field("price")?)?,
        quantity: Cash::parse(row.str_field("origQty")?)?,
        created: row.get("time").map(|_| row.int_field("time")).transpose()?,
        first_update: row.int_field("updateTime")?,
        updated: row.int_field("updateTime")?,
        filled: Cash::parse(row.str_field("executedQty")?)?,
    };
    if row.str_field("type")? != "LIMIT"
        || row.str_field("timeInForce")? != "GTC"
        || row.int_field("orderListId")? != -1
        || !matches!(now.side.as_str(), "BUY" | "SELL")
        || !now.price.is_positive()
        || !now.quantity.is_positive()
        || now.filled.is_negative()
        || now.filled > now.quantity
        || !match row.str_field("status")? {
            "NEW" => now.filled.is_zero(),
            "PARTIALLY_FILLED" => now.filled.is_positive() && now.filled < now.quantity,
            "FILLED" => now.filled == now.quantity,
            "CANCELED" | "EXPIRED" => now.filled < now.quantity,
            _ => false,
        }
        || !(1..=at).contains(&now.updated)
        || now.created.is_some_and(|t| !(1..=now.updated).contains(&t))
    {
        return Err(denied());
    }
    if let Some(previous) = old {
        if now.side != previous.side
            || now.price != previous.price
            || now.quantity != previous.quantity
            || now.filled < previous.filled
            || now.updated < previous.updated
            || now.created.is_some_and(|time| time > previous.first_update)
            || now
                .created
                .zip(previous.created)
                .is_some_and(|(a, b)| a != b)
        {
            return Err(denied());
        }
        now.first_update = previous.first_update;
        now.created = now.created.or(previous.created);
    }
    Ok(now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rc4_known_orders_invalid_status_cannot_poison_a_refresh() {
        let mut known = KnownOrders::default();
        let binding = Digest::of(b"fixture");
        let row = Json::parse(
            r#"{"symbol":"BTCUSDT","orderId":701,"type":"LIMIT","timeInForce":"GTC",
            "orderListId":-1,"side":"BUY","price":"100","origQty":"1","executedQty":"0",
            "updateTime":20,"status":"NEW"}"#,
        )
        .unwrap();
        for (status, filled) in [
            ("NEW", "0.1"),
            ("PARTIALLY_FILLED", "0"),
            ("PARTIALLY_FILLED", "1"),
        ] {
            let bad = row
                .clone()
                .set("status", Json::str(status))
                .set("executedQty", Json::str(filled));
            assert!(known.observe(binding, 42, 20, &[bad], None).is_err());
            assert!(known.open.is_empty() && known.binding.is_none());
        }
        known.observe(binding, 42, 20, &[row], None).unwrap();
    }

    #[test]
    fn rc4_known_orders_creation_cannot_follow_the_first_counted_update() {
        let mut known = KnownOrders::default();
        let binding = Digest::of(b"fixture");
        let row = Json::parse(
            r#"{"symbol":"BTCUSDT","orderId":701,"type":"LIMIT","timeInForce":"GTC",
            "orderListId":-1,"side":"BUY","price":"100","origQty":"1","executedQty":"0",
            "updateTime":20,"status":"NEW"}"#,
        )
        .unwrap();
        known
            .observe(binding, 42, 20, &[row.clone()], None)
            .unwrap();
        let later = row.set("updateTime", Json::int(22));
        known
            .observe(binding, 42, 22, &[later.clone()], None)
            .unwrap();
        let wrong = later.clone().set("time", Json::int(21));
        assert!(known.observe(binding, 42, 23, &[wrong], None).is_err());
        assert_eq!(known.at, 22);
        known
            .observe(binding, 42, 23, &[later.set("time", Json::int(20))], None)
            .unwrap();
    }

    #[test]
    fn rc4_known_orders_require_a_matching_terminal_before_removal() {
        let credential = Digest::of(b"fixture");
        let mut known = KnownOrders::default();
        let initial = Json::parse(
            r#"{"symbol":"BTCUSDT","orderId":701,"type":"LIMIT","timeInForce":"GTC",
            "orderListId":-1,"side":"BUY","price":"100","origQty":"1","executedQty":"0.2",
            "time":10,"updateTime":20,"status":"PARTIALLY_FILLED"}"#,
        )
        .unwrap();
        let terminal = initial
            .clone()
            .set("status", Json::str("CANCELED"))
            .set("updateTime", Json::int(21));
        let history = |row| {
            Json::object().set(
                "BTCUSDT",
                Json::object()
                    .set("myTrades", Json::array(vec![Json::array(vec![])]))
                    .set("allOrders", Json::array(vec![Json::array(vec![row])])),
            )
        };
        let observe = |known: &mut KnownOrders, row: Json| {
            known.observe(credential, 42, 22, &[], Some(&history(row)))
        };
        known
            .observe(credential, 42, 20, std::slice::from_ref(&initial), None)
            .unwrap();
        assert!(known.observe(credential, 42, 21, &[], None).is_err());
        assert!(known
            .observe(credential, 43, 22, &[], Some(&history(terminal.clone())))
            .is_err());
        assert!(known
            .observe(Digest::ZERO, 42, 22, &[], Some(&history(terminal.clone())))
            .is_err());
        assert!(known
            .observe(credential, 42, 19, &[], Some(&history(terminal.clone())))
            .is_err());
        for wrong in [
            initial,
            terminal.clone().set("orderId", Json::int(702)),
            terminal.clone().set("executedQty", Json::str("0.1")),
            terminal.clone().set("price", Json::str("99")),
            terminal.clone().set("updateTime", Json::int(19)),
        ] {
            assert!(observe(&mut known, wrong).is_err());
            assert_eq!(known.open.len(), 1);
            assert_eq!(known.at, 20);
        }
        observe(&mut known, terminal).unwrap();
        assert!(known.open.is_empty());
    }
}
