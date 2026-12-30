//! Independent Spot account-history proof. Unidentified commitments remain
//! additional liabilities, with no credit against the disputed local holds.
use super::*;
use crate::capital::CapitalAccountLiability;
use crate::ids::AccountId;
use crate::native_order::NativeOrder;
use std::collections::{BTreeMap, BTreeSet};

const FIELD: &str = "independent_spot_sale";
const SCHEMA: &str = "myrmeon-controlled-independent-spot-sale/1";
const COUNTED: &str = "myrmeon-controlled-independent-spot-sale/2";
const RECOVERED: &str = "myrmeon-controlled-independent-spot-sale/3";
const BOUND: &str = "myrmeon-controlled-independent-spot-sale/4";
const NATIVE: &str = "myrmeon-native-independent-spot-sale/5";
const BOUNDED: &str = "myrmeon-native-independent-spot-order/7";
#[path = "independent_portfolio.rs"]
mod portfolio;
const VALID_NS: i64 = 1_000_000_000;

fn invalid() -> EconError {
    EconError::Conflict {
        what: "independent Spot sale requires a complete, current, disjoint account cut",
    }
}

fn rows<'a>(value: &'a Json, key: &str) -> Result<&'a [Json]> {
    value
        .get(key)
        .and_then(Json::as_array)
        .map(Vec::as_slice)
        .ok_or_else(invalid)
}

fn standalone() -> NativeOrder {
    NativeOrder {
        order_type: "LIMIT".into(),
        time_in_force: Some("GTC".into()),
        ..Default::default()
    }
}

fn strict_limit(terms: &NativeOrder) -> bool {
    matches!(terms.time_in_force.as_deref(), Some("GTC" | "IOC"))
        && *terms
            == NativeOrder {
                time_in_force: terms.time_in_force.clone(),
                ..standalone()
            }
}

/// The adapter authenticates the UID and credential revision, then supplies
/// the complete responses under one stable account bracket.
/// Construction alone does not authorize an order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndependentSpotEvidence {
    scan: SpotInventoryScan,
    history: Vec<Json>,
    credential_revision: Digest,
    identity: Option<(i64, Digest)>,
    native: Option<Digest>,
    bounded: bool,
    head: Digest,
    observed: MonoTime,
    cut_ms: i64,
    valid_until: i64,
    recovery: Option<Json>,
}

impl IndependentSpotEvidence {
    /// The adapter verifies the lease for this UID. Persist the non-secret
    /// inputs so replay can independently rederive the confirmed grant pin.
    pub fn controlled_binding(uid: i64, revision: i64, lane: Digest) -> Digest {
        Self::controlled_account_binding("synthetic", uid, revision, lane)
    }

    pub fn matches_lane(&self, revision: i64, lane: Digest, native_required: bool) -> bool {
        (!native_required || self.native.is_some())
            && self.identity == Some((revision, lane))
            && self.identity_verified()
    }

    pub fn controlled_account_binding(
        account: &str,
        uid: i64,
        revision: i64,
        lane: Digest,
    ) -> Digest {
        Digest::of_json(
            &Json::object()
                .set("schema", Json::str("myrmeon-controlled-spot-revision/2"))
                .set("account", Json::str(account))
                .set("native_uid", Json::int(uid))
                .set("revision", Json::int(revision))
                .set("lane", Json::str(lane.hex())),
        )
    }

    pub fn with_controlled_identity(mut self, revision: i64, lane: Digest) -> Result<Self> {
        if self.bounded
            || self.identity.is_some()
            || revision <= 0
            || lane == Digest::ZERO
            || !self.has_history_counts()
            || self.credential_revision
                != Self::controlled_account_binding(
                    self.scan.account.as_str(),
                    self.native_uid(),
                    revision,
                    lane,
                )
        {
            return Err(invalid());
        }
        self.identity = Some((revision, lane));
        Ok(self)
    }

    /// A checksum for the authenticated adapter cut. It cannot authorize a
    /// writer, select an account or replace the independently verified lease.
    pub fn native_commitment(&self, revision: i64, lane: Digest) -> Digest {
        Digest::of_json(
            &self
                .raw_cut()
                .set(
                    "schema",
                    Json::str(if self.bounded { BOUNDED } else { NATIVE }),
                )
                .set("revision", Json::int(revision))
                .set("lane", Json::str(lane.hex())),
        )
    }

    pub fn with_native_identity(
        mut self,
        revision: i64,
        lane: Digest,
        binding: Digest,
        history_commitment: Digest,
    ) -> Result<Self> {
        if self.identity.is_some()
            || revision <= 0
            || lane == Digest::ZERO
            || binding == Digest::ZERO
            || binding != self.credential_revision
            || !self.has_history_counts()
            || history_commitment == Digest::ZERO
            || self.native_commitment(revision, lane) != history_commitment
        {
            return Err(invalid());
        }
        self.identity = Some((revision, lane));
        self.native = Some(history_commitment);
        Ok(self)
    }

    fn identity_verified(&self) -> bool {
        if self.bounded && (self.native.is_none() || self.recovery.is_some()) {
            return false;
        }
        if let Some((revision, lane)) = self.identity {
            if let Some(digest) = self.native {
                return self.has_history_counts()
                    && digest == self.native_commitment(revision, lane);
            }
            return self.has_history_counts()
                && self.credential_revision
                    == Self::controlled_account_binding(
                        self.scan.account.as_str(),
                        self.native_uid(),
                        revision,
                        lane,
                    );
        }
        #[cfg(feature = "client-range-fixtures")]
        if self.credential_revision == Self::fixture_binding(self.native_uid()) {
            return true;
        }
        false
    }

    /// UID binding of this single synthetic credential, shared with the
    /// controlled adapter. This is not authentication of real exchange data.
    #[cfg(feature = "client-range-fixtures")]
    pub fn fixture_binding(uid: i64) -> Digest {
        Digest::of_json(
            &Json::object()
                .set("schema", Json::str("myrmeon-controlled-spot-revision/1"))
                .set("account", Json::str("synthetic"))
                .set("native_uid", Json::int(uid))
                .set("revision", Json::str("test credential revision")),
        )
    }

    pub fn new(
        scan: SpotInventoryScan,
        history: Vec<Json>,
        credential_revision: Digest,
        head: Digest,
        observed_mono: MonoTime,
    ) -> Result<Self> {
        Self::build(
            scan,
            history,
            credential_revision,
            head,
            observed_mono,
            false,
        )
    }

    /// Only the authenticated native reader can supply an opening-to-current
    /// cut. The returned value needs the matching /7 native commitment before
    /// it can enter even the read-only portfolio check.
    pub fn new_bounded(
        scan: SpotInventoryScan,
        history: Vec<Json>,
        credential_revision: Digest,
        head: Digest,
        observed_mono: MonoTime,
    ) -> Result<Self> {
        Self::build(
            scan,
            history,
            credential_revision,
            head,
            observed_mono,
            true,
        )
    }

    pub fn bounded_orders(&self) -> bool {
        self.bounded && self.native.is_some()
    }

    fn build(
        scan: SpotInventoryScan,
        history: Vec<Json>,
        credential_revision: Digest,
        head: Digest,
        observed_mono: MonoTime,
        bounded: bool,
    ) -> Result<Self> {
        let [page] = scan.pages.as_slice() else {
            return Err(invalid());
        };
        let cut_ms = scan.wallet.int_field("updateTime")?;
        if cut_ms <= 0
            || scan.native_uid <= 0
            || scan.wallet.int_field("uid")? != scan.native_uid
            || scan.wallet.str_field("accountType")? != "SPOT"
            || scan.after.as_ref() != Some(&scan.wallet)
            || !scan.wallet.bool_field("openOrdersComplete")?
            || scan.wallet.get("nextCursor") != Some(&Json::Null)
            || scan.wallet.uint_field::<usize>("openOrderCount")? != page.orders.len()
            || page.orders.is_empty()
            || page.orders.len() > 4096
            || page.observed_ms != cut_ms
            || page.cursor.is_some()
            || page.next_cursor.is_some()
            || !(1..=4096).contains(&history.len())
            || (!bounded && history.len() == 1)
            || credential_revision == Digest::ZERO
            || head == Digest::ZERO
            || observed_mono.boot_namespace.is_empty()
            || observed_mono.ticks_ns < 0
        {
            return Err(invalid());
        }
        let valid_until = observed_mono
            .ticks_ns
            .checked_add(VALID_NS)
            .ok_or_else(invalid)?;
        let evidence = Self {
            scan,
            history,
            credential_revision,
            head,
            identity: None,
            native: None,
            bounded,
            observed: observed_mono,
            cut_ms,
            valid_until,
            recovery: None,
        };
        if bounded
            || evidence.has_history_counts()
            || evidence.scan.wallet.get("historyFromId").is_some()
        {
            evidence.check_history_counts()?;
        }
        Ok(evidence)
    }

    /// A counted response from the controlled peer or the native reader.
    /// The latter derives counts only after reconciling the full opening
    /// history. A short page alone cannot establish completeness.
    pub fn has_history_counts(&self) -> bool {
        self.scan.wallet.get("tradeCounts").is_some()
    }

    fn check_history_counts(&self) -> Result<()> {
        let wallet = &self.scan.wallet;
        let counts = wallet
            .get("tradeCounts")
            .and_then(Json::as_object)
            .ok_or_else(invalid)?;
        if wallet.int_field("historyFromId")? != 0 || counts.len() != self.history.len() {
            return Err(invalid());
        }
        let mut seen = std::collections::BTreeSet::new();
        for page in &self.history {
            page.config_fields(
                "controlled Spot history",
                &[
                    "uid",
                    "updateTime",
                    "symbol",
                    "fromId",
                    "limit",
                    "nextCursor",
                    "trades",
                ],
            )?;
            let symbol = page.str_field("symbol")?;
            let trades = rows(page, "trades")?;
            if !seen.insert(symbol)
                || page.int_field("uid")? != self.scan.native_uid
                || page.int_field("updateTime")? != self.cut_ms
                || page.int_field("fromId")? != 0
                || !matches!(page.int_field("limit")?, 1000 | 4000)
                || page.get("nextCursor") != Some(&Json::Null)
                || trades.len() >= page.uint_field::<usize>("limit")?
                || counts.get(symbol) != Some(&Json::int(trades.len() as i64))
                || trades
                    .iter()
                    .any(|trade| trade.str_field("symbol") != Ok(symbol))
            {
                return Err(invalid());
            }
        }
        Ok(())
    }

    fn schema(&self) -> &'static str {
        if self.bounded {
            BOUNDED
        } else if self.native.is_some() {
            NATIVE
        } else if self.identity.is_some() {
            BOUND
        } else if self.recovery.is_some() {
            RECOVERED
        } else if self.has_history_counts() {
            COUNTED
        } else {
            SCHEMA
        }
    }

    pub fn valid_until_mono_ns(&self) -> i64 {
        self.valid_until
    }
    pub fn credential_revision(&self) -> Digest {
        self.credential_revision
    }
    pub fn observed_mono(&self) -> &MonoTime {
        &self.observed
    }
    pub fn observed_ms(&self) -> i64 {
        self.cut_ms
    }
    pub fn native_uid(&self) -> i64 {
        self.scan.native_uid
    }

    fn current_ms(&self, mono: &MonoTime) -> Result<u64> {
        let elapsed = mono.checked_diff(&self.observed)?;
        if !(0..VALID_NS).contains(&elapsed) {
            return Err(invalid());
        }
        Ok(self.cut_ms as u64 + (elapsed as u64).div_ceil(1_000_000))
    }

    // The only supported page is complete, uncursored and simultaneous.
    // Reconstruct those invariants on read and regenerate the whole event.
    fn row(&self) -> Json {
        let row = self.cut().set("schema", Json::str(self.schema()));
        match &self.recovery {
            Some(context) => row.set("recovery", context.clone()),
            None => row,
        }
    }

    fn raw_cut(&self) -> Json {
        Json::object()
            .set("account", Json::str(self.scan.account.as_str()))
            .set("venue", Json::str(self.scan.venue.as_str()))
            .set("uid", Json::int(self.scan.native_uid))
            .set(
                "credential_revision",
                Json::str(self.credential_revision.hex()),
            )
            .set("head", Json::str(self.head.hex()))
            .set(
                "boot_namespace",
                Json::str(self.observed.boot_namespace.clone()),
            )
            .set("observed_ns", Json::int(self.observed.ticks_ns))
            .set("observed_ms", Json::int(self.cut_ms))
            .set("wallet", self.scan.wallet.clone())
            .set("after", self.scan.after.clone().unwrap_or(Json::Null))
            .set("orders", Json::array(self.scan.pages[0].orders.clone()))
            .set("history", Json::array(self.history.clone()))
    }

    fn cut(&self) -> Json {
        let mut row = self.raw_cut();
        if let Some(digest) = self.native {
            row = row.set("history_commitment", Json::str(digest.hex()));
        }
        match self.identity {
            Some((revision, lane)) => row
                .set("revision", Json::int(revision))
                .set("lane", Json::str(lane.hex())),
            None => row,
        }
    }

    fn read(row: &Json) -> Result<Self> {
        let scan = SpotInventoryScan {
            account: AccountId::new(row.str_field("account")?)?,
            venue: VenueId::new(row.str_field("venue")?)?,
            native_uid: row.int_field("uid")?,
            wallet: row.get("wallet").ok_or_else(invalid)?.clone(),
            after: row.get("after").cloned(),
            pages: vec![SpotInventoryPage {
                cursor: None,
                next_cursor: None,
                observed_ms: row.int_field("observed_ms")?,
                orders: rows(row, "orders")?.to_vec(),
            }],
        };
        let schema = row.str_field("schema")?;
        if (schema == BOUNDED && row.get("recovery").is_some())
            || (matches!(schema, NATIVE | BOUNDED) != row.get("history_commitment").is_some())
            || (schema != BOUNDED && row.get("position_mark").is_some())
        {
            return Err(invalid());
        }
        let mut evidence = Self::build(
            scan,
            rows(row, "history")?.to_vec(),
            Digest::parse_hex(row.str_field("credential_revision")?)?,
            Digest::parse_hex(row.str_field("head")?)?,
            MonoTime::new(
                row.str_field("boot_namespace")?,
                row.int_field("observed_ns")?,
            ),
            schema == BOUNDED,
        )?;
        if matches!(schema, NATIVE | BOUNDED) {
            let binding = evidence.credential_revision;
            evidence = evidence.with_native_identity(
                row.int_field("revision")?,
                Digest::parse_hex(row.str_field("lane")?)?,
                binding,
                Digest::parse_hex(row.str_field("history_commitment")?)?,
            )?;
        } else if schema == BOUND {
            evidence = evidence.with_controlled_identity(
                row.int_field("revision")?,
                Digest::parse_hex(row.str_field("lane")?)?,
            )?;
        }
        evidence.recovery = row.get("recovery").cloned();
        if schema != evidence.schema() {
            return Err(invalid());
        }
        Ok(evidence)
    }

    fn trades(&self, instrument: &InstrumentId) -> Result<&[Json]> {
        let page = self
            .history
            .iter()
            .find(|p| p.str_field("symbol") == Ok(instrument.as_str()))
            .ok_or_else(invalid)?;
        if self.has_history_counts() {
            // Both immutable native envelopes were checked at construction,
            // including when reconstructed from a durable /2 or /3 event.
            return rows(page, "trades");
        }
        page.config_fields(
            "independent Spot history",
            &["symbol", "fromId", "limit", "observed_ms", "trades"],
        )?;
        if page.int_field("fromId")? != 0
            || page.int_field("limit")? != 1000
            || page.int_field("observed_ms")? != self.cut_ms
        {
            return Err(invalid());
        }
        rows(page, "trades")
    }

    /// Cross-check the ordinary signed watch against the counted account.
    /// This compares the fields present on both sources. The complete order
    /// terms, trade history and economic holds are checked separately.
    pub fn check_counted_watch(
        &self,
        totals: &BTreeMap<String, Cash>,
        locked: &BTreeMap<String, Cash>,
        opens: &BTreeSet<(String, String)>,
    ) -> Result<()> {
        if !self.has_history_counts()
            || totals.len() != self.history.len() + 1
            || locked.len() != totals.len()
            || opens.len() != self.scan.pages[0].orders.len()
        {
            return Err(invalid());
        }
        for (name, total) in totals {
            let (free, held) = self.balance(&AssetId::new(name)?)?;
            if free.checked_add(held)? != *total || locked.get(name) != Some(&held) {
                return Err(invalid());
            }
        }
        let mut remaining = opens.clone();
        for order in &self.scan.pages[0].orders {
            if !remaining.remove(&(
                order.str_field("symbol")?.to_owned(),
                order.int_field("orderId")?.to_string(),
            )) {
                return Err(invalid());
            }
        }
        if !remaining.is_empty() {
            return Err(invalid());
        }
        Ok(())
    }

    fn balance(&self, asset: &AssetId) -> Result<(Cash, Cash)> {
        let balances = rows(&self.scan.wallet, "balances")?;
        let row = balances
            .iter()
            .find(|r| r.str_field("asset") == Ok(asset.as_str()))
            .ok_or_else(invalid)?;
        row.config_fields("independent Spot balance", &["asset", "free", "locked"])?;
        if balances.len() != self.history.len() + 1 {
            return Err(invalid());
        }
        let free = Cash::parse(row.str_field("free")?)?;
        let locked = Cash::parse(row.str_field("locked")?)?;
        if free.is_negative() || locked.is_negative() {
            return Err(invalid());
        }
        Ok((free, locked))
    }

    fn open_id(&self, row: &Json, bid: &OrderEntry) -> Result<i64> {
        row.config_fields(
            "independent Spot open",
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
        )?;
        let id = row.int_field("orderId")?;
        if id <= 0
            || !(1..=self.cut_ms).contains(&row.int_field("updateTime")?)
            || row.str_field("symbol")? != bid.instrument.as_str()
            || row.str_field("side")? != "BUY"
            || row.str_field("type")? != "LIMIT"
            || row.str_field("timeInForce")? != "GTC"
            || row.str_field("status")? != "NEW"
            || row.int_field("orderListId")? != -1
            || Price::parse(row.str_field("price")?)? != bid.price
            || Cash::parse(row.str_field("origQty")?)? != bid.qty
            || !Qty::parse(row.str_field("executedQty")?)?.is_zero()
            || !matches!(row.get("clientOrderId"), None | Some(Json::Null))
            || !matches!(row.get("origClientOrderId"), None | Some(Json::Null))
        {
            return Err(invalid());
        }
        Ok(id)
    }
}

/// Only resident between admission and the one allowed dispatch. Keep the
/// valuation key so an intervening change cannot be undone by a later tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Handoff {
    head: Digest,
    scope: Digest,
    reference: Price,
    position: Option<(InstrumentId, Price)>,
}

impl Handoff {
    pub(super) fn changed(&self, instrument: &InstrumentId, mark: Price) -> bool {
        self.position
            .as_ref()
            .is_some_and(|(symbol, price)| symbol == instrument && *price != mark)
    }
}

pub(super) struct Proof {
    replaying: bool,
    owner: StrategyId,
    record: Json,
}

impl Proof {
    pub(super) fn replaying(&self) -> bool {
        self.replaying
    }
    pub(super) fn covers(&self, owner: &StrategyId) -> bool {
        owner == &self.owner
    }
    pub(super) fn record(&self, payload: Json) -> Json {
        payload.set(FIELD, self.record.clone())
    }
}

impl EconomicCore {
    // A zero-prefix writer denial has a real Gateway sequence. The local
    // channel-refusal id is valid only for the separate Core disposition.
    fn independent_unsent_identity(order: &OrderEntry, fact: &TransportFact) -> bool {
        if fact.kind != crate::event::TransportKind::ProvenNotSent
            || fact.logical_order_id != order.id
            || fact.attempt_id != SendAttemptId::derive(order.id, order.auth_generation, 0)
            || fact.writer_id.trim().is_empty()
            || !(1..=i64::MAX as u64).contains(&fact.writer_sequence)
            || fact.clock.boot_namespace.trim().is_empty()
            || fact.clock.ticks_ns < 0
            || fact.wire_digest == Digest::ZERO
        {
            return false;
        }
        if fact.writer_id.ends_with(LOCAL_NOT_SENT_WRITER_SUFFIX) {
            fact.writer_id == local_not_sent_writer_id(&order.id)
                && fact.writer_sequence == 1
                && fact.causal_ref.is_some_and(|d| d != Digest::ZERO)
                && [
                    LocalNotSentReason::WriterQueueFull,
                    LocalNotSentReason::WriterChannelClosed,
                    LocalNotSentReason::SealedBeforeHandoff,
                ]
                .iter()
                .any(|reason| reason.wire_digest() == fact.wire_digest)
        } else {
            fact.causal_ref.is_none()
        }
    }

    fn independent_unsent_event(
        order: &OrderEntry,
        fact: &TransportFact,
        event: &DomainEvent,
    ) -> bool {
        event.order_ref == Some(order.id)
            && event.attempt_ref == Some(fact.attempt_id)
            && event.strategy_instance.as_ref() == Some(&order.strategy)
            && event.fill_ref.is_none()
            && event.provenance == "economic-core"
            && event.causal_refs.is_empty()
            && event.payload == fact.to_json()
    }

    // Validate a fresh managed Spot disposition before OMS or ledger mutation.
    // A repeat under the original writer key has already returned upstream.
    pub(super) fn check_independent_unsent(
        &self,
        order: &OrderEntry,
        fact: &TransportFact,
        replay: Option<&DomainEvent>,
    ) -> Result<()> {
        if fact.kind == crate::event::TransportKind::ProvenNotSent
            && order.product == Product::Spot
            && order.venue.as_str() == "binance"
            && matches!(
                self.config.descriptor.mode,
                Mode::Live | Mode::LiveControlled
            )
            && self.capital.order_owner(&order.id).is_some()
            && (order.state != OrderState::Installed
                || order.writer_started
                || order.handed_off
                || order.attempt_id.is_some()
                || order.venue_order_id.is_some()
                || !order.fills.is_empty()
                || order.cancel_attempt.is_some()
                || order.cancel_transport.is_some()
                || order.terminal_cumulative_qty.is_some()
                || !order.filled_qty.is_zero()
                || !order.fees.is_zero()
                || !order.released.is_zero()
                || !Self::independent_unsent_identity(order, fact)
                || replay.is_some_and(|event| !Self::independent_unsent_event(order, fact, event)))
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn independent_unsent_fact(&self, order: &OrderEntry, fact: &TransportFact) -> bool {
        order.state == OrderState::ProvenNotSent
            && !order.writer_started
            && !order.handed_off
            && order.attempt_id.is_none()
            && order.venue_order_id.is_none()
            && order.fills.is_empty()
            && order.product == Product::Spot
            && order.venue.as_str() == "binance"
            && matches!(
                self.config.descriptor.mode,
                Mode::Live | Mode::LiveControlled
            )
            && Self::independent_unsent_identity(order, fact)
            && self
                .writer_sequences
                .get(&fact.writer_id)
                .is_some_and(|last| *last >= fact.writer_sequence)
            && self
                .transport_seen
                .get(&(fact.writer_id.clone(), fact.writer_sequence))
                == Some(&Some(fact.content_digest()))
    }

    pub(super) fn index_independent_unsent(
        &mut self,
        order: &OrderEntry,
        fact: &TransportFact,
        event: &DomainEvent,
    ) {
        if fact.kind == crate::event::TransportKind::ProvenNotSent
            && self.independent_unsent_fact(order, fact)
            && Self::independent_unsent_event(order, fact, event)
        {
            self.independent_unsent
                .entry(order.id)
                .or_insert_with(|| fact.clone());
        }
    }

    // Recovery images seal the canonical writer digest but omit the raw
    // order-to-fact index. Reconstruct an omitted link only from a complete
    // fact already covered by that digest, never from an OMS disposition.
    fn bind_unsent_facts(&mut self, record: Json, replay: Option<&DomainEvent>) -> Result<Json> {
        if let Some(facts) = replay
            .and_then(|event| event.payload.get(FIELD))
            .and_then(|row| row.get("unsent_facts"))
        {
            let facts = facts.as_array().ok_or_else(invalid)?;
            if facts.len() > self.orders.len() {
                return Err(invalid());
            }
            for json in facts {
                let fact = TransportFact::from_json(json)?;
                let id = fact.logical_order_id;
                let order = self.orders.get(&id).ok_or_else(invalid)?;
                if fact.to_json() != *json
                    || !self.independent_unsent_fact(order, &fact)
                    || self
                        .independent_unsent
                        .get(&id)
                        .is_some_and(|known| known != &fact)
                {
                    return Err(invalid());
                }
                self.independent_unsent.insert(id, fact);
            }
        }
        if self.independent_unsent.is_empty() {
            return Ok(record);
        }
        Ok(record.set(
            "unsent_facts",
            Json::array(
                self.independent_unsent
                    .values()
                    .map(TransportFact::to_json)
                    .collect(),
            ),
        ))
    }

    fn independent_unsent_proven(&self, order: &OrderEntry) -> bool {
        self.independent_unsent
            .get(&order.id)
            .is_some_and(|fact| self.independent_unsent_fact(order, fact))
    }

    // The original admitted terms must agree with both the resident OMS
    // entries and the installation that follows a replayed sale approval.
    fn independent_terms(order: &OrderEntry, decision: &DecisionRecord) -> bool {
        Self::matched_terms(order, decision, false)
    }

    fn bounded_hold(&self, approved: &ApprovedOrderRef) -> Result<()> {
        let (cash, units) = match approved.side {
            Side::Buy => {
                let principal = approved.price.mul_qty_ceil(approved.qty)?;
                let rate = self.instrument_fee_bps(&approved.instrument)?;
                (self.spot_buy_hold(principal, rate)?.1, Cash::ZERO)
            }
            Side::Sell => (Cash::ZERO, self.spot_sell_hold(Cash::from(approved.qty))?),
        };
        if !approved.price.is_positive()
            || !approved.qty.is_positive()
            || !approved.reserved_fee.is_zero()
            || approved.reserved_cash != cash
            || Cash::from(approved.reserved_qty) != units
            || approved.mode != self.config.descriptor.mode
            || approved.domain != self.config.descriptor.risk_domain
            || approved.product != Product::Spot
            || approved.venue != self.config.descriptor.venue
            || approved.buy_budget.is_some()
            || approved.perp_estimate.is_some()
            || approved.close_authority_ref.is_some()
            || approved.perp_options != PerpOrderOptions::default()
            || approved
                .native_order
                .as_ref()
                .is_some_and(|n| !strict_limit(n))
        {
            return Err(invalid());
        }
        Ok(())
    }

    // Verify the original approval, including its full rounded reservation.
    // The portfolio proof separately prices and reconciles the exact remainder.
    fn bounded_terms(&self, order: &OrderEntry, decision: &DecisionRecord) -> bool {
        Self::matched_terms(order, decision, true)
            && decision.strategy.as_ref() == Some(&order.strategy)
            && decision
                .original_proposal
                .as_ref()
                .is_some_and(|p| p.auth_generation == order.auth_generation)
            && decision
                .receipt
                .order_refs
                .iter()
                .find(|r| r.logical_order_id == order.id)
                .is_some_and(|approved| {
                    self.bounded_hold(approved).is_ok()
                        && approved.economic_revision == decision.receipt.economic_revision
                        && !order.reserved_cash.is_negative()
                        && !order.reserved_qty.is_negative()
                        && order.reserved_cash <= approved.reserved_cash
                        && order.reserved_qty <= Cash::from(approved.reserved_qty)
                        && (!order.state.is_terminal()
                            || (order.reserved_cash.is_zero() && order.reserved_qty.is_zero()))
                })
    }

    fn matched_terms(order: &OrderEntry, decision: &DecisionRecord, bounded: bool) -> bool {
        let Some(original) = &decision.original_proposal else {
            return false;
        };
        let refs = &decision.receipt.order_refs;
        let Some(index) = refs.iter().position(|r| r.logical_order_id == order.id) else {
            return false;
        };
        let approved = &refs[index];
        let terminal = order.state.is_terminal();
        if !terminal && (original.actions.len() != 1 || refs.len() != 1) {
            return false;
        }
        let placements = original.actions.iter().filter(|a| a.is_placement());
        if placements.clone().count() != refs.len() {
            return false;
        }
        let (venue, instrument, side, price, qty, native_order) =
            match placements.into_iter().nth(index) {
                Some(Action::PlaceNative {
                    venue,
                    instrument,
                    product: Product::Spot,
                    side,
                    price,
                    qty,
                    total_pusd: None,
                    reduce_only: false,
                    native_order,
                }) => (venue, instrument, side, price, qty, Some(native_order)),
                Some(Action::PlaceIoc {
                    venue,
                    instrument,
                    product: Product::Spot,
                    side,
                    price,
                    qty,
                }) if terminal || bounded => (venue, instrument, side, price, qty, None),
                _ => return false,
            };
        approved.logical_order_id == order.id
            && decision.receipt.disposition == Disposition::Accepted
            && decision.payload_digest == approved.logical_payload_digest
            && original.payload_digest() == decision.payload_digest
            && original.strategy_instance == order.strategy
            && approved.client_order_id == order.client_order_id
            && approved.strategy_instance == order.strategy
            && approved.auth_generation == order.auth_generation
            && approved.deadline_mono_ns == order.deadline_mono_ns
            && approved.venue == *venue
            && *venue == order.venue
            && approved.instrument == *instrument
            && *instrument == order.instrument
            && approved.product == order.product
            && order.product == Product::Spot
            && approved.side == *side
            && *side == order.side
            && approved.price == *price
            && *price == order.price
            && approved.qty == *qty
            && Cash::from(*qty) == order.qty
            && approved.native_order.as_ref() == native_order
            && approved.native_order == order.native_order
            && approved.buy_budget == order.buy_budget
            && !order.reduce_only
            && !order.close_only
            && approved.reserved_fee == order.reserved_fee
            && (order.state.is_terminal()
                || (bounded && order.state == OrderState::PartiallyFilled)
                || (approved.reserved_cash == order.reserved_cash
                    && Cash::from(approved.reserved_qty) == order.reserved_qty))
    }

    pub(super) fn check_independent_install(
        &self,
        order: &OrderEntry,
        decision: &DecisionRecord,
        event: &DomainEvent,
    ) -> Result<()> {
        if matches!(
            self.config.descriptor.mode,
            Mode::LiveControlled | Mode::Live
        ) && self.config.descriptor.product == Product::Spot
            && self.capital.order_owner(&order.id).is_some()
            && self.capital_domain_uncertain()
            && (decision.receipt.accepted_cursor != event.sequence
                || order.auth_generation != event.auth_generation
                || self
                    .replay_seen
                    .last_key_value()
                    .is_some_and(|(&(epoch, sequence), _)| {
                        sequence == self.seq && epoch != event.stream_epoch
                    })
                || !self.pending_installs.contains(&order.id)
                || order.state != OrderState::Installed
                || order.created_logical_ns != event.logical_time.ticks_ns
                || decision.receipt.economic_revision != event.financial_revision
                || !self.bounded_terms(order, decision))
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn independent_order(&self, order: &OrderEntry, now: u64, generation: u64) -> Result<()> {
        let owner = &order.strategy;
        let contract = self
            .capital
            .active_contract(owner, now)
            .ok_or_else(invalid)?;
        let allocation = self
            .capital
            .allocation_for_strategy(owner)
            .ok_or_else(invalid)?;
        if contract.kind != CapitalContractKind::Continuous
            || contract.execution_id.is_some()
            || contract.definition.str_field("instrument")? != order.instrument.as_str()
            || contract.config_digest != Digest::of_json(&contract.definition)
            || allocation.bound_instrument.as_ref() != Some(&order.instrument)
            || allocation.revolving.is_some()
            || !allocation.principal.is_positive()
            || allocation.principal_sources
                != (crate::capital::CapitalPrincipalSources {
                    initial: allocation.principal,
                    ..Default::default()
                })
            || self.capital.order_owner(&order.id) != self.capital.order_ownership(owner).as_ref()
            || self.strategy_identity_conflicted(owner)
            || self.settlement_blocked(owner)
            || order.venue != self.config.descriptor.venue
            || order.product != Product::Spot
            || order.auth_generation != generation
            || order.native_order.as_ref() != Some(&standalone())
            || !order.qty.is_positive()
            || !order.price.is_positive()
            || order.cancel_attempt.is_some()
            || order.cancel_transport.is_some()
            || order.reduce_only
            || order.close_only
            || order.buy_budget.is_some()
            || order.perp_estimate.is_some()
            || order.close_authority_ref.is_some()
            || !order.reserved_fee.is_zero()
            || !order.released.is_zero()
            || self.client_index.get(order.client_order_id.as_str()) != Some(&order.id)
            || !self
                .decisions
                .values()
                .any(|decision| Self::independent_terms(order, decision))
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn independent_seed(
        &self,
        seed: &OrderEntry,
        base: &AssetId,
        e: &IndependentSpotEvidence,
        sale: Option<&ApprovedOrderRef>,
    ) -> Result<()> {
        let [fill] = seed.fills.as_slice() else {
            return Err(invalid());
        };
        let [trade] = e.trades(&seed.instrument)? else {
            return Err(invalid());
        };
        trade.config_fields(
            "independent Spot trade",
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
        )?;
        let time = trade.int_field("time")?;
        let native = trade.int_field("orderId")?;
        let trade_id = trade.int_field("id")?;
        let principal = seed.price.mul_qty_ceil(seed.qty.to_qty()?)?;
        let fee = principal.fee_ceil(self.config.fee_bps)?;
        let quote = &self.config.quote;
        if native <= 0
            || trade_id <= 0
            || !(1..=e.cut_ms).contains(&time)
            || !trade.bool_field("isBuyer")?
            || trade.str_field("symbol")? != seed.instrument.as_str()
            || Price::parse(trade.str_field("price")?)? != seed.price
            || Cash::parse(trade.str_field("qty")?)? != seed.qty
            || Cash::parse(trade.str_field("quoteQty")?)? != principal
            || Cash::parse(trade.str_field("commission")?)? != fee
            || trade.str_field("commissionAsset")? != quote.as_str()
            || seed.state != OrderState::Filled
            || seed.filled_qty != seed.qty
            || seed.terminal_cumulative_qty != Some(seed.qty)
            || seed.fees != fee
            || !seed.reserved_cash.is_zero()
            || !seed.reserved_qty.is_zero()
            || fill.venue_order_id != native.to_string()
            || fill.native_trade_id != trade_id.to_string()
            || seed.venue_order_id.as_ref() != Some(&fill.venue_order_id)
            || self
                .venue_index
                .get(&self.venue_order_key(&seed.instrument, &fill.venue_order_id))
                != Some(&seed.id)
            || fill.qty != seed.qty
            || fill.price != seed.price
            || fill.fee != fee
            || fill.fee_asset != *quote
            || fill
                .trade_occurrence_ns
                .is_some_and(|ns| ns / 1_000_000 != time)
            || fill.gross_quote.is_some_and(|p| p != principal)
            || fill.claim_position.is_some()
        {
            return Err(invalid());
        }
        let book = self.ledger.strategy(&seed.strategy).ok_or_else(invalid)?;
        let [lot] = book.lots.as_slice() else {
            return Err(invalid());
        };
        let principal_limit = self
            .capital
            .allocation_for_strategy(&seed.strategy)
            .ok_or_else(invalid)?
            .principal;
        let owned = book.assets.balance(base);
        let held = sale.map_or(Cash::ZERO, |order| Cash::from(order.qty));
        if lot.asset != *base
            || lot.qty != seed.qty
            || lot.delivered != seed.qty
            || lot.cost != principal
            || lot.entry_fee != fee
            || lot.at_ns != fill.at_ns
            || lot
                .fill_ref
                .is_none_or(|key| self.fill_index.get(&key) != Some(&seed.id))
            || book.lifetime_bought != principal
            || book.fees_paid != fee
            || owned.free != seed.qty.checked_sub(held)?
            || owned.reserved != held
            || book.assets.balance(quote).free.checked_sub(self.shared_flow(&seed.strategy))?
                != principal_limit.checked_sub(principal.checked_add(fee)?)?
            || !book.assets.balance(quote).reserved.is_zero()
            || e.balance(base)? != (seed.qty, Cash::ZERO)
            || self.ledger.total(base)? != seed.qty
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn independent_bids(
        &self,
        a: &OrderEntry,
        b: &OrderEntry,
        e: &IndependentSpotEvidence,
    ) -> Result<()> {
        let quote = &self.config.quote;
        let symbol = &self.config.descriptor.instrument;
        let cost = a.price.mul_qty_ceil(a.qty.to_qty()?)?;
        let (fee, hold) = self.spot_buy_hold(cost, self.config.fee_bps)?;
        if a.strategy == b.strategy
            || a.price != b.price
            || a.qty != b.qty
            || a.attempt_id == b.attempt_id
            || !e.trades(symbol)?.is_empty()
            || !self.ledger.total(&self.config.base)?.is_zero()
            || e.balance(&self.config.base)? != (Cash::ZERO, Cash::ZERO)
        {
            return Err(invalid());
        }
        for bid in [a, b] {
            let book = self.ledger.strategy(&bid.strategy).ok_or_else(invalid)?;
            let allocation = self
                .capital
                .allocation_for_strategy(&bid.strategy)
                .ok_or_else(invalid)?;
            let funds = book.assets.balance(quote);
            if bid.instrument != *symbol
                || bid.state != OrderState::Unknown
                || bid.venue_order_id.is_some()
                || bid.terminal_cumulative_qty.is_some()
                || !bid.filled_qty.is_zero()
                || !bid.fills.is_empty()
                || !bid.fees.is_zero()
                || !bid.reserved_qty.is_zero()
                || bid.reserved_cash != hold
                || funds.reserved != hold
                || funds.total()? != allocation.principal
            {
                return Err(invalid());
            }
        }
        let [one, two] = e.scan.pages[0].orders.as_slice() else {
            return Err(invalid());
        };
        if e.open_id(one, a)? == e.open_id(two, b)? {
            return Err(invalid());
        }
        let (free, locked) = e.balance(quote)?;
        // No inference that the two anonymous locks belong to either local
        // placement. Cover two more principals and all four per-order fees.
        let native_holds = hold.checked_add(hold)?;
        if locked != cost.checked_add(cost)?
            || free.checked_add(locked)? != self.ledger.total(quote)?
            || free < native_holds.checked_add(fee)?.checked_add(fee)?
            || self.ledger.available_unallocated(quote)? < native_holds
        {
            return Err(invalid());
        }
        Ok(())
    }

    // The economic payload digest intentionally omits the auth generation.
    // Compare the original proposal itself, its accepted receipt and the
    // actual writer attempt before committing to this old exposure.
    fn recovered_order_digest(&self, order: &OrderEntry, previous: u64) -> Result<Digest> {
        let mut records = self.decisions.values().filter(|d| {
            d.receipt
                .order_refs
                .iter()
                .any(|r| r.logical_order_id == order.id)
        });
        let decision = records.next().ok_or_else(invalid)?;
        let proposal = decision.original_proposal.as_ref().ok_or_else(invalid)?;
        let [approved] = decision.receipt.order_refs.as_slice() else {
            return Err(invalid());
        };
        let strategy = &order.strategy;
        let owner = self.capital.order_owner(&order.id).ok_or_else(invalid)?;
        let contract = self
            .capital
            .confirmed_contract(strategy)
            .ok_or_else(invalid)?;
        let allocation = self
            .capital
            .allocation_for_strategy(strategy)
            .ok_or_else(invalid)?;
        let principal = order.price.mul_qty_ceil(approved.qty)?;
        let (_, hold) = self.spot_buy_hold(principal, self.config.fee_bps)?;
        if records.next().is_some()
            || !Self::independent_terms(order, decision)
            || decision.strategy.as_ref() != Some(strategy)
            || decision.receipt.decision_key != proposal.decision_key.as_string()
            || proposal.decision_key.strategy_id != *strategy
            || proposal.logical_run != self.config.logical_run
            || proposal.auth_generation != previous
            || order.auth_generation != previous
            || order.attempt_id != Some(SendAttemptId::derive(order.id, previous, 0))
            || order.id
                != LogicalOrderId::derive(
                    &proposal.decision_key,
                    ActionIndex(0),
                    &order.venue,
                    &order.instrument,
                    Side::Buy,
                )
            || approved.domain != self.config.descriptor.risk_domain
            || approved.mode != Mode::LiveControlled
            || approved.economic_revision != decision.receipt.economic_revision
            || approved.reserved_cash != hold
            || !approved.reserved_qty.is_zero()
            || Some(owner) != self.capital.order_ownership(strategy).as_ref()
        {
            return Err(invalid());
        }
        Ok(Digest::of_json(
            &Json::object()
                .set("proposal", proposal.to_json())
                .set("receipt", decision.receipt.to_json())
                .set("order", order.to_state_json())
                .set("owner", owner.to_json())
                .set("contract", contract.to_json())
                .set("allocation", allocation.to_json()),
        ))
    }

    fn recovered_spot_context(
        &self,
        e: &IndependentSpotEvidence,
        previous: u64,
        approval: Digest,
        installed: bool,
    ) -> Result<Json> {
        // Require a full contiguous replay. A checkpoint omits the epoch
        // ledger, and the two new local events leave it untouched.
        let (&(epoch, sequence), head) = self.replay_seen.last_key_value().ok_or_else(invalid)?;
        if !e.has_history_counts()
            || e.native_uid() != 7819
            || approval == Digest::ZERO
            || previous == 0
            || previous.checked_add(1) != Some(self.auth_generation)
            || self.auth_generation > i64::MAX as u64
            || epoch == 0
            || epoch >= self.stream_epoch
            || self.replay_seen.len() as u64 != sequence
            || self.stream_epoch > i64::MAX as u64
            || sequence.checked_add(if installed { 2 } else { 0 }) != Some(self.seq)
            || sequence > i64::MAX as u64
            || *head != e.head
            || (!installed && self.last_event_id != Some(*head))
        {
            return Err(invalid());
        }
        let grant = self.capital.confirmed_grant().ok_or_else(invalid)?;
        let mut orders = Json::object();
        for order in self.orders.values().filter(|o| o.side == Side::Buy) {
            let name = order.strategy.as_str();
            if !matches!(name, "A" | "B" | "C") || orders.get(name).is_some() {
                return Err(invalid());
            }
            orders = orders.set(
                name,
                Json::str(self.recovered_order_digest(order, previous)?.hex()),
            );
        }
        let facts = Json::object()
            .set("approval", Json::str(approval.hex()))
            .set("previous_generation", Json::int(previous as i64))
            .set("target_generation", Json::int(self.auth_generation as i64))
            .set("prior_epoch", Json::int(epoch as i64))
            .set("stream_epoch", Json::int(self.stream_epoch as i64))
            .set("sequence", Json::int(sequence as i64))
            .set("head", Json::str(head.hex()))
            .set("cut", Json::str(Digest::of_json(&e.cut()).hex()))
            .set("grant", Json::str(Digest::of_json(&grant.to_json()).hex()))
            .set("historical_orders", orders);
        let binding = Digest::of_json(&facts);
        Ok(facts.set("binding", Json::str(binding.hex())))
    }

    /// The controlled caller verifies the external approval. Core records
    /// its digest and compares the replayed exposures with the counted cut.
    /// This read-only operation restores no lease or handoff.
    pub fn bind_recovered_spot_sale(
        &self,
        evidence: &IndependentSpotEvidence,
        previous_generation: u64,
        approval: Digest,
    ) -> Result<IndependentSpotEvidence> {
        if evidence.bounded || evidence.recovery.is_some() || self.orders.len() != 3 {
            return Err(invalid());
        }
        let seed = self
            .orders
            .values()
            .find(|o| o.strategy.as_str() == "C")
            .ok_or_else(invalid)?;
        let mut bound = evidence.clone();
        bound.recovery =
            Some(self.recovered_spot_context(evidence, previous_generation, approval, false)?);
        self.independent_inventory(seed, &bound, evidence.observed_mono(), None)?;
        Ok(bound)
    }

    /// Cheap proposal filter shared with Service. A match only permits
    /// acquiring evidence. It cannot admit, reserve or release an order.
    pub fn independent_spot_candidate<'a>(
        &self,
        proposal: &'a DecisionProposal,
    ) -> Option<(&'a InstrumentId, Side, Price, Qty)> {
        let [action] = proposal.actions.as_slice() else {
            return None;
        };
        let (venue, instrument, side, price, qty) = match action {
            Action::PlaceNative {
                venue,
                instrument,
                product: Product::Spot,
                side,
                price,
                qty,
                total_pusd: None,
                reduce_only: false,
                native_order,
            } if strict_limit(native_order) => (venue, instrument, side, price, qty),
            Action::PlaceIoc {
                venue,
                instrument,
                product: Product::Spot,
                side,
                price,
                qty,
            } => (venue, instrument, side, price, qty),
            _ => return None,
        };
        (*venue == self.config.descriptor.venue
            && self.config.descriptor.product == Product::Spot
            && self.instrument_base(instrument).is_some()
            && price.is_positive()
            && qty.is_positive()
            && proposal.perp_options.is_empty()
            && proposal.auth_generation == self.auth_generation
            && proposal.position_guard.is_none())
        .then_some((instrument, *side, *price, *qty))
    }

    fn independent_resources(
        &self,
        proposal: &DecisionProposal,
        e: &IndependentSpotEvidence,
        mono: &MonoTime,
        installed: Option<&ApprovedOrderRef>,
        mark: Option<Price>,
    ) -> Result<()> {
        let (instrument, side, price, qty) = self
            .independent_spot_candidate(proposal)
            .ok_or_else(invalid)?;
        if e.bounded {
            if !e.bounded_orders() || e.recovery.is_some() {
                return Err(invalid());
            }
        } else if !matches!(proposal.actions.as_slice(),
            [Action::PlaceNative { side: Side::Sell, native_order, .. }]
                if *native_order == standalone())
        {
            return Err(invalid());
        }
        if e.identity.is_some() && e.recovery.is_none() {
            return self.independent_portfolio(
                &proposal.strategy_instance,
                instrument,
                side,
                price,
                qty,
                e,
                mono,
                installed,
                mark,
            );
        }
        // Older controlled fixture and explicit cold-replay formats lack
        // the current native identity. Never authorize a LIVE order from them.
        if e.native.is_some() {
            return Err(invalid());
        }
        let seed = self
            .orders
            .values()
            .find(|o| o.strategy == proposal.strategy_instance && o.side == Side::Buy)
            .ok_or_else(invalid)?;
        if *instrument != seed.instrument || price != seed.price || Cash::from(qty) != seed.qty {
            return Err(invalid());
        }
        self.independent_inventory(seed, e, mono, installed)
    }

    fn independent_inventory(
        &self,
        seed: &OrderEntry,
        e: &IndependentSpotEvidence,
        mono: &MonoTime,
        sale: Option<&ApprovedOrderRef>,
    ) -> Result<()> {
        let now = e.current_ms(mono)?;
        let domain = &self.config.descriptor;
        let quote = &self.config.quote;
        let owner = &seed.strategy;
        let instrument = &seed.instrument;
        let price = seed.price;
        let qty = seed.qty.to_qty()?;
        let base = self
            .additional_spot_bases
            .get(instrument)
            .ok_or_else(invalid)?;
        let grant = self.capital.confirmed_grant().ok_or_else(invalid)?;
        if domain.mode != Mode::LiveControlled
            || domain.venue.as_str() != "binance"
            || domain.product != Product::Spot
            || domain.spot_fees != SpotFeePolicy::Quote
            || self.additional_spot_bases.len() != 1
            || *base == self.config.base
            || *base == *quote
            || !self.personal_markets.is_empty()
            || !self.perp_owners.is_empty()
            || self.stopped
            || self.client_range_pending()
            || self.client_ranges.is_some()
            || !self.pending_installs.is_empty()
            || !self.decision_identity_coverage_complete()
            || self.pending_capital_receipt().is_some()
            || self.has_unresolved_settlement()
            || self.account_observations.unattributed_cost_count() != 0
            || self.last_spot_inventory().is_some()
            || self.archived_order_count() != 0
            || self.venue_index.len() != 1
            || self.fill_index.len() != 1
            || self.orders.len() != 3 + usize::from(sale.is_some())
            || self.client_index.len() != self.orders.len()
            || self.capital.position_transfers().next().is_some()
            || self.capital.allocations().count() != 3
            || self.capital.contracts().count() != 3
            || self.desk_source_active()
            || grant.account_liability != CapitalAccountLiability::AllocatedCapital
            || grant.instruments.len() != 2
            || !grant.instruments.contains(&domain.instrument)
            || !grant.instruments.contains(instrument)
            || grant.credential_binding != e.credential_revision
            || domain.account.as_str() != "synthetic"
            || !e.identity_verified()
            || e.scan.account != domain.account
            || e.scan.venue != domain.venue
            || self.config.fee_bps.0 <= 0
            || self.config.fee_bps.0 >= 10_000
            || e.scan.wallet.int_field("makerCommission")? != self.config.fee_bps.0
            || e.scan.wallet.int_field("takerCommission")? != self.config.fee_bps.0
        {
            return Err(invalid());
        }
        e.scan.wallet.config_fields(
            "independent Spot wallet",
            &[
                "uid",
                "accountType",
                "openOrdersComplete",
                "nextCursor",
                "openOrderCount",
                "makerCommission",
                "takerCommission",
                "updateTime",
                "balances",
                "historyFromId",
                "tradeCounts",
            ],
        )?;
        self.ledger.check_invariants()?;
        if self.fill_index_from_orders()? != self.fill_index
            || self.ledger.accounted_assets().iter().any(|asset| {
                (asset != base && asset != quote && *asset != self.config.base)
                    || !self.ledger.suspense(asset).is_zero()
            })
        {
            return Err(invalid());
        }
        let historical_generation = if let Some(context) = &e.recovery {
            let previous = context.uint_field("previous_generation")?;
            let approval = Digest::parse_hex(context.str_field("approval")?)?;
            if owner.as_str() != "C"
                || *context != self.recovered_spot_context(e, previous, approval, sale.is_some())?
            {
                return Err(invalid());
            }
            previous
        } else {
            self.auth_generation
        };
        let mut bids = Vec::new();
        for order in self.orders.values() {
            if sale.is_some_and(|s| order.id == s.logical_order_id) {
                self.independent_order(order, now, self.auth_generation)?;
                if order.strategy != *owner
                    || order.instrument != *instrument
                    || order.side != Side::Sell
                    || order.qty != seed.qty
                    || order.price != price
                    || order.reserved_qty != order.qty
                    || !order.reserved_cash.is_zero()
                    || order.state != OrderState::Installed
                    || order.writer_started
                    || order.handed_off
                    || order.attempt_id.is_some()
                    || !order.fills.is_empty()
                    || order.venue_order_id.is_some()
                {
                    return Err(invalid());
                }
                continue;
            }
            self.independent_order(order, now, historical_generation)?;
            if order.side != Side::Buy
                || !order.writer_started
                || !order.handed_off
                || order.attempt_id.is_none()
            {
                return Err(invalid());
            }
            if &order.strategy == owner {
                if seed.id != order.id {
                    return Err(invalid());
                }
            } else {
                bids.push(order);
            }
        }
        let [a, b] = bids.as_slice() else {
            return Err(invalid());
        };
        for (id, book) in self.ledger.strategies() {
            if !book.non_quote_fees.is_empty()
                || !book.realized_pnl.is_zero()
                || !book.lifetime_sold.is_zero()
                || id != owner
                    && (!book.lots.is_empty()
                        || !book.fees_paid.is_zero()
                        || !book.lifetime_bought.is_zero()
                        || !book.assets.total(base)?.is_zero())
                || id != &a.strategy
                    && id != &b.strategy
                    && !book.assets.balance(quote).reserved.is_zero()
            {
                return Err(invalid());
            }
        }
        self.independent_seed(seed, base, e, sale)?;
        self.independent_bids(a, b, e)?;

        // The same uncertainty that prevents netting the four cash holds
        // also prevents netting order slots, turnover or account exposure.
        // Include the sale once, both before and after its reservation.
        let bid = a.price.mul_qty_ceil(a.qty.to_qty()?)?;
        let pair = bid.checked_add(bid)?;
        let four = pair.checked_add(pair)?;
        let principal = price.mul_qty_ceil(qty)?;
        let limits = &self.config.limits;
        limits.check_order(
            Side::Sell,
            price,
            qty,
            Some(price),
            RiskView {
                open_orders: 4,
                in_flight_notional: four,
                ..RiskView::default()
            },
        )?;
        let exposure = four.checked_add(principal)?;
        let turnover = exposure.checked_add(principal)?;
        let deployed = a.reserved_cash.checked_add(b.reserved_cash)?;
        let required_capital = deployed
            .checked_add(deployed)?
            .checked_add(principal)?
            .checked_add(seed.fees)?;
        let auth = &self.config.capital;
        if required_capital > auth.cap
            || (limits.max_account_position_notional.is_positive()
                && exposure > limits.max_account_position_notional)
            || auth
                .max_cumulative_notional
                .is_some_and(|limit| turnover > limit)
            || grant.task_limits.values().any(|task| {
                task.max_cumulative_notional
                    .is_some_and(|limit| turnover > limit)
            })
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn handoff_binding(
        &self,
        order: &ApprovedOrderRef,
        e: &IndependentSpotEvidence,
        reference: Price,
    ) -> Result<Handoff> {
        let mut scope = e
            .row()
            .set("order", order.to_json())
            .set("reference_price", Json::str(reference.to_canonical()))
            .set("stream_epoch", Json::str(self.stream_epoch.to_string()));
        let position = if e.bounded_orders() {
            let price = self
                .spot_position_mark(&order.instrument)
                .unwrap_or(reference);
            scope = scope.set("position_mark", Json::str(price.to_canonical()));
            Some((order.instrument.clone(), price))
        } else {
            None
        };
        Ok(Handoff {
            head: self.last_event_id.ok_or_else(invalid)?,
            scope: Digest::of_json(&scope),
            reference,
            position,
        })
    }

    /// Read-only comparison against a counted history. No admission, lease,
    /// reservation or transport handoff. Admission repeats all risk checks
    /// against the trusted execution reference.
    pub fn check_counted_spot_sale_resources(
        &self,
        proposal: &DecisionProposal,
        evidence: &IndependentSpotEvidence,
        mono: &MonoTime,
    ) -> Result<()> {
        if !evidence.has_history_counts() || self.last_event_id != Some(evidence.head) {
            return Err(invalid());
        }
        self.independent_resources(proposal, evidence, mono, None, None)
    }

    /// Restricted to a newly installed decision. Duplicate, rejected or
    /// incomplete attempts never publish a partial reservation or a permit.
    pub fn admit_independent_spot_sale(
        &mut self,
        proposal: &DecisionProposal,
        logical: &LogicalTime,
        mono: &MonoTime,
        reference_price: Option<Price>,
        deadline_mono_ns: i64,
        evidence: &IndependentSpotEvidence,
    ) -> Result<DecisionReceipt> {
        self.admit_independent_spot_sale_decision(
            proposal,
            logical,
            mono,
            reference_price,
            deadline_mono_ns,
            evidence,
        )
        .map(|admission| admission.receipt)
    }

    pub fn admit_independent_spot_sale_decision(
        &mut self,
        proposal: &DecisionProposal,
        logical: &LogicalTime,
        mono: &MonoTime,
        reference_price: Option<Price>,
        deadline_mono_ns: i64,
        evidence: &IndependentSpotEvidence,
    ) -> Result<DecisionAdmission> {
        let (staged, admission, _) = self.stage_independent_sale(
            proposal,
            logical,
            mono,
            reference_price.ok_or_else(invalid)?,
            deadline_mono_ns,
            evidence,
            None,
        )?;
        *self = staged;
        Ok(admission)
    }

    #[allow(clippy::too_many_arguments)]
    fn stage_independent_sale(
        &self,
        proposal: &DecisionProposal,
        logical: &LogicalTime,
        mono: &MonoTime,
        mark: Price,
        deadline: i64,
        evidence: &IndependentSpotEvidence,
        replay: Option<&DomainEvent>,
    ) -> Result<(Self, DecisionAdmission, Proof)> {
        if self.last_event_id != Some(evidence.head)
            || deadline <= mono.ticks_ns
            || deadline
                > mono
                    .ticks_ns
                    .checked_add(self.config.order_deadline_ns)
                    .ok_or_else(invalid)?
            || !mark.is_positive()
            || (evidence.identity.is_none()
                && !matches!(proposal.actions.as_slice(), [Action::PlaceNative { price, .. }] if *price == mark))
        {
            return Err(invalid());
        }
        let mut staged = self.clone();
        let mut record = evidence
            .row()
            .set("reference_price", Json::str(mark.to_canonical()))
            .set("deadline_ns", Json::int(deadline));
        // The price band uses the original trigger. Service can
        // revalue held units at a newer trusted price. Restore that valuation
        // only on the verification clone, never on the recovered writer.
        if evidence.bounded_orders() {
            let (instrument, _, _, _) = self
                .independent_spot_candidate(proposal)
                .ok_or_else(invalid)?;
            if let Some(event) = replay {
                let cut = event.payload.get(FIELD).ok_or_else(invalid)?;
                let position = Price::parse(cut.str_field("position_mark")?)?;
                staged.set_spot_position_mark(instrument, position);
            }
            let position = staged.spot_position_mark(instrument).unwrap_or(mark);
            if !position.is_positive() {
                return Err(invalid());
            }
            record = record.set("position_mark", Json::str(position.to_canonical()));
            record = staged.bind_unsent_facts(record, replay)?;
        }
        staged.independent_resources(proposal, evidence, mono, None, Some(mark))?;
        let proof = Proof {
            replaying: replay.is_some(),
            owner: proposal.strategy_instance.clone(),
            record,
        };
        let admission = staged.admit_strategy(
            StrategyIntake {
                proposal,
                proof: Some(&proof),
            },
            logical,
            mono,
            |_| Some(mark),
            &[],
            Some(deadline),
            &Default::default(),
        )?;
        let [order] = admission.receipt.order_refs.as_slice() else {
            return Err(invalid());
        };
        if !admission.installed
            || !admission.should_submit
            || admission.duplicate
            || admission.receipt.disposition != Disposition::Accepted
            || !admission.cancel_intents.is_empty()
            || staged.seq != self.seq + 2
        {
            return Err(invalid());
        }
        if let Some(event) = replay {
            // Historical tagged ranges are never confirmed for new orders.
            // Rebuild the exact Journal event without creating a write permit.
            if staged.outbox.get(self.outbox.len()) != Some(event) {
                return Err(invalid());
            }
            staged.independent_resources(proposal, evidence, mono, Some(order), Some(mark))?;
        } else {
            staged.independent_spot_binding = Some(staged.handoff_binding(order, evidence, mark)?);
            staged.verify_independent_spot_sale(order, evidence, mono)?;
        }
        Ok((staged, admission, proof))
    }

    /// Recheck the same admission after the ordinary Journal fence and before
    /// transport. A new event, new epoch or restore invalidates this handoff.
    pub fn verify_independent_spot_sale(
        &self,
        order: &ApprovedOrderRef,
        evidence: &IndependentSpotEvidence,
        mono: &MonoTime,
    ) -> Result<()> {
        let binding = self.independent_spot_binding.as_ref().ok_or_else(invalid)?;
        let mark = binding.reference;
        if self.paper_client_ids_fenced
            || self.client_range_pending()
            || binding != &self.handoff_binding(order, evidence, mark)?
            || order.deadline_mono_ns <= mono.ticks_ns
            || order.economic_revision != self.financial_revision
            || order.auth_generation != self.auth_generation
            || order.risk_contract_version != self.config.risk_contract_version
            || (!evidence.bounded_orders() && order.side != Side::Sell)
        {
            return Err(invalid());
        }
        self.bounded_hold(order)?;
        let record = self
            .decisions
            .values()
            .find(|d| {
                d.receipt.accepted_cursor == self.seq
                    && d.receipt.disposition == Disposition::Accepted
                    && d.receipt.order_refs.as_slice() == std::slice::from_ref(order)
            })
            .ok_or_else(invalid)?;
        let proposal = record.original_proposal.as_ref().ok_or_else(invalid)?;
        self.independent_resources(proposal, evidence, mono, Some(order), Some(mark))
    }

    /// Starting a replacement observation retires any previous unconsumed
    /// handoff, even if the replacement cannot finish.
    pub fn invalidate_independent_spot_sale(&mut self) {
        self.independent_spot_binding = None;
    }

    /// An unchanged cut may wait for durability. Conflicting evidence
    /// invalidates the binding even when the approved order is still queued
    /// for Journal append.
    pub fn check_waiting_independent_spot_sale(
        &mut self,
        order: &ApprovedOrderRef,
        evidence: &IndependentSpotEvidence,
        mono: &MonoTime,
    ) -> Result<()> {
        let result = self.verify_independent_spot_sale(order, evidence, mono);
        if result.is_err() {
            self.independent_spot_binding = None;
        }
        result
    }

    /// Consume the sole live handoff after the caller's durability checks.
    /// A failed release also exhausts it, including a mismatched evidence cut.
    pub fn take_independent_spot_sale(
        &mut self,
        order: &ApprovedOrderRef,
        evidence: &IndependentSpotEvidence,
        mono: &MonoTime,
    ) -> Result<()> {
        let result = self.verify_independent_spot_sale(order, evidence, mono);
        self.independent_spot_binding = None;
        result
    }

    pub(super) fn replay_independent_spot(
        &mut self,
        event: &DomainEvent,
        proposal: Option<&DecisionProposal>,
    ) -> Result<Option<Proof>> {
        let Some(row) = event.payload.get(FIELD) else {
            return Ok(None);
        };
        let evidence = IndependentSpotEvidence::read(row)?;
        let (verified, _, proof) = self.stage_independent_sale(
            proposal.ok_or_else(invalid)?,
            &event.logical_time,
            &event.mono_time,
            Price::parse(row.str_field("reference_price")?)?,
            row.int_field("deadline_ns")?,
            &evidence,
            Some(event),
        )?;
        if evidence.bounded_orders() {
            self.independent_unsent = verified.independent_unsent;
        }
        // Replay commits through the normal owner, reservation and OMS folds.
        // In particular, never copy the staged live handoff binding.
        Ok(Some(proof))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_spot_limit_requires_exact_standalone_terms() {
        assert!(strict_limit(&standalone()));
        let mut order = NativeOrder {
            time_in_force: Some("IOC".into()),
            ..standalone()
        };
        assert!(strict_limit(&order));
        order.iceberg_qty = Some(Qty::parse("0.01").unwrap());
        assert!(!strict_limit(&order));
        for tif in [Some("FOK".into()), None] {
            assert!(!strict_limit(&NativeOrder {
                time_in_force: tif,
                ..standalone()
            }));
        }
        assert!(!strict_limit(&NativeOrder {
            order_type: "MARKET".into(),
            ..standalone()
        }));
    }

    #[test]
    fn controlled_spot_cut_replay_binds_uid_revision_and_lane() {
        let lane = Digest::of(b"controlled lane");
        let binding = IndependentSpotEvidence::controlled_binding(17, 4, lane);
        let wallet = Json::parse(
            r#"{"uid":17,"accountType":"SPOT","updateTime":9,
            "openOrdersComplete":true,"nextCursor":null,"openOrderCount":2,
            "tradeCounts":{"BTCUSDT":0,"ETHUSDT":0},"historyFromId":0}"#,
        )
        .unwrap();
        let page = |symbol| {
            Json::parse(
                r#"{"uid":17,"updateTime":9,"fromId":0,
            "limit":1000,"nextCursor":null,"trades":[]}"#,
            )
            .unwrap()
            .set("symbol", Json::str(symbol))
        };
        // Identity only. No economic order terms, lease or sale permission.
        let scan = SpotInventoryScan {
            account: AccountId::new("synthetic").unwrap(),
            venue: VenueId::new("binance").unwrap(),
            native_uid: 17,
            after: Some(wallet.clone()),
            wallet,
            pages: vec![SpotInventoryPage {
                cursor: None,
                next_cursor: None,
                observed_ms: 9,
                orders: vec![Json::object(), Json::object()],
            }],
        };
        let raw = IndependentSpotEvidence::new(
            scan,
            vec![page("BTCUSDT"), page("ETHUSDT")],
            binding,
            Digest::of(b"head"),
            MonoTime::new("boot", 1),
        )
        .unwrap();
        assert!(!raw.identity_verified());
        let commitment = raw.native_commitment(4, lane);
        let native = raw
            .clone()
            .with_native_identity(4, lane, binding, commitment)
            .unwrap();
        assert!(native.matches_lane(4, lane, true));
        assert!(!native.matches_lane(5, lane, true));
        let proof = native.row();
        assert_eq!(IndependentSpotEvidence::read(&proof).unwrap(), native);
        for (field, value) in [
            ("head", Json::str(Digest::of(b"other").hex())),
            ("revision", Json::int(5)),
            ("credential_revision", Json::str(Digest::of(b"other").hex())),
            ("lane", Json::str(Digest::of(b"other").hex())),
            (
                "orders",
                Json::array(vec![
                    Json::object(),
                    Json::object().set("orderId", Json::int(7)),
                ]),
            ),
        ] {
            assert!(IndependentSpotEvidence::read(&proof.clone().set(field, value)).is_err());
        }
        assert!(!native.bounded_orders());
        let build = |scan, history| {
            IndependentSpotEvidence::new_bounded(
                scan,
                history,
                binding,
                raw.head,
                raw.observed.clone(),
            )
        };
        let extended = build(raw.scan.clone(), raw.history.clone()).unwrap();
        assert!(!extended.bounded_orders() && !extended.identity_verified());
        assert!(extended.clone().with_controlled_identity(4, lane).is_err());
        assert!(extended
            .clone()
            .with_native_identity(4, lane, binding, commitment)
            .is_err());
        let next_commitment = extended.native_commitment(4, lane);
        assert_ne!(next_commitment, commitment);
        let extended = extended
            .with_native_identity(4, lane, binding, next_commitment)
            .unwrap();
        assert!(extended.bounded_orders() && extended.matches_lane(4, lane, true));
        assert_eq!(
            IndependentSpotEvidence::read(&extended.row()).unwrap(),
            extended
        );
        assert!(
            IndependentSpotEvidence::read(&proof.clone().set("schema", Json::str(BOUNDED)))
                .is_err()
        );
        assert!(
            IndependentSpotEvidence::read(&extended.row().set("schema", Json::str(NATIVE)))
                .is_err()
        );
        assert!(
            IndependentSpotEvidence::read(&extended.row().set("recovery", Json::object())).is_err()
        );
        let one = vec![page("BTCUSDT")];
        assert!(build(raw.scan.clone(), one.clone()).is_err());
        let mut scan = raw.scan.clone();
        scan.wallet = scan
            .wallet
            .set("tradeCounts", Json::object().set("BTCUSDT", Json::int(0)));
        scan.after = Some(scan.wallet.clone());
        assert!(IndependentSpotEvidence::new(
            scan.clone(),
            one.clone(),
            binding,
            raw.head,
            raw.observed.clone()
        )
        .is_err());
        let singleton = build(scan, one).unwrap();
        assert!(singleton.clone().with_controlled_identity(4, lane).is_err());
        let pin = singleton.native_commitment(4, lane);
        let singleton = singleton
            .with_native_identity(4, lane, binding, pin)
            .unwrap();
        assert_eq!(
            IndependentSpotEvidence::read(&singleton.row()).unwrap(),
            singleton
        );
        let cut = raw.with_controlled_identity(4, lane).unwrap();
        assert!(cut.identity_verified());
        assert!(!cut.matches_lane(4, lane, true));
        let row = cut.row();
        assert_eq!(IndependentSpotEvidence::read(&row).unwrap(), cut);
        assert!(!cut.bounded_orders());
        assert!(
            IndependentSpotEvidence::read(&row.clone().set("schema", Json::str(BOUNDED))).is_err()
        );
        assert!(
            IndependentSpotEvidence::read(&extended.row().set("schema", Json::str(BOUND))).is_err()
        );
        assert!(IndependentSpotEvidence::read(&row.clone().set("revision", Json::int(5))).is_err());
        assert!(IndependentSpotEvidence::read(
            &row.clone()
                .set("lane", Json::str(Digest::of(b"other").hex()))
        )
        .is_err());
        let moved = |item: &Json| item.clone().set("uid", Json::int(18));
        let wrong_uid = moved(&row)
            .set("wallet", moved(&cut.scan.wallet))
            .set("after", moved(&cut.scan.wallet))
            .set(
                "history",
                Json::array(cut.history.iter().map(moved).collect()),
            );
        assert!(IndependentSpotEvidence::read(&wrong_uid).is_err());
    }
}
