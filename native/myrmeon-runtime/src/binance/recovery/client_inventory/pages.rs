//! Enumerate the native reverse indexes with no client ID filter. A short
//! page is a stopping point, never an independent proof of completeness.
use super::*;
use super::origin::IndexKey;

type Index = BTreeMap<IndexKey, Json>;

#[derive(Default)]
pub(super) struct History {
    pub orders: Index,
    pub trades: BTreeMap<IndexKey, Vec<Json>>,
    pub parents: Index,
    pub open: BTreeSet<IndexKey>,
    pub open_parents: BTreeSet<IndexKey>,
    pub boundaries: Vec<Json>,
}

fn get(path: &'static str) -> RequestSpec {
    RequestSpec { path, method: Method::GET, fields: Vec::new() }
}

fn key(row: &Json, name: &str) -> Result<IndexKey> {
    let id = row.int_field(name)?;
    let symbol = InstrumentId::new(row.str_field("symbol")?)?;
    if id < 0 || (name != "orderListId" && id == 0) { return Err(missing()); }
    Ok((symbol.as_str().to_owned(), id))
}

fn index(rows: Json, id: &str) -> Result<Index> {
    let Json::Array(values) = rows else { return Err(missing()); };
    let mut entries = BTreeMap::new();
    for row in values {
        if entries.insert(key(&row, id)?, row).is_some() { return Err(missing()); }
    }
    Ok(entries)
}

// Query a separately bounded latest window and rescan page joins with a
// different limit. A venue that ignores the cursor is rejected even if it
// always returns the same recent page. IDs are sparse, not sequence numbers.
pub(super) fn paged(
    path: &'static str, symbol: Option<&str>, cursor: &'static str, key: &'static str,
    limit: usize, mut read: impl FnMut(RequestSpec) -> Result<Json>,
) -> Result<Vec<Json>> {
    if !(2..=1000).contains(&limit) { return Err(missing()); }
    let mut query = |from: Option<i64>, width: usize| {
        let mut request = get(path);
        if let Some(s) = symbol { request.fields.push(("symbol", s.to_owned())); }
        if let Some(id) = from { request.fields.push((cursor, id.to_string())); }
        request.fields.push(("limit", width.to_string()));
        let Json::Array(rows) = read(request)? else { return Err(missing()); };
        if rows.len() > width { return Err(missing()); }
        Ok(rows)
    };
    let mut pages = Vec::new();
    let mut from = 0;
    for _ in 0..4096 {
        let rows = query(Some(from), limit)?;
        for row in &rows {
            let id = row.int_field(key)?;
            if id < from || symbol.is_some_and(|s| row.str_field("symbol") != Ok(s)) {
                return Err(missing());
            }
            from = id.checked_add(1).ok_or_else(missing)?;
        }
        let short = rows.len() < limit;
        pages.push(Json::array(rows));
        if !short { continue; }
        let flat = pages.iter().flat_map(|p| p.as_array().into_iter().flatten()).collect::<Vec<_>>();
        let recent = query(None, limit)?;
        let tail = &flat[flat.len().saturating_sub(limit)..];
        if !recent.iter().eq(tail.iter().copied()) { return Err(missing()); }
        if flat.len() >= limit {
            let mut first = 0;
            for chunk in flat[..flat.len() - limit + 1].chunks(limit - 1) {
                let earlier = query(Some(first), chunk.len())?;
                if !earlier.iter().eq(chunk.iter().copied()) { return Err(missing()); }
                first = chunk.last().ok_or_else(missing)?.int_field(key)?
                    .checked_add(1).ok_or_else(missing)?;
            }
        }
        return Ok(pages);
    }
    Err(missing())
}

impl History {
    pub fn empty(&self) -> bool {
        self.orders.is_empty() && self.trades.is_empty() && self.parents.is_empty()
            && self.open.is_empty() && self.open_parents.is_empty()
    }

    pub fn collect(client: &Client, opening: &Opening) -> Result<Self> {
        let first = jsonutil::now_ns() / 1_000_000;
        if client.verified_account()? != opening.origin.uid { return Err(missing()); }
        client.verify_position_mode()?;
        let spot = client.scope.product == Product::Spot;
        let (order_path, parent_path, parent) = if spot {
            ("/api/v3/openOrders", "/api/v3/openOrderList", "orderListId")
        } else {
            ("/fapi/v1/openOrders", "/fapi/v1/openAlgoOrders", "algoId")
        };
        let mut read = |r: RequestSpec| {
            if spot { client.strict_spot_query(r) } else { client.read_query(r) }
        };
        let open = index(read(get(order_path))?, "orderId")?;
        let parents = index(read(get(parent_path))?, parent)?;
        let mut history = Self::default();
        let width = opening.page_size;
        if spot {
            let groups = paged("/api/v3/allOrderList", None, "fromId", parent, width, &mut read)?;
            history.add(opening, None, parent, groups, first)?;
        }
        for instrument in &opening.origin.symbols {
            let symbol = instrument.as_str();
            let (orders, trades) = if spot {
                (paged("/api/v3/allOrders", Some(symbol), "orderId", "orderId", width, &mut read)?,
                 paged("/api/v3/myTrades", Some(symbol), "fromId", "id", width, &mut read)?)
            } else {
                let groups = paged("/fapi/v1/allAlgoOrders", Some(symbol), "algoId", parent, width, &mut read)?;
                history.add(opening, Some(symbol), parent, groups, first)?;
                (paged("/fapi/v1/allOrders", Some(symbol), "orderId", "orderId", width, &mut read)?,
                 paged("/fapi/v1/userTrades", Some(symbol), "fromId", "id", width, &mut read)?)
            };
            history.add(opening, Some(symbol), "orderId", orders, first)?;
            history.add(opening, Some(symbol), "id", trades, first)?;
        }
        if open != index(read(get(order_path))?, "orderId")?
            || parents != index(read(get(parent_path))?, parent)?
            || client.verified_account()? != opening.origin.uid
            || jsonutil::now_ns() / 1_000_000 < first
        {
            return Err(missing());
        }
        history.match_opens(open, parents, spot)?;
        Ok(history)
    }

    fn add(&mut self, opening: &Opening, symbol: Option<&str>, field: &str,
           pages: Vec<Json>, cut: i64) -> Result<()> {
        let mut prev = -1;
        for page in pages {
            let Json::Array(rows) = &page else { return Err(missing()); };
            self.boundaries.push(Json::object()
                .set("source", Json::str(field))
                .set("symbol", Json::str(symbol.unwrap_or("*")))
                .set("count", Json::int(rows.len() as i64))
                .set("digest", Json::str(Digest::of_json(&page).hex())));
            let Json::Array(rows) = page else { return Err(missing()); };
            for row in rows {
                let s = row.str_field("symbol")?;
                let id = row.int_field(field)?;
                let time = match field {
                    "orderListId" => row.int_field("transactionTime")?,
                    "algoId" => row.int_field("createTime")?,
                    _ => row.int_field("time")?,
                };
                if id <= prev || !opening.origin.symbols.contains(&InstrumentId::new(s)?)
                    || symbol.is_some_and(|expected| expected != s)
                    || !(opening.origin.first_ms..=cut).contains(&time)
                    || matches!(field, "algoId" | "orderId") && !(time..=cut).contains(&row.int_field("updateTime")?)
                {
                    return Err(missing());
                }
                prev = id;
                let entry = key(&row, if field == "id" { "orderId" } else { field })?;
                match field {
                    "id" => {
                        if !self.orders.contains_key(&entry) { return Err(missing()); }
                        self.trades.entry(entry).or_default().push(row);
                    }
                    "orderId" => {
                        if self.orders.insert(entry, row).is_some() { return Err(missing()); }
                    }
                    _ => {
                        if self.parents.insert(entry, row).is_some() { return Err(missing()); }
                    }
                }
            }
        }
        Ok(())
    }

    fn match_opens(&mut self, mut open: Index, mut parents: Index, spot: bool) -> Result<()> {
        for (key, row) in &self.orders {
            if !matches!(row.str_field("status")?, "NEW" | "PARTIALLY_FILLED" | "PENDING_NEW") { continue; }
            let observed = open.remove(key).ok_or_else(missing)?;
            for k in ["clientOrderId", "symbol", "orderId", "side", "status", "type",
                      "timeInForce", "origQty", "price", "executedQty", "orderListId", "positionSide", "reduceOnly"] {
                if observed.get(k) != row.get(k) { return Err(missing()); }
            }
            self.open.insert(key.clone());
        }
        for (key, row) in &self.parents {
            let active = if spot {
                row.str_field("listOrderStatus")? == "EXECUTING"
            } else {
                matches!(row.str_field("algoStatus")?, "NEW" | "TRIGGERING")
            };
            if active {
                let observed = parents.remove(key).ok_or_else(missing)?;
                if &observed != row { return Err(missing()); }
                self.open_parents.insert(key.clone());
            }
        }
        if !open.is_empty() || !parents.is_empty() { return Err(missing()); }
        Ok(())
    }
}
