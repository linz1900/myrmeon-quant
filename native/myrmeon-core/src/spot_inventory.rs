//! Account-wide Spot discovery. The materialized projection contains only
//! open or unresolved evidence. Replay derives it from the previous cut and
//! the same ledger and native order index as the original single writer.
use super::*;
use crate::ids::AccountId;
use std::collections::{BTreeMap, BTreeSet};

const V2: &str = "myrmeon-spot-inventory/2";
const V3: &str = "myrmeon-spot-inventory/3";
const V4: &str = "myrmeon-spot-inventory/4";
const ATTRIBUTED: &str = "myrmeon-spot-attribution/1";
#[path = "spot_attribution.rs"]
mod attribution;
#[path = "spot_origins.rs"]
mod origins;
const UNRANGED: &str = "myrmeon-spot-unranged-inventory/1";
const MIXED: &str = "myrmeon-spot-unranged-inventory/2";
const EMPTY_PREFIX: &str = "myrmeon-spot-unranged-inventory/3";
const SOURCE: &str = "BINANCE_SPOT_ACCOUNT_OPEN_ORDERS";
// This separate projection version starts on the first carried priced row.
// Older observations retain their exact calculation and projection digest.
const CARRY_RULE: &str = "MISSING_FEE_PEAK_V1";
const FEE_FLOORS: &str = "missing_fee_floors_bps";
const MAX_PAGES: usize = 64;
const MAX_ROWS: usize = 4096;

fn invalid() -> EconError {
    EconError::Conflict {
        what: "inconsistent account Spot inventory",
    }
}

fn inventory_schema(event: &DomainEvent) -> Result<&'static str> {
    match event.payload.str_field("schema")? {
        V2 => Ok(V2),
        V3 => Ok(V3),
        V4 => Ok(V4),
        ATTRIBUTED => Ok(ATTRIBUTED),
        UNRANGED => Ok(UNRANGED),
        MIXED => Ok(MIXED),
        EMPTY_PREFIX => Ok(EMPTY_PREFIX),
        _ => Err(invalid()),
    }
}

fn revalues_missing(event: &DomainEvent) -> Result<bool> {
    match event.payload.get("carry_rule") {
        None if inventory_schema(event)? == ATTRIBUTED => Err(invalid()),
        None => Ok(false),
        Some(rule)
            if rule.as_str() == Some(CARRY_RULE)
                && per_order_reserves(inventory_schema(event)?) =>
        {
            Ok(true)
        }
        _ => Err(invalid()),
    }
}

fn is_unranged(schema: &str) -> bool {
    matches!(schema, UNRANGED | MIXED | EMPTY_PREFIX)
}

fn per_order_reserves(schema: &str) -> bool {
    matches!(schema, V4 | ATTRIBUTED) || is_unranged(schema)
}

fn array<'a>(row: &'a Json, name: &str) -> Result<&'a [Json]> {
    row.get(name)
        .and_then(Json::as_array)
        .map(Vec::as_slice)
        .ok_or_else(invalid)
}

fn string_or_null(row: &Json, name: &str) -> Result<Option<String>> {
    match row.get(name) {
        Some(Json::Null) => Ok(None),
        Some(Json::Str(s)) if !s.is_empty() && s.len() <= 128 => Ok(Some(s.clone())),
        _ => Err(invalid()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpotInventoryPage {
    pub cursor: Option<String>,
    pub next_cursor: Option<String>,
    pub observed_ms: i64,
    pub orders: Vec<Json>,
}

impl SpotInventoryPage {
    fn json(&self) -> Json {
        Json::object()
            .set(
                "cursor",
                self.cursor.as_deref().map_or(Json::Null, Json::str),
            )
            .set(
                "next_cursor",
                self.next_cursor.as_deref().map_or(Json::Null, Json::str),
            )
            .set("observed_ms", Json::int(self.observed_ms))
            .set("orders", Json::array(self.orders.clone()))
    }

    fn read(row: &Json) -> Result<Self> {
        Ok(Self {
            cursor: string_or_null(row, "cursor")?,
            next_cursor: string_or_null(row, "next_cursor")?,
            observed_ms: row.int_field("observed_ms")?,
            orders: array(row, "orders")?.to_vec(),
        })
    }
}

/// The controlled adapter supplies the authenticated scope separately from
/// the two wallet observations and the exact sequence of received pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpotInventoryScan {
    pub account: AccountId,
    pub venue: VenueId,
    pub native_uid: i64,
    pub wallet: Json,
    pub after: Option<Json>,
    pub pages: Vec<SpotInventoryPage>,
}

impl SpotInventoryScan {
    fn scope(&self) -> Json {
        Json::object()
            .set("account", Json::str(self.account.as_str()))
            .set("native_account_uid", Json::int(self.native_uid))
            .set("venue", Json::str(self.venue.as_str()))
            .set("product", Json::str("SPOT"))
    }

    fn json(&self) -> Json {
        self.scope()
            .set("wallet", self.wallet.clone())
            .set("after", self.after.clone().unwrap_or(Json::Null))
            .set(
                "pages",
                Json::array(self.pages.iter().map(SpotInventoryPage::json).collect()),
            )
    }

    fn read(row: &Json) -> Result<Self> {
        let scan = Self {
            account: AccountId::new(row.str_field("account")?)?,
            venue: VenueId::new(row.str_field("venue")?)?,
            native_uid: row.int_field("native_account_uid")?,
            wallet: row.get("wallet").ok_or_else(invalid)?.clone(),
            after: row.get("after").filter(|v| **v != Json::Null).cloned(),
            pages: array(row, "pages")?
                .iter()
                .map(SpotInventoryPage::read)
                .collect::<Result<_>>()?,
        };
        if scan.json() != *row {
            return Err(invalid());
        }
        Ok(scan)
    }

    fn cut(&self) -> Result<i64> {
        let time = self.wallet.int_field("updateTime")?;
        if time <= 0 || self.native_uid <= 0 || self.pages.len() > MAX_PAGES {
            return Err(invalid());
        }
        for wallet in std::iter::once(&self.wallet).chain(self.after.iter()) {
            if wallet.int_field("uid")? != self.native_uid
                || wallet.str_field("accountType")? != "SPOT"
            {
                return Err(invalid());
            }
        }
        Ok(time)
    }

    fn coverage(&self, cut: i64) -> Result<bool> {
        let mut complete = !self.pages.is_empty()
            && self.after.as_ref() == Some(&self.wallet)
            && self.wallet.get("nextCursor") == Some(&Json::Null)
            && self.wallet.bool_field("openOrdersComplete") == Ok(true);
        let mut next = None;
        let mut count = 0usize;
        let mut visited = BTreeSet::new();
        for page in &self.pages {
            for cursor in [page.cursor.as_ref(), page.next_cursor.as_ref()]
                .into_iter()
                .flatten()
            {
                if cursor.is_empty() || cursor.len() > 128 {
                    return Err(invalid());
                }
            }
            if !visited.insert(page.cursor.as_deref()) {
                return Err(invalid());
            }
            complete &= page.cursor.as_deref() == next && page.observed_ms == cut;
            next = page.next_cursor.as_deref();
            count = count.checked_add(page.orders.len()).ok_or_else(invalid)?;
            if count > MAX_ROWS {
                return Err(invalid());
            }
        }
        Ok(complete
            && next.is_none()
            && self.wallet.uint_field::<usize>("openOrderCount") == Ok(count))
    }

    // A changing account is insufficient for release. A higher fee in
    // either wallet can still increase an unresolved hold.
    fn peak_fee(&self, configured: Bps) -> i64 {
        std::iter::once(&self.wallet)
            .chain(self.after.iter())
            .flat_map(|w| {
                ["makerCommission", "takerCommission"]
                    .into_iter()
                    .filter_map(move |k| w.int_field(k).ok())
            })
            .filter(|n| *n >= 0 && Bps::new(*n).is_ok())
            .fold(configured.0, i64::max)
    }

    fn fee_bound(&self, configured: Bps) -> Result<Bps> {
        let maker = Bps::new(self.wallet.int_field("makerCommission")?)?;
        let taker = Bps::new(self.wallet.int_field("takerCommission")?)?;
        if maker.0 < 0 || taker.0 < 0 {
            return Err(invalid());
        }
        Bps::new(configured.0.max(maker.0).max(taker.0))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Inventory {
    event: DomainEvent,
    projection: Json,
}

impl Inventory {
    pub(super) fn obligations(&self) -> &[Json] {
        array(&self.projection, "external_orders").expect("validated inventory")
    }

    pub(super) fn restricted(&self) -> bool {
        inventory_schema(&self.event) != Ok(V4)
            || !self.obligations().is_empty()
            || self.projection.bool_field("bounded") != Ok(true)
            || self.projection.bool_field("history_proven") != Ok(true)
    }

    pub(super) fn to_json(&self) -> Json {
        Json::object()
            .set("event", self.event.to_json())
            .set("projection", self.projection.clone())
    }

    pub(super) fn from_json(row: &Json) -> Result<Self> {
        let state = Self {
            event: DomainEvent::from_json(row.get("event").ok_or_else(invalid)?)?,
            projection: row.get("projection").ok_or_else(invalid)?.clone(),
        };
        array(&state.projection, "external_orders")?;
        if state.to_json() != *row {
            return Err(invalid());
        }
        Ok(state)
    }
}

#[derive(Default)]
struct Debit {
    local_principal: Cash,
    local_fee: Cash,
    matched_reserve: Cash,
    local_shortfall: Cash,
    external_principal: Cash,
    external_fee: Cash,
}

fn money(value: Cash) -> Json {
    Json::str(value.to_canonical())
}
fn amount(row: &Json, key: &str) -> Result<Cash> {
    let value = Cash::parse(row.str_field(key)?)?;
    if value.is_negative() {
        return Err(invalid());
    }
    Ok(value)
}

fn native_key(scope: &Json, row: &Json) -> Result<Json> {
    let symbol = InstrumentId::new(row.str_field("symbol")?)?;
    let native = row.int_field("orderId")?;
    if native <= 0 {
        return Err(invalid());
    }
    Ok(scope
        .clone()
        .set("instrument", Json::str(symbol.as_str()))
        .set("native_id_type", Json::str("ORDER_ID"))
        .set("native_id", Json::str(native.to_string())))
}

fn known_order(
    row: &Json,
    key: &Json,
    base: &AssetId,
    quote: &AssetId,
    policy: &SpotFeePolicy,
    rate: Bps,
    cut: i64,
) -> Result<Json> {
    row.config_fields(
        "standalone Spot limit",
        &[
            "symbol",
            "clientOrderId",
            "origClientOrderId",
            "orderId",
            "origQty",
            "executedQty",
            "price",
            "side",
            "type",
            "timeInForce",
            "status",
            "orderListId",
            "updateTime",
        ],
    )?;
    let price = Price::parse(row.str_field("price")?)?;
    let qty = Qty::parse(row.str_field("origQty")?)?;
    let filled = Qty::parse(row.str_field("executedQty")?)?;
    let updated = row.int_field("updateTime")?;
    if !price.is_positive()
        || !qty.is_positive()
        || filled >= qty
        || row.str_field("type")? != "LIMIT"
        || row.str_field("timeInForce")? != "GTC"
        || row.int_field("orderListId")? != -1
        || updated <= 0
        || updated > cut
        || row.str_field("status")?
            != if filled.is_zero() {
                "NEW"
            } else {
                "PARTIALLY_FILLED"
            }
    {
        return Err(invalid());
    }
    let remaining = qty.checked_sub(filled)?;
    let side = row.str_field("side")?;
    let (asset, principal, on_debit) = match side {
        "BUY" => (
            quote,
            price.mul_qty_ceil(remaining)?,
            *policy == SpotFeePolicy::Quote,
        ),
        "SELL" => (base, Cash::from(remaining), *policy == SpotFeePolicy::Base),
        _ => return Err(invalid()),
    };
    if matches!(policy, SpotFeePolicy::Third { .. }) {
        return Err(invalid());
    }
    let fee = if on_debit {
        principal.fee_ceil(rate)?
    } else {
        Cash::ZERO
    };
    let alias = |name| -> Result<Json> {
        match row.get(name) {
            None | Some(Json::Null) => Ok(Json::Null),
            Some(Json::Str(s)) if !s.is_empty() && s.len() <= 36 && s.is_ascii() => {
                Ok(Json::str(s))
            }
            _ => Err(invalid()),
        }
    };
    let current = alias("clientOrderId")?;
    let original = alias("origClientOrderId")?;
    let mut missing = vec![Json::str("execution_owner")];
    if current == Json::Null {
        missing.push(Json::str("current_client_id"));
    }
    if original == Json::Null {
        missing.push(Json::str("original_client_id"));
    }
    Ok(Json::object()
        .set("native_key", key.clone())
        .set("attribution", Json::str("EXTERNAL"))
        .set("execution_state", Json::str("OPEN"))
        .set("native_status", Json::str(row.str_field("status")?))
        .set("current_client_id", current)
        .set("original_client_id", original)
        .set("missing", Json::array(missing))
        .set("source", Json::str(SOURCE))
        .set("observed_at_ms", Json::int(cut))
        .set("order_updated_at_ms", Json::int(updated))
        .set("side", Json::str(side))
        .set("price", Json::str(price.to_canonical()))
        .set("original_qty", Json::str(qty.to_canonical()))
        .set("cumulative_qty", Json::str(filled.to_canonical()))
        .set("remaining_qty", Json::str(remaining.to_canonical()))
        .set("asset", Json::str(asset.as_str()))
        .set("principal", money(principal))
        .set("fee_upper_bps", Json::int(rate.0))
        .set("fee_hold", money(fee))
        .set("required_hold", money(principal.checked_add(fee)?))
        .set("raw", row.clone()))
}

fn check_terms(previous: &Json, current: &Json) -> Result<()> {
    if ["native_key", "side", "price", "original_qty"]
        .iter()
        .any(|field| previous.get(field) != current.get(field))
        || amount(previous, "cumulative_qty")? > amount(current, "cumulative_qty")?
    {
        return Err(invalid());
    }
    Ok(())
}

impl EconomicCore {
    pub(super) fn empty_spot_prefix_active(&self) -> bool {
        self.account_observations.spot_inventory.as_deref()
            .is_some_and(|cut| inventory_schema(&cut.event) == Ok(EMPTY_PREFIX))
    }

    /// Latest v4 diagnostic only while its financial revision and local
    /// obligations still match. This proves neither venue freshness nor
    /// execution history. An unavailable estimate never releases a hold.
    pub fn spot_inventory(&self) -> Option<&Json> {
        let inventory = self.account_observations.spot_inventory.as_deref()?;
        if inventory.event.financial_revision != self.financial_revision
            || inventory_schema(&inventory.event) != Ok(V4)
        {
            return None;
        }
        // Opening balances can change outside the event stream. Rebuild only
        // the local basis on this diagnostic read, never on the write path.
        let cut = &inventory.projection;
        // Older carried amounts can omit a later fee increase. Keep the
        // archived version readable without treating it as a current bound.
        let observed = cut.int_field("observed_at_ms").ok()?;
        if cut
            .get(FEE_FLOORS)
            .and_then(Json::as_object)
            .is_some_and(|m| m.values().any(|v| v.get("legacy_min_bps").is_some()))
        {
            return None;
        }
        if cut.get(FEE_FLOORS).is_none()
            && inventory.obligations().iter().any(|fact| {
                fact.str_field("execution_state") == Ok("OPEN")
                    && fact
                        .int_field("observed_at_ms")
                        .is_ok_and(|at| at < observed)
            })
        {
            return None;
        }
        let basis = self.local_inventory_basis(cut.get("scope")?, V4).ok()?;
        (cut.get("basis")? == &basis).then_some(cut)
    }

    /// Historical observation, including legacy calculations and stale
    /// amounts. For a revision-checked estimate use `spot_inventory`.
    pub fn last_spot_inventory(&self) -> Option<&Json> {
        self.account_observations
            .spot_inventory
            .as_deref()
            .map(|s| &s.projection)
    }

    // Bind each order to its own debit and retain the asset-wide ledger total
    // for other reservations. Aliases never participate in the native key.
    fn local_inventory_basis(&self, scope: &Json, schema: &str) -> Result<Json> {
        if schema == MIXED && !self.pending_fills.is_empty() {
            return Err(invalid());
        }
        let mut local = BTreeMap::new();
        let mut unknown = 0i64;
        let supported = crate::native_order::NativeOrder {
            order_type: "LIMIT".to_owned(),
            time_in_force: Some("GTC".to_owned()),
            ..Default::default()
        };
        for order in self.orders_with_obligations() {
            let Some(id) = order.venue_order_id.as_ref() else {
                unknown += 1;
                continue;
            };
            let indexed = self
                .venue_index
                .get(&self.venue_order_key(&order.instrument, id))
                == Some(&order.id)
                && order.product == Product::Spot
                && order.venue == self.config.descriptor.venue;
            let compatible = order.native_order.as_ref() == Some(&supported);
            let certain = matches!(order.state, OrderState::Acked | OrderState::PartiallyFilled);
            // v2 excluded these bindings. Its stored digest must continue to
            // replay exactly, even when that left a conflicting external row.
            if schema == V2 && !(indexed && compatible && certain) {
                unknown += 1;
                continue;
            }
            if !indexed {
                return Err(invalid());
            }
            let native = scope
                .clone()
                .set("instrument", Json::str(order.instrument.as_str()))
                .set("native_id_type", Json::str("ORDER_ID"))
                .set("native_id", Json::str(id));
            let mut row = Json::object()
                .set("native_key", native.clone())
                .set("logical_order_id", Json::str(order.id.hex()))
                .set("strategy", Json::str(order.strategy.as_str()))
                .set("client_order_id", Json::str(order.client_order_id.as_str()))
                .set("side", Json::str(order.side.as_str()))
                .set("price", Json::str(order.price.to_canonical()))
                .set("original_qty", money(order.qty))
                .set("cumulative_qty", money(order.filled_qty));
            if per_order_reserves(schema) {
                let (asset, reserved) = match order.side {
                    Side::Buy => (&self.config.quote, order.reserved_cash),
                    Side::Sell => (
                        self.instrument_base(&order.instrument)
                            .ok_or_else(invalid)?,
                        order.reserved_qty,
                    ),
                };
                if reserved.is_negative() {
                    return Err(invalid());
                }
                row = row
                    .set("reserved_asset", Json::str(asset.as_str()))
                    .set("reserved_debit", money(reserved));
            }
            if schema == MIXED {
                if !compatible || !certain {
                    return Err(invalid());
                }
                row = row.set("local_state", Json::str(order.state.as_str()));
            } else if !compatible || !certain {
                row = row.set("local_state", Json::str(order.state.as_str())).set(
                    "restriction",
                    Json::str(if compatible {
                        "BOUND_LOCAL_STATE_UNCERTAIN"
                    } else {
                        "INCOMPATIBLE_LOCAL_ORDER"
                    }),
                );
            }
            if local.insert(Digest::of_json(&native).hex(), row).is_some() {
                return Err(invalid());
            }
        }
        let mut assets = BTreeMap::new();
        for asset in self.ledger.accounted_assets() {
            assets.insert(
                asset.as_str().to_owned(),
                Json::object()
                    .set("total", money(self.ledger.total(&asset)?))
                    .set("reserved", money(self.ledger.allocated_reserved(&asset)?)),
            );
        }
        Ok(Json::object()
            .set("local_orders", Json::Object(local))
            .set("unbound_local", Json::int(unknown))
            .set("assets", Json::Object(assets)))
    }

    fn inventory_basis(&self, scan: &SpotInventoryScan, schema: &str) -> Result<Json> {
        let scope = scan.scope();
        let basis = self.local_inventory_basis(&scope, schema)?;
        if schema != V2 {
            let local = basis
                .get("local_orders")
                .and_then(Json::as_object)
                .ok_or_else(invalid)?;
            // An indexed terminal or other incompatible historical key
            // cannot become a new external order by falling out of risk_orders.
            for row in scan.pages.iter().flat_map(|page| &page.orders) {
                let Ok(key) = native_key(&scope, row) else {
                    continue;
                };
                let symbol = InstrumentId::new(key.str_field("instrument")?)?;
                let id = self.venue_order_key(&symbol, key.str_field("native_id")?);
                if self
                    .venue_index
                    .get(&id)
                    .and_then(|id| self.orders.get(id))
                    .is_some_and(|order| order.instrument == symbol)
                    && !local.contains_key(&Digest::of_json(&key).hex())
                {
                    return Err(invalid());
                }
            }
        }
        Ok(basis)
    }

    fn order_fact(&self, key: &Json, row: &Json, rate: Bps, cut: i64) -> Result<Json> {
        let instrument = InstrumentId::new(key.str_field("instrument")?)?;
        let base = self.instrument_base(&instrument).ok_or_else(invalid)?;
        known_order(
            row,
            key,
            base,
            &self.config.quote,
            &self.config.descriptor.spot_fees,
            rate,
            cut,
        )
    }

    fn project_inventory(
        &self,
        scan: &SpotInventoryScan,
        basis: &Json,
        carry: &[Json],
        schema: &str,
        revalue: bool,
        prior_floors: Option<&Json>,
        has_retired: bool,
    ) -> Result<Json> {
        if prior_floors.is_some() && !revalue {
            return Err(invalid());
        }
        let mut floors = BTreeMap::new();
        let cut = scan.cut()?;
        let scope = scan.scope();
        let complete = scan.coverage(cut)?;
        let rate = scan.fee_bound(self.config.fee_bps).ok();
        let mut reasons = BTreeSet::new();
        if schema == ATTRIBUTED {
            // Linking an order cannot establish complete account history
            // or resolve a possible cancellation beyond the previous cut.
            reasons.insert("ATTRIBUTION_ONLY");
        }
        if is_unranged(schema) {
            // Even a complete, priced scan is only a quarantine record.
            reasons.insert("UNRANGED_QUARANTINE");
        }
        if !complete {
            reasons.insert("INCOMPLETE_OPEN_ORDER_COVERAGE");
        }
        if rate.is_none() {
            reasons.insert("FEE_BOUND_UNVERIFIED");
        }
        let unbound = basis.int_field("unbound_local")?;
        if schema == MIXED && unbound != 0 {
            return Err(invalid());
        }
        if unbound > 0 {
            reasons.insert("UNBOUND_LOCAL_ORDER");
        }
        let local = basis
            .get("local_orders")
            .and_then(Json::as_object)
            .ok_or_else(invalid)?;
        let mut external = BTreeMap::new();
        let mut seen = BTreeSet::new();
        let mut matched = BTreeMap::new();
        let mut uncertain = BTreeMap::new();
        for proof in local.values() {
            if schema == MIXED {
                let state = if amount(proof, "cumulative_qty")?.is_zero() {
                    OrderState::Acked
                } else {
                    OrderState::PartiallyFilled
                };
                if proof.str_field("local_state")? != state.as_str()
                    || proof.get("restriction").is_some()
                {
                    return Err(invalid());
                }
            }
            match proof.get("restriction").map(Json::as_str) {
                None => (),
                Some(Some("BOUND_LOCAL_STATE_UNCERTAIN")) if schema != V2 => {
                    reasons.insert("BOUND_LOCAL_STATE_UNCERTAIN");
                }
                Some(Some("INCOMPATIBLE_LOCAL_ORDER")) if schema != V2 => {
                    reasons.insert("INCOMPATIBLE_LOCAL_ORDER");
                }
                _ => return Err(invalid()),
            }
        }
        for fact in carry {
            let unresolved_row = fact.get("unresolved_evidence");
            if let Some(dispute) = unresolved_row {
                let raw = dispute.get("raw").ok_or_else(invalid)?;
                let expected = native_key(&scope, raw).unwrap_or(Json::Null);
                if schema == MIXED && expected == Json::Null
                    || dispute.get("scope") != Some(&scope)
                    || dispute.int_field("observed_at_ms")? > cut
                    || dispute.get("native_key") != Some(&expected)
                    || fact.get("native_key") != Some(&expected)
                {
                    return Err(invalid());
                }
            }
            let id = if fact.str_field("execution_state") == Ok("UNKNOWN") {
                let dispute = unresolved_row.ok_or_else(invalid)?;
                if &unresolved(dispute) != fact {
                    return Err(invalid());
                }
                dispute_id(dispute)
            } else {
                let raw = fact.get("raw").ok_or_else(invalid)?;
                let key = native_key(&scope, raw)?;
                let at = fact.int_field("observed_at_ms")?;
                let bound = Bps::new(fact.int_field("fee_upper_bps")?)?;
                let mut restored = self.order_fact(&key, raw, bound, at)?;
                if let Some(dispute) = unresolved_row {
                    restored = restored.set("unresolved_evidence", dispute.clone());
                }
                if at > cut || restored != *fact {
                    return Err(invalid());
                }
                Digest::of_json(&key).hex()
            };
            if external.insert(id, fact.clone()).is_some() {
                return Err(invalid());
            }
        }
        if schema != V2 && local.keys().any(|id| external.contains_key(id)) {
            // No implicit correction of a legacy collision or transfer of a
            // subsequently claimed external liability.
            return Err(invalid());
        }
        let mut debit = BTreeMap::<AssetId, Debit>::new();
        for (p, page) in scan.pages.iter().enumerate() {
            for (index, row) in page.orders.iter().enumerate() {
                let key = native_key(&scope, row).ok();
                if schema == MIXED && key.is_none() {
                    // A keyless row could duplicate a verified local order.
                    return Err(invalid());
                }
                if let Some(k) = &key {
                    if !seen.insert(Digest::of_json(k).hex()) {
                        return Err(invalid());
                    }
                }
                let fact = key
                    .as_ref()
                    .zip(rate)
                    .and_then(|(k, r)| self.order_fact(k, row, r, cut).ok());
                let (Some(key), Some(mut fact)) = (key.as_ref(), fact) else {
                    // Unknown identities are observations at a specific position,
                    // not synthetic orders. Equal rows are never merged by alias.
                    let dispute = Json::object()
                        .set("scope", scope.clone())
                        .set("page", Json::int(p as i64))
                        .set("row", Json::int(index as i64))
                        .set("observed_at_ms", Json::int(cut))
                        .set("raw", row.clone())
                        .set("native_key", key.clone().unwrap_or(Json::Null));
                    let id = dispute_id(&dispute);
                    if local.contains_key(&id) {
                        return Err(invalid());
                    }
                    // A native key still identifies one obligation if a later
                    // page loses a term. Preserve its last proven debit and
                    // first unresolved observation until a separate resolution.
                    let prior = external.entry(id).or_insert_with(|| unresolved(&dispute));
                    if prior.get("unresolved_evidence").is_none() {
                        *prior = std::mem::replace(prior, Json::Null)
                            .set("unresolved_evidence", dispute);
                    }
                    continue;
                };
                let id = Digest::of_json(key).hex();
                if let Some(proof) = local.get(&id) {
                    check_terms(proof, &fact)?;
                    let alias = proof.str_field("client_order_id")?;
                    if external.contains_key(&id)
                        || proof.get("cumulative_qty") != fact.get("cumulative_qty")
                        || !["original_client_id", "current_client_id"]
                            .iter()
                            .any(|name| fact.str_field(name) == Ok(alias))
                    {
                        return Err(invalid());
                    }
                    let entry = debit
                        .entry(AssetId::new(fact.str_field("asset")?)?)
                        .or_default();
                    entry.local_principal = entry
                        .local_principal
                        .checked_add(amount(&fact, "principal")?)?;
                    entry.local_fee = entry.local_fee.checked_add(amount(&fact, "fee_hold")?)?;
                    if per_order_reserves(schema) {
                        if proof.str_field("reserved_asset")? != fact.str_field("asset")? {
                            return Err(invalid());
                        }
                        let reserved = amount(proof, "reserved_debit")?;
                        let shortfall = amount(&fact, "required_hold")?
                            .checked_sub(reserved)?
                            .max(Cash::ZERO);
                        entry.matched_reserve = entry.matched_reserve.checked_add(reserved)?;
                        entry.local_shortfall = entry.local_shortfall.checked_add(shortfall)?;
                    }
                    if proof.get("restriction").is_some() {
                        uncertain.insert(id, proof.clone());
                    } else {
                        matched.insert(id, proof.clone());
                    }
                } else {
                    if let Some(old) = external.get(&id) {
                        if old.str_field("execution_state")? != "UNKNOWN" {
                            if revalue && !complete {
                                // An incomplete or stale page cannot establish
                                // a smaller balance or release a carried fee.
                                continue;
                            }
                            check_terms(old, &fact)?;
                            if old.int_field("order_updated_at_ms")?
                                > fact.int_field("order_updated_at_ms")?
                            {
                                return Err(invalid());
                            }
                        }
                        if let Some(dispute) = old.get("unresolved_evidence") {
                            fact = fact.set("unresolved_evidence", dispute.clone());
                        }
                    }
                    external.insert(id, fact);
                }
            }
        }
        if matched.len() + uncertain.len() != local.len() {
            if schema == MIXED {
                return Err(invalid());
            }
            reasons.insert("MISSING_LOCAL_ORDER");
        }
        for (id, fact) in &external {
            if fact.get("unresolved_evidence").is_some() {
                reasons.insert("UNRESOLVED_ORDER_EVIDENCE");
            }
            if fact.str_field("execution_state") == Ok("UNKNOWN") {
                continue;
            }
            if !seen.contains(id) {
                reasons.insert("MISSING_EXTERNAL_ORDER");
            }
            if !amount(fact, "cumulative_qty")?.is_zero() {
                reasons.insert("UNCLAIMED_EXECUTION");
            }
            let entry = debit
                .entry(AssetId::new(fact.str_field("asset")?)?)
                .or_default();
            entry.external_principal = entry
                .external_principal
                .checked_add(amount(fact, "principal")?)?;
            // The order fact is historical evidence. Reprice only the
            // separate resource estimate, including a known order whose
            // current row is malformed. A cheaper wallet alone cannot clear
            // a peak observed while that order was missing.
            let at = fact.int_field("observed_at_ms")?;
            let fee = if revalue && at < cut {
                let recorded = fact.int_field("fee_upper_bps")?;
                let prior = prior_floors.and_then(|m| m.get(id));
                let legacy = prior.and_then(|v| v.get("legacy_min_bps"));
                let retained = legacy
                    .or(prior)
                    .map(|v| v.as_i64().ok_or_else(invalid))
                    .transpose()?
                    .unwrap_or(recorded);
                let bound = Bps::new(
                    recorded
                        .max(retained)
                        .max(scan.peak_fee(self.config.fee_bps)),
                )?;
                let floor = if legacy.is_some() {
                    reasons.insert("FEE_HISTORY_UNVERIFIED");
                    Json::object().set("legacy_min_bps", Json::int(bound.0))
                } else {
                    Json::int(bound.0)
                };
                floors.insert(id.clone(), floor);
                let priced = self.order_fact(
                    fact.get("native_key").ok_or_else(invalid)?,
                    fact.get("raw").ok_or_else(invalid)?,
                    bound,
                    at,
                )?;
                amount(&priced, "fee_hold")?
            } else {
                amount(fact, "fee_hold")?
            };
            entry.external_fee = entry.external_fee.checked_add(fee)?;
        }
        if is_unranged(schema) && external.is_empty() && !(schema == EMPTY_PREFIX && has_retired) {
            return Err(invalid());
        }
        let resources = resources(basis, &scan.wallet, &debit, &mut reasons, schema)?;
        let projection = Json::object()
            .set("scope", scope)
            .set("source", Json::str(SOURCE))
            .set("observed_at_ms", Json::int(cut))
            .set("open_orders_complete", Json::Bool(complete))
            .set("history_proven", Json::Bool(false))
            .set("bounded", Json::Bool(reasons.is_empty()))
            .set(
                "restrictions",
                Json::array(reasons.into_iter().map(Json::str).collect()),
            )
            .set(
                "external_orders",
                Json::array(external.into_values().collect()),
            )
            .set("matched_local_orders", Json::Object(matched))
            .set("resources", Json::Object(resources))
            .set("basis", basis.clone());
        let projection = if prior_floors.is_some() || !floors.is_empty() {
            projection.set(FEE_FLOORS, Json::Object(floors))
        } else {
            projection
        };
        Ok(if schema != V2 {
            projection.set("uncertain_local_orders", Json::Object(uncertain))
        } else {
            projection
        })
    }

    // This binds the complete opening, including allocation ownership. Equal
    // aggregate wallet balances alone do not identify the recovered account.
    fn empty_prefix_basis(&self) -> Result<Digest> {
        if self.seq != 0
            || self.financial_revision != 0
            || self.last_event_id.is_some()
            || self.client_ranges.is_some()
            || self.client_range_pending()
            || self.next_client_ordinal != self.config.next_client_ordinal
            || !self.account_observations.is_empty()
            || !self.orders.is_empty()
            || !self.client_index.is_empty()
            || !self.venue_index.is_empty()
            || !self.decisions.is_empty()
            || !self.personal_requests.is_empty()
            || !self.transport_seen.is_empty()
            || !self.installed_reports.is_empty()
            || !self.fill_index.is_empty()
            || !self.pending_installs.is_empty()
            || !self.pending_instruments.is_empty()
            || !self.pending_redemptions.is_empty()
            || self.capital.pending_receipt().is_some()
            || self.has_unresolved_settlement()
            || !self.outbox.is_empty()
        {
            return Err(invalid());
        }
        for asset in self.ledger.accounted_assets() {
            if !self.ledger.allocated_reserved(&asset)?.is_zero() {
                return Err(invalid());
            }
        }
        Ok(self.semantic_digest())
    }

    fn bind_empty_prefix(
        &self,
        payload: Json,
        projection: &Json,
        epoch: u64,
        sequence: u64,
        event: Option<&DomainEvent>,
    ) -> Result<Json> {
        let saved = event.filter(|e| e.sequence <= self.seq);
        let (previous_epoch, opening) = if sequence == 1 {
            // The first event has no earlier quarantine to fall back on. Every
            // row must be priced, the scope stable and the wallet reconciled.
            if !projection.bool_field("open_orders_complete")?
                || array(projection, "restrictions")? != [Json::str("UNRANGED_QUARANTINE")]
                || event.is_some_and(|e| e.financial_revision != 1)
            {
                return Err(invalid());
            }
            let basis = match saved {
                None => self.empty_prefix_basis()?,
                Some(e) if self.seq == 1 => {
                    // A sequence-one image still contains the entire opening.
                    let mut opening = self.clone();
                    opening.account_observations.spot_inventory = None;
                    opening.seq = 0;
                    opening.financial_revision = 0;
                    opening.last_event_id = None;
                    opening.stream_epoch = e.stream_epoch;
                    opening.auth_generation = e.auth_generation;
                    opening.empty_prefix_basis()?
                }
                Some(e) => Digest::parse_hex(e.payload.str_field("opening_basis_digest")?)?,
            };
            (epoch - 1, basis)
        } else {
            // A later observation must inherit the verified opening from
            // the previous /3 event. Images retain the link, not the Journal.
            let origin = match saved {
                Some(e) => &e.payload,
                None => {
                    &self
                        .account_observations
                        .spot_inventory
                        .as_deref()
                        .ok_or_else(invalid)?
                        .event
                        .payload
                }
            };
            (
                origin.uint_field::<u64>("previous_writer_epoch")?,
                Digest::parse_hex(origin.str_field("opening_basis_digest")?)?,
            )
        };
        if previous_epoch == 0 || previous_epoch >= epoch || opening == Digest::ZERO {
            return Err(invalid());
        }
        Ok(payload
            .set("previous_writer_epoch", Json::int(previous_epoch as i64))
            .set("empty_prefix_sequence", Json::int(0))
            .set("empty_prefix_digest", Json::str(Digest::ZERO.hex()))
            .set("opening_basis_digest", Json::str(opening.hex())))
    }

    fn bind_inventory_origin(
        &self,
        schema: &str,
        payload: Json,
        projection: &Json,
        previous: Digest,
        event: Option<&DomainEvent>,
    ) -> Result<Json> {
        if !is_unranged(schema) {
            let range = self.client_range_head().ok_or_else(invalid)?;
            if self.stream_epoch <= range.stream_epoch
                || event.is_some_and(|e| {
                    e.sequence <= range.sequence || e.stream_epoch <= range.stream_epoch
                })
            {
                return Err(invalid());
            }
            return Ok(payload.set("range_event_id", Json::str(range.event_id.hex())));
        }

        // This controlled recovery lane cannot mint a client range or
        // reinterpret a local placement as a missing external order.
        let epoch = event.map_or(self.stream_epoch, |e| e.stream_epoch);
        let sequence = event.map_or_else(|| self.seq.saturating_add(1), |e| e.sequence);
        let first_empty = schema == EMPTY_PREFIX && sequence == 1;
        if self.client_range_head().is_some()
            || !self.account_observations.external_orders.is_empty()
            || !(2..=i64::MAX as u64).contains(&epoch)
            || !first_empty && !(2..=i64::MAX as u64).contains(&sequence)
            || schema != EMPTY_PREFIX && sequence == 2 && previous != Digest::ZERO
            || schema == EMPTY_PREFIX && first_empty != (previous == Digest::ZERO)
        {
            return Err(invalid());
        }
        if previous == Digest::ZERO {
            let basis = projection.get("basis").ok_or_else(invalid)?;
            let local = basis
                .get("local_orders")
                .and_then(Json::as_object)
                .ok_or_else(invalid)?;
            // Only /2 starts with local bindings. It survives their settlement.
            if basis.int_field("unbound_local")? != 0 || local.is_empty() == (schema == MIXED) {
                return Err(invalid());
            }
        }
        let payload = if schema == EMPTY_PREFIX {
            self.bind_empty_prefix(payload, projection, epoch, sequence, event)?
        } else {
            payload
        };

        // Replay must derive the immediately preceding local event from
        // the recovered prefix. An image only retains the recorded link.
        let local = match event {
            _ if first_empty => Digest::ZERO,
            Some(e) if e.sequence <= self.seq => {
                Digest::parse_hex(e.payload.str_field("previous_local_event")?)?
            }
            _ => {
                if !self.pending_installs.is_empty() || event.is_none() && !self.outbox.is_empty() {
                    return Err(invalid());
                }
                self.last_event_id.ok_or_else(invalid)?
            }
        };
        if !first_empty && local == Digest::ZERO
            || schema == EMPTY_PREFIX && sequence == 2 && local != previous
            || event.is_some_and(|e| e.event_id == local || e.event_id == previous)
        {
            return Err(invalid());
        }
        Ok(payload
            .set("mode", Json::str(self.config.descriptor.mode.as_str()))
            .set("writer_epoch", Json::int(epoch as i64))
            .set("previous_local_event", Json::str(local.hex()))
            .set("range_event_id", Json::Null))
    }

    #[allow(clippy::too_many_arguments)]
    fn inventory_payload(
        &self,
        schema: &str,
        placements: &[VenueReport],
        origins: Option<&Json>,
        scan: &SpotInventoryScan,
        projection: &Json,
        previous: Digest,
        generation: u64,
        logical: &LogicalTime,
        mono: &MonoTime,
        event: Option<&DomainEvent>,
    ) -> Result<Json> {
        let scope = &self.config.descriptor;
        if scope.mode != Mode::LiveControlled
            || scope.product != Product::Spot
            || scope.venue.as_str() != "binance"
            || scan.account != scope.account
            || scan.venue != scope.venue
            || self.client_range_pending()
            || logical.timeline_id != self.timeline
            || generation > i64::MAX as u64
            || logical.ticks_ns < 0
            || mono.ticks_ns < 0
            || mono.boot_namespace.is_empty()
        {
            return Err(invalid());
        }
        let payload = Json::object()
            .set("schema", Json::str(schema))
            .set("disposition", Json::str("SPOT_INVENTORY_OBSERVED"))
            .set(
                "stream_id",
                Json::str(crate::multidomain::journal_stream_id(&scope.risk_domain)),
            )
            .set("source", Json::str(SOURCE))
            .set("previous_inventory_event", Json::str(previous.hex()))
            .set(
                "projection_digest",
                Json::str(Digest::of_json(projection).hex()),
            )
            .set("scan", scan.json());
        let payload = if schema == ATTRIBUTED {
            self.validate_placements(scan, projection, previous, placements)?;
            payload.set(
                "placement_receipts",
                Json::array(placements.iter().map(VenueReport::to_json).collect()),
            )
        } else {
            payload
        };
        let payload = if schema == ATTRIBUTED || projection.get(FEE_FLOORS).is_some() {
            payload.set("carry_rule", Json::str(CARRY_RULE))
        } else {
            payload
        };
        let payload = self.bind_inventory_origin(schema, payload, projection, previous, event)?;
        let payload = self.bind_spot_origins(payload, projection, origins, event)?;
        let payload = if schema == EMPTY_PREFIX {
            origins::open_prefix::bind(self, payload, projection, event)?
        } else {
            payload
        };
        Ok(external_order::bind_envelope(
            payload, generation, logical, mono,
        ))
    }

    fn next_inventory(
        &self,
        scan: &SpotInventoryScan,
        schema: &str,
        revalue: bool,
        placements: &[VenueReport],
        origins: Option<&Json>,
    ) -> Result<Option<(Json, Digest, Option<DomainLedger>)>> {
        let cut = scan.cut()?;
        let mut posted = None;
        let mut carry = Vec::new();
        let mut previous = Digest::ZERO;
        let mut retired = false;
        let mut legacy_minima = BTreeMap::new();
        if let Some(old) = self.account_observations.spot_inventory.as_deref() {
            let prior = inventory_schema(&old.event)?;
            if (is_unranged(prior) || is_unranged(schema)) && prior != schema
                || matches!((prior, schema), (V3, V2) | (V4 | ATTRIBUTED, V2 | V3))
            {
                return Err(invalid());
            }
            if old.event.payload.get("scan") == Some(&scan.json()) {
                // Only a newer venue cut can supersede a legacy calculation.
                return if prior == schema && attribution::receipts(&old.event)? == placements {
                    Ok(None)
                } else {
                    Err(invalid())
                };
            }
            if old.projection.get("scope") != Some(&scan.scope())
                || old.projection.int_field("observed_at_ms")? >= cut
            {
                return Err(invalid());
            }
            if revalue && old.projection.get(FEE_FLOORS).is_none() {
                // Legacy images kept only the last wallet. Seed a known
                // minimum, never claim the peak across earlier missing cuts.
                let at = old.projection.int_field("observed_at_ms")?;
                let mut saved_peak = None;
                for row in old.obligations() {
                    if row.str_field("execution_state") == Ok("OPEN")
                        && row.int_field("observed_at_ms")? < at
                    {
                        let peak = match saved_peak {
                            Some(peak) => peak,
                            None => {
                                let saved = SpotInventoryScan::read(
                                    old.event.payload.get("scan").ok_or_else(invalid)?,
                                )?;
                                let peak = saved.peak_fee(self.config.fee_bps);
                                saved_peak = Some(peak);
                                peak
                            }
                        };
                        let id = Digest::of_json(row.get("native_key").ok_or_else(invalid)?).hex();
                        legacy_minima
                            .insert(id, Json::object().set("legacy_min_bps", Json::int(peak)));
                    }
                }
            }
            carry.extend_from_slice(old.obligations());
            if schema == EMPTY_PREFIX {
                retired = self.retire_empty_cancellation(old, scan, origins, &mut carry)?;
                posted = self.settled_inventory(old, scan, origins, &mut carry)?;
                retired |= posted.is_some() || old.event.payload.get(origins::FIELD).is_some_and(|p| p.get(origins::PAID).is_some());
            }
            previous = old.event.event_id;
        } else if let Some(old) = self.account_observations.external_orders.values().next() {
            if is_unranged(schema) {
                return Err(invalid());
            }
            // The v1 reader is retained. Import its exact debit into the first
            // account cut even if this scan no longer lists the original order.
            let payload = &old.payload;
            let key = payload.get("native_key").ok_or_else(invalid)?;
            let raw = array(payload.get("evidence").ok_or_else(invalid)?, "orders")?
                .first()
                .ok_or_else(invalid)?;
            let at = payload.int_field("observed_at_ms")?;
            if native_key(&scan.scope(), raw)? != *key || at > cut {
                return Err(invalid());
            }
            carry.push(self.order_fact(
                key,
                raw,
                Bps::new(payload.int_field("fee_upper_bps")?)?,
                at,
            )?);
            previous = old.event_id;
        }
        let basis = if let Some(ledger) = &posted {
            let mut staged = self.clone();
            staged.ledger = ledger.clone();
            staged.inventory_basis(scan, schema)?
        } else {
            self.inventory_basis(scan, schema)?
        };
        if schema == ATTRIBUTED {
            self.retire_placed_holds(scan, &mut carry, placements)?;
        }
        let seed = (!legacy_minima.is_empty()).then_some(Json::Object(legacy_minima));
        Ok(Some((
            self.project_inventory(
                scan,
                &basis,
                &carry,
                schema,
                revalue,
                self.account_observations
                    .spot_inventory
                    .as_ref()
                    .and_then(|old| old.projection.get(FEE_FLOORS))
                    .or(seed.as_ref()),
                retired,
            )?,
            previous,
            posted,
        )))
    }

    /// A diagnostic resource cut. This grants no authority, including after an
    /// empty complete page or a matching alias. The Service must still prove D.
    #[cfg(any(test, feature = "client-range-fixtures"))]
    pub fn observe_spot_inventory(
        &mut self,
        scan: &SpotInventoryScan,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<bool> {
        self.record_spot_inventory(scan, logical, mono, V4)
    }

    /// Quarantine an external obligation discovered after recovering a legacy
    /// controlled Spot prefix. The caller must verify Journal durability first.
    /// Missing orders stay reserved until separate resolution is available.
    #[cfg(any(test, feature = "client-range-fixtures"))]
    pub fn observe_unranged_spot_inventory(
        &mut self,
        scan: &SpotInventoryScan,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<bool> {
        let schema = match self.account_observations.spot_inventory.as_deref() {
            Some(old) => {
                let prior = inventory_schema(&old.event)?;
                if !is_unranged(prior) {
                    return Err(invalid());
                }
                prior
            }
            None if self.orders_with_obligations().next().is_some() => MIXED,
            None => UNRANGED,
        };
        self.record_spot_inventory(scan, logical, mono, schema)
    }

    /// Record the first controlled quarantine after Runtime verifies the
    /// preceding writer's explicit zero watermark and the current Journal head.
    /// Absence of a watermark is not proof of an empty prefix.
    #[cfg(any(test, feature = "client-range-fixtures"))]
    pub fn observe_empty_prefix_spot_inventory(
        &mut self,
        previous_epoch: u64,
        scan: &SpotInventoryScan,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<bool> {
        if self.seq != 0
            || previous_epoch == 0
            || previous_epoch.checked_add(1) != Some(self.stream_epoch)
        {
            return Err(invalid());
        }
        self.record_spot_inventory(scan, logical, mono, EMPTY_PREFIX)
    }

    #[cfg(any(test, feature = "client-range-fixtures"))]
    fn record_spot_inventory(
        &mut self,
        scan: &SpotInventoryScan,
        logical: &LogicalTime,
        mono: &MonoTime,
        schema: &str,
    ) -> Result<bool> {
        self.record_spot_cut(scan, logical, mono, schema, &[], None)
    }

    #[cfg(any(test, feature = "client-range-fixtures"))]
    fn record_spot_cut(
        &mut self,
        scan: &SpotInventoryScan,
        logical: &LogicalTime,
        mono: &MonoTime,
        schema: &str,
        placements: &[VenueReport],
        origins: Option<&Json>,
    ) -> Result<bool> {
        if self.seq >= i64::MAX as u64 || self.financial_revision >= i64::MAX as u64 {
            return Err(invalid());
        }
        let Some((projection, previous, posted)) =
            self.next_inventory(scan, schema, per_order_reserves(schema), placements, origins)?
        else {
            if origins.is_some() && origins != self.account_observations.spot_inventory
                .as_deref().and_then(|old| old.event.payload.get(origins::FIELD)) {
                return Err(invalid());
            }
            return Ok(false);
        };
        let payload = self.inventory_payload(
            schema,
            placements,
            origins,
            scan,
            &projection,
            previous,
            self.auth_generation,
            logical,
            mono,
            None,
        )?;
        if let Some(ledger) = posted {
            self.ledger = ledger;
        }
        self.issue_account_observation(payload, None, None, logical, mono);
        let event = self
            .outbox
            .last()
            .expect("account observation just issued")
            .clone();
        self.account_observations.spot_inventory = Some(Box::new(Inventory { event, projection }));
        Ok(true)
    }

    fn checked_inventory_event(
        &self,
        event: &DomainEvent,
        scan: &SpotInventoryScan,
        projection: &Json,
        previous: Digest,
    ) -> Result<()> {
        let expected = self.inventory_payload(
            inventory_schema(event)?,
            &attribution::receipts(event)?,
            event.payload.get(origins::FIELD),
            scan,
            projection,
            previous,
            event.auth_generation,
            &event.logical_time,
            &event.mono_time,
            Some(event),
        )?;
        if event.payload != expected
            || event.event_type != DomainEventType::RecoveryObserved
            || event.provenance != "economic-core"
            || event.logical_run != self.config.logical_run
            || event.domain_id != self.config.descriptor.risk_domain
            || event.stream_epoch > self.stream_epoch
            || event.order_ref.is_some()
            || event.attempt_ref.is_some()
            || event.strategy_instance.is_some()
            || event.fill_ref.is_some()
            || !event.causal_refs.is_empty()
            || event.auth_generation > self.auth_generation
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn replay_spot_inventory(&mut self, event: &DomainEvent) -> Result<()> {
        let scan = SpotInventoryScan::read(event.payload.get("scan").ok_or_else(invalid)?)?;
        let (projection, previous, posted) = self
            .next_inventory(
                &scan,
                inventory_schema(event)?,
                revalues_missing(event)?,
                &attribution::receipts(event)?,
                event.payload.get(origins::FIELD),
            )?
            .ok_or_else(invalid)?;
        self.checked_inventory_event(event, &scan, &projection, previous)?;
        if let Some(ledger) = posted {
            self.ledger = ledger;
        }
        self.account_observations.spot_inventory = Some(Box::new(Inventory {
            event: event.clone(),
            projection,
        }));
        Ok(())
    }

    pub(super) fn check_inventory_redelivery(&self, event: &DomainEvent) -> Result<()> {
        let latest = self
            .account_observations
            .spot_inventory
            .as_deref()
            .ok_or_else(invalid)?;
        if latest.event == *event {
            return Ok(());
        }
        // The ordinary replay index authenticates the payload and sequence.
        // Validate the envelope fields excluded from the event ID separately.
        // A restored snapshot has no such older index, so it fails closed.
        if event.sequence >= latest.event.sequence
            || self.replay_seen.get(&(event.stream_epoch, event.sequence)) != Some(&event.event_id)
            || event.provenance != "economic-core"
            || event.strategy_instance.is_some()
            || !event.causal_refs.is_empty()
            || event.auth_generation > i64::MAX as u64
            || event.payload
                != external_order::bind_envelope(
                    event.payload.clone(),
                    event.auth_generation,
                    &event.logical_time,
                    &event.mono_time,
                )
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn validate_spot_inventory(&self) -> Result<()> {
        let Some(inventory) = self.account_observations.spot_inventory.as_deref() else {
            return Ok(());
        };
        let event = &inventory.event;
        let scan = SpotInventoryScan::read(event.payload.get("scan").ok_or_else(invalid)?)?;
        let projection = &inventory.projection;
        let schema = inventory_schema(event)?;
        let previous = Digest::parse_hex(event.payload.str_field("previous_inventory_event")?)?;
        self.checked_inventory_event(event, &scan, projection, previous)?;
        let basis = projection.get("basis").ok_or_else(invalid)?;
        let carry = if is_unranged(schema) && previous == Digest::ZERO {
            // No older external orders can be inferred at the first cut.
            &[][..]
        } else {
            inventory.obligations()
        };
        if event.sequence > self.seq
            || event.financial_revision > self.financial_revision
            || event.financial_revision == 0
            || event.sequence == self.seq
                && (self.last_event_id != Some(event.event_id)
                    || event.financial_revision != self.financial_revision
                    || self.inventory_basis(&scan, schema)? != *basis)
            || self
                .account_observations
                .external_orders
                .values()
                .any(|legacy| {
                    legacy.sequence >= event.sequence
                        || inventory
                            .obligations()
                            .iter()
                            .all(|fact| fact.get("native_key") != legacy.payload.get("native_key"))
                })
            || self.project_inventory(
                &scan,
                basis,
                carry,
                schema,
                revalues_missing(event)?,
                projection.get(FEE_FLOORS),
                event.payload.get(origins::FIELD).is_some_and(|p| p.get(origins::RETIRED).is_some() || p.get(origins::PAID).is_some()),
            )? != *projection
        {
            return Err(invalid());
        }
        Ok(())
    }
}

fn dispute_id(dispute: &Json) -> String {
    let identity = dispute
        .get("native_key")
        .filter(|key| **key != Json::Null)
        .unwrap_or(dispute);
    Digest::of_json(identity).hex()
}

fn unresolved(dispute: &Json) -> Json {
    let mut missing = vec![Json::str("execution_owner")];
    for field in [
        "symbol",
        "orderId",
        "price",
        "side",
        "origQty",
        "executedQty",
        "status",
        "clientOrderId",
        "origClientOrderId",
        "updateTime",
    ] {
        if dispute
            .get("raw")
            .and_then(|raw| raw.get(field))
            .is_none_or(|v| *v == Json::Null)
        {
            missing.push(Json::str(field));
        }
    }
    Json::object()
        .set("attribution", Json::str("EXTERNAL"))
        .set("execution_state", Json::str("UNKNOWN"))
        .set("missing", Json::array(missing))
        .set("source", Json::str(SOURCE))
        .set(
            "native_key",
            dispute.get("native_key").cloned().unwrap_or(Json::Null),
        )
        .set(
            "reason",
            Json::str(if dispute.get("native_key") == Some(&Json::Null) {
                "INCOMPLETE_KEY"
            } else {
                "UNSUPPORTED_TERMS"
            }),
        )
        .set("unresolved_evidence", dispute.clone())
}

fn resources(
    basis: &Json,
    wallet: &Json,
    debits: &BTreeMap<AssetId, Debit>,
    reasons: &mut BTreeSet<&'static str>,
    schema: &str,
) -> Result<BTreeMap<String, Json>> {
    let assets = basis
        .get("assets")
        .and_then(Json::as_object)
        .ok_or_else(invalid)?;
    let mut balances = BTreeMap::new();
    for row in array(wallet, "balances").unwrap_or_default() {
        let Ok(name) = row.str_field("asset") else {
            reasons.insert("INCOMPLETE_BALANCE");
            continue;
        };
        if balances.insert(name, row).is_some() {
            return Err(invalid());
        }
        if !assets.contains_key(name)
            && (amount(row, "free") != Ok(Cash::ZERO) || amount(row, "locked") != Ok(Cash::ZERO))
        {
            reasons.insert("UNTRACKED_ASSET");
        }
    }
    let mut result = BTreeMap::new();
    for (name, basis) in assets {
        let asset = AssetId::new(name)?;
        let total = amount(basis, "total")?;
        let reserved = amount(basis, "reserved")?;
        let Some((free, locked)) = balances
            .get(name.as_str())
            .and_then(|row| amount(row, "free").ok().zip(amount(row, "locked").ok()))
        else {
            reasons.insert("INCOMPLETE_BALANCE");
            continue;
        };
        if free.checked_add(locked)? != total {
            reasons.insert("BALANCE_MISMATCH");
        }
        let zero = Debit::default();
        let debit = debits.get(&asset).unwrap_or(&zero);
        let principal = debit
            .local_principal
            .checked_add(debit.external_principal)?;
        let overlap = locked.min(principal);
        let local = if per_order_reserves(schema) {
            // The ledger includes every reserve. A price improvement held on
            // one order cannot pay the fee shortfall on another order.
            if debit.matched_reserve > reserved {
                return Err(invalid());
            }
            reserved.checked_add(debit.local_shortfall)?
        } else {
            // Preserve v2/v3 digests, including their asset-wide netting.
            debit
                .local_principal
                .checked_add(debit.local_fee)?
                .max(reserved)
        };
        let external = debit.external_principal.checked_add(debit.external_fee)?;
        let required = local.checked_add(external)?;
        let additional = required.checked_sub(overlap)?;
        let held = locked.checked_add(additional)?;
        if held > total {
            reasons.insert("ASSET_DEFICIT");
        }
        if locked > principal {
            reasons.insert("UNMATCHED_LOCK");
        }
        result.insert(
            name.clone(),
            Json::object()
                .set("total", money(total))
                .set("venue_free", money(free))
                .set("venue_locked", money(locked))
                .set("local_reserved", money(reserved))
                .set("local_required", money(local))
                .set("external_principal", money(debit.external_principal))
                .set("external_fee", money(debit.external_fee))
                .set("external_required", money(external))
                .set("lock_overlap", money(overlap))
                .set("additional_hold", money(additional))
                .set("effective_hold", money(held))
                .set(
                    "usable",
                    money(free.checked_sub(additional)?.max(Cash::ZERO)),
                ),
        );
    }
    if debits
        .keys()
        .any(|asset| !assets.contains_key(asset.as_str()))
    {
        reasons.insert("MISSING_ASSET");
    }
    if !reasons.is_empty() {
        for row in result.values_mut() {
            *row = std::mem::replace(row, Json::Null).set("usable", Json::Null);
        }
    }
    Ok(result)
}
