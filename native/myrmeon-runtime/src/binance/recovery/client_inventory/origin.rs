//! An external opening covers the original namespace across all previous
//! writers. The caller pins this capture in the approved configuration, not
//! in an adjacent mutable checksum. Only confirmed Journal ranges may extend it.
use super::*;
use myrmeon_core::ids::Mode;
use std::io::Read;
use std::path::Path;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct NativeHistoryOrigin {
    pub(crate) uid: String,
    pub(crate) opening: Digest,
    pub(crate) symbols: BTreeSet<InstrumentId>,
    pub(crate) first_ms: i64,
    pub(crate) upper_exclusive: u64,
    pub(crate) pin: Digest,
    pub(crate) prior: BTreeMap<(String, i64), (String, BTreeSet<i64>)>,
}

impl std::fmt::Debug for NativeHistoryOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeHistoryOrigin").finish_non_exhaustive()
    }
}

pub(super) type IndexKey = (String, i64);
pub(super) struct Opening {
    pub origin: NativeHistoryOrigin,
    pub page_size: usize,
}

fn pin(c: &ServiceConfig) -> Result<Digest> {
    let hash = c.recovery.as_ref().ok_or_else(missing)?
        .str_field("native_client_inventory_sha256")?;
    if !hash.is_ascii() || hash.len() != 64 { return Err(missing()); }
    let result = Digest::parse_hex(hash)?;
    if result == Digest::ZERO { return Err(missing()); }
    Ok(result)
}

impl NativeConfig {
    /// Only the writer which authenticated the opening can lend this origin.
    /// The proof conveys no authority, balance, or fresh execution snapshot.
    pub(crate) fn native_history_origin(&self, c: &ServiceConfig) -> Result<Arc<NativeHistoryOrigin>> {
        let (weak, value) = self.history_origin.lock().map_err(|_| missing())?
            .clone().ok_or_else(missing)?;
        let client = weak.upgrade().ok_or_else(missing)?;
        if client.stopping.load(Ordering::Acquire) || value.opening != c.account_origin
            || value.pin != pin(c)? || client.scope.product != c.product
            || client.scope.account.as_str() != c.account || client.scope.venue.as_str() != c.venue_name
            || value.symbols != client.scope.symbols()?
        {
            return Err(missing());
        }
        client.credential.as_ref().filter(|lease| lease.can_write).ok_or_else(missing)?
            .require_scope(&value.uid)?;
        Ok(value)
    }
}

impl Opening {
    pub fn configured(c: &ServiceConfig) -> bool {
        c.recovery.as_ref().is_some_and(|r| r.get("native_client_inventory").is_some()
            || r.get("native_client_inventory_sha256").is_some())
    }

    pub fn load(c: &ServiceConfig, client: &Client) -> Result<Self> {
        let root = c.recovery.as_ref().ok_or_else(missing)?;
        let path = Path::new(root.str_field("native_client_inventory")?);
        let expected = pin(c)?;
        if !path.is_absolute() || !path.is_file() || c.venue_name != "binance"
            || c.client_namespace.is_empty() || client.scope.account.as_str() != c.account
            || client.scope.venue.as_str() != c.venue_name || client.scope.product != c.product
            || client.scope.timeline.as_str() != c.timeline
            || !matches!(c.product, Product::Spot | Product::Perpetual)
            || !match c.mode {
                Mode::Live => client.scope.live && client.credential.is_some() && c.live_config_digest.is_some(),
                Mode::LiveControlled => !client.scope.live
                    && matches!(client.http.target, wire::Target::Controlled(addr) if addr.ip().is_loopback()),
                _ => false,
            }
        {
            return Err(missing());
        }
        const LIMIT: u64 = 32 * 1024 * 1024;
        let mut bytes = Vec::new();
        std::fs::File::open(path).map_err(|_| missing())?.take(LIMIT + 1)
            .read_to_end(&mut bytes).map_err(|_| missing())?;
        if bytes.len() as u64 > LIMIT || Digest::of(&bytes) != expected { return Err(missing()); }
        let row = Json::parse(std::str::from_utf8(&bytes).map_err(|_| missing())?)?;
        row.config_fields("native client inventory", &[
            "schema", "account", "venue", "product", "namespace", "logical_run", "risk_domain",
            "opening_digest", "uid", "first_ms", "upper_exclusive", "exclusive", "complete",
            "symbols", "orders", "page_size",
        ])?;
        let source = row.config_array("symbols")?.ok_or_else(missing)?;
        let symbols = source.iter().map(|s| InstrumentId::new(s.as_str().ok_or_else(missing)?))
            .collect::<Result<BTreeSet<_>>>()?;
        let account = row.str_field("uid")?;
        let first_ms = row.int_field("first_ms")?;
        let page_size = row.config_int("page_size")?.unwrap_or(1000);
        let upper_exclusive = row.uint_field::<u64>("upper_exclusive")?;
        if row.str_field("schema")? != "myrmeon-native-client-inventory/1"
            || row.str_field("venue")? != c.venue_name || row.str_field("account")? != c.account
            || row.str_field("product")? != c.product.as_str()
            || row.str_field("namespace")? != c.client_namespace
            || row.str_field("logical_run")? != c.logical_run || row.str_field("risk_domain")? != c.risk_domain
            || row.str_field("opening_digest")? != c.account_origin.hex()
            || !row.bool_field("complete")? || !row.bool_field("exclusive")?
            || symbols.is_empty() || symbols.len() != source.len() || symbols != client.scope.symbols()?
            || account.trim().is_empty() || account.len() > 128 || first_ms <= 0
            || first_ms > jsonutil::now_ns() / 1_000_000 || upper_exclusive == 0
            || !(2..=1000).contains(&page_size)
        {
            return Err(missing());
        }
        if let Some(lease) = &client.credential { lease.require_scope(account)?; }
        let mut origin = NativeHistoryOrigin {
            uid: account.to_owned(), opening: c.account_origin, symbols,
            first_ms, upper_exclusive, pin: expected, prior: BTreeMap::new(),
        };
        origin.prior = Self::orders(row.config_array("orders")?.ok_or_else(missing)?, &origin)?;
        Ok(Self { origin, page_size: page_size as usize })
    }

    pub(super) fn orders(rows: &[Json], origin: &NativeHistoryOrigin) -> Result<BTreeMap<IndexKey, (String, BTreeSet<i64>)>> {
        let mut prior = BTreeMap::new();
        let mut clients = BTreeSet::new();
        let mut trades = BTreeSet::new();
        for order in rows {
            order.config_fields("original native order", &["symbol", "orderId", "clientOrderId", "tradeIds"])?;
            let symbol = order.str_field("symbol")?;
            let id = order.int_field("orderId")?;
            let client = order.str_field("clientOrderId")?;
            let mut ids = BTreeSet::new();
            for trade in order.config_array("tradeIds")?.ok_or_else(missing)? {
                let key = trade.as_i64().ok_or_else(missing)?;
                if key < 0 || !trades.insert((symbol, key)) || !ids.insert(key) { return Err(missing()); }
            }
            if !origin.symbols.contains(&InstrumentId::new(symbol)?) || id <= 0
                || client.trim().is_empty() || !clients.insert((symbol, client))
                || prior.insert((symbol.to_owned(), id), (client.to_owned(), ids)).is_some()
            {
                return Err(missing());
            }
        }
        if origin.upper_exclusive == 1 && !prior.is_empty() { return Err(missing()); }
        Ok(prior)
    }

    pub fn publish(self, client: &Arc<Client>, native: &NativeConfig) -> Result<()> {
        *native.history_origin.lock().map_err(|_| missing())? =
            Some((Arc::downgrade(client), Arc::new(self.origin)));
        Ok(())
    }

    pub fn bound(&self, core: &EconomicCore) -> Result<u64> {
        let initial = self.origin.upper_exclusive;
        let bound = match (core.client_range_head(), core.reserved_client_upper_bound()) {
            // A first-time legacy handoff still needs the Service's exact
            // closed epoch and durable prefix. This equality alone is insufficient.
            (None, None) if core.next_client_ordinal() == initial => initial,
            (Some(head), Some(limit)) if limit > initial
                && head.payload.uint_field::<u64>("end_exclusive")? == limit
                && head.payload.str_field("opening_digest")? == self.origin.opening.hex()
                && head.payload.uint_field::<u64>("start")? >= initial => limit,
            _ => return Err(missing()),
        };
        if bound < core.next_client_ordinal() || bound > i64::MAX as u64 { return Err(missing()); }
        Ok(bound)
    }
}
