//! Test reader for the empty-prefix fixture. No capital grant, approval,
//! recovery authority or live credentials are created by the reader.
use super::*;
use myrmeon_core::core::{SpotInventoryPage, SpotInventoryScan};

fn flatten(pages: Vec<Json>) -> Result<Json> {
    let mut flat = vec![];
    for page in pages {
        flat.extend_from_slice(rows(&page)?);
    }
    Ok(Json::array(flat))
}

impl BinanceTransport {
    pub(crate) fn rv1_fixture_cut(&self) -> Result<(SpotInventoryScan, Json)> {
        let client = &self.client;
        let scope = &client.scope;
        if scope.live
            || scope.product != Product::Spot
            || scope.account.as_str() != "synthetic"
            || client.credential.is_some()
            || !matches!(client.http.target, wire::Target::Controlled(addr) if addr.ip().is_loopback())
        {
            return Err(unavailable());
        }
        let instruments = scope.symbols()?;
        let mut read = |req| independent_spot::read(client, req);
        let wallet = read(get("/api/v3/account"))?;
        let opens = read(get("/api/v3/openOrders"))?;
        let history = read_indexes(instruments.iter().map(|i| i.as_str()), &mut read)?;
        let closing = read(get("/api/v3/openOrders"))?;
        let after = read(get("/api/v3/account"))?;
        stable_opens(&opens, &closing)?;
        if wallet != after
            || wallet.int_field("uid")? != 7819
            || wallet.str_field("accountType")? != "SPOT"
        {
            return Err(unavailable());
        }
        let observed_ms = wallet.int_field("updateTime")?;
        let scan = SpotInventoryScan {
            account: scope.account.clone(),
            venue: scope.venue.clone(),
            native_uid: 7819,
            wallet,
            after: Some(after),
            pages: vec![SpotInventoryPage {
                cursor: None,
                next_cursor: None,
                observed_ms,
                orders: rows(&opens)?.clone(),
            }],
        };
        let mut symbols = Json::object();
        for (symbol, orders, trades) in history {
            symbols = symbols.set(
                symbol,
                Json::object()
                    .set("allOrders", flatten(orders)?)
                    .set("myTrades", flatten(trades)?),
            );
        }
        let doc = scan.controlled_statement(symbols)?;
        Ok((scan, doc))
    }
}
