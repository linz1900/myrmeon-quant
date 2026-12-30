//! A Polygon log index is block-wide. Order within an outcome book by the
//! proved block and log, never arrival time, transaction hash or OMS ordinal.
use super::*;
use crate::event::ClaimPosition;
use crate::oms::FillRecord;
use std::collections::{BTreeMap, BTreeSet};

type Position = (u64, u64);
const CONFLICT: EconError = EconError::Conflict {
    what: "ambiguous claim execution or conflict with settled FIFO history",
};

fn position(p: ClaimPosition) -> Position {
    (p.height, p.log_index)
}

// A single transaction can contain several logs, but only in one block.
// ClaimPosition::validate checks canonical syntax before a position is installed.
fn transaction(native: &str) -> Result<Digest> {
    let (tx, _) = native
        .strip_prefix("137:0x")
        .and_then(|s| s.split_once(':'))
        .ok_or(CONFLICT)?;
    if tx.len() != 64 || !tx.is_ascii() {
        return Err(CONFLICT);
    }
    Digest::parse_hex(tx)
}

fn incompatible(a: ClaimPosition, b: ClaimPosition) -> bool {
    (a.height == b.height) != (a.block_hash == b.block_hash) || position(a) == position(b)
}

#[derive(Default, Clone, Debug)]
struct Cursor {
    latest: Option<Position>,
    disposition: Option<Position>,
    legacy: bool,
}

impl Cursor {
    fn advance(&mut self, at: Option<Position>, disposition: bool) {
        self.legacy |= at.is_none();
        self.latest = self.latest.max(at);
        if disposition {
            self.disposition = self.disposition.max(at);
        }
    }
}

// Derived from resident OMS fills and transfer records. Chain identity is
// account-wide, while ordering and realized history belong to one outcome book.
#[derive(Default, Clone, Debug)]
pub(super) struct PostedClaims {
    books: BTreeMap<StrategyId, BTreeMap<InstrumentId, Cursor>>,
    blocks: BTreeMap<u64, Digest>,
    heights: BTreeMap<Digest, u64>,
    transactions: BTreeMap<Digest, u64>,
    logs: BTreeSet<Position>,
    buys: BTreeMap<Digest, Position>,
}

impl PostedClaims {
    fn book(&mut self, owner: &StrategyId, market: &InstrumentId) -> &mut Cursor {
        self.books
            .entry(owner.clone())
            .or_default()
            .entry(market.clone())
            .or_default()
    }

    fn check(&self, at: ClaimPosition, native: &str) -> Result<()> {
        if self
            .blocks
            .get(&at.height)
            .is_some_and(|h| *h != at.block_hash)
            || self
                .heights
                .get(&at.block_hash)
                .is_some_and(|h| *h != at.height)
            || self
                .transactions
                .get(&transaction(native)?)
                .is_some_and(|height| *height != at.height)
            || self.logs.contains(&position(at))
        {
            return Err(CONFLICT);
        }
        Ok(())
    }

    pub(super) fn observe(&mut self, order: &OrderEntry, key: Digest, fill: &FillRecord) {
        let at = fill.claim_position;
        if let Some(p) = at {
            self.blocks.insert(p.height, p.block_hash);
            self.heights.insert(p.block_hash, p.height);
            self.transactions.insert(
                transaction(&fill.native_trade_id).expect("validated claim transaction"),
                p.height,
            );
            self.logs.insert(position(p));
            if order.side == Side::Buy {
                self.buys.insert(key, position(p));
            }
        }
        self.book(&order.strategy, &order.instrument)
            .advance(at.map(position), order.side == Side::Sell);
    }

    // Transfer moves the original lot basis. Timestamps can be equal for
    // every execution in a block, so use the original buy's receipt even
    // when the fragment arrived through several intermediate books.
    pub(super) fn order_transfer_lots(
        &self,
        owner: &StrategyId,
        instrument: &InstrumentId,
        asset: &AssetId,
        lots: &mut [crate::ledger::Lot],
    ) -> Result<()> {
        let book = self.books.get(owner).and_then(|b| b.get(instrument));
        let mut unproved = book.is_some_and(|cursor| cursor.legacy);
        let mut proved = Vec::new();
        for lot in lots.iter().filter(|lot| &lot.asset == asset) {
            if let Some(at) = lot.fill_ref.and_then(|key| self.buys.get(&key)) {
                proved.push((*at, lot.clone()));
            } else {
                unproved = true;
            }
        }
        if proved.is_empty() && book.is_none_or(|cursor| cursor.latest.is_none()) {
            // Preserve the byte order of legacy and controlled transfers.
            lots.sort_by_key(|lot| lot.at_ns);
            return Ok(());
        }
        if unproved {
            return Err(CONFLICT);
        }
        // Stable ties can occur when an inverse transfer returns another
        // fragment of the same buy. Keep unrelated outcome slots untouched.
        proved.sort_by_key(|(at, _)| *at);
        for (slot, (_, lot)) in lots
            .iter_mut()
            .filter(|lot| &lot.asset == asset)
            .zip(proved)
        {
            *slot = lot;
        }
        Ok(())
    }

    pub(super) fn transfer(&mut self, record: &crate::capital::PositionTransferRecord) {
        for source in &record.sources {
            for leg in &source.legs {
                let at = self.buys.get(&leg.fill_ref).copied();
                self.book(&source.source_strategy, &record.instrument)
                    .advance(at, true);
                self.book(&record.destination_strategy, &record.instrument)
                    .advance(at, true);
            }
        }
    }
}

impl EconomicCore {
    pub(super) fn live_claims(&self) -> bool {
        self.profile.claim_evidence(self.config.descriptor.mode)
    }

    // A missing historical position affects dispositions in this book. A
    // purchase does not consume any of the existing basis.
    pub(super) fn legacy_claim_book(&self, owner: &StrategyId, instrument: &InstrumentId) -> bool {
        self.posted_claims
            .books
            .get(owner)
            .and_then(|books| books.get(instrument))
            .is_some_and(|cursor| cursor.legacy)
    }

    pub(super) fn mixed_claim_book(&self, owner: &StrategyId, instrument: &InstrumentId) -> bool {
        self.posted_claims
            .books
            .get(owner)
            .and_then(|books| books.get(instrument))
            .is_some_and(|cursor| cursor.legacy && cursor.latest.is_some())
    }

    pub(super) fn validate_claim_proof(&self, report: &VenueReport) -> Result<()> {
        if let Some(p) = report.claim_position {
            if !self.live_claims()
                || !matches!(
                    report.kind,
                    VenueReportKind::PartiallyFilled | VenueReportKind::Filled
                )
            {
                return Err(CONFLICT);
            }
            p.validate(report.native_trade_id.as_deref().ok_or(CONFLICT)?)?;
        }
        Ok(())
    }

    pub(super) fn restore_claim_fill(
        &mut self,
        order: &OrderEntry,
        fill: &FillRecord,
    ) -> Result<()> {
        if let Some(p) = fill.claim_position {
            if !self.live_claims() || !fill.gross_quote.is_some_and(|q| q.is_positive()) {
                return Err(CONFLICT);
            }
            p.validate(&fill.native_trade_id)?;
            self.posted_claims.check(p, &fill.native_trade_id)?;
        }
        let key = crate::ids::NativeFillKey {
            venue: order.venue.clone(),
            account: self.config.descriptor.account.clone(),
            instrument: order.instrument.clone(),
            native_trade_id: fill.native_trade_id.clone(),
        }
        .digest();
        self.posted_claims.observe(order, key, fill);
        Ok(())
    }

    // A resealed snapshot must not silently reverse the open FIFO. Opening
    // inventory and transferred fragments never supply a fabricated position.
    pub(super) fn restore_claim_fifo(&mut self) -> Result<()> {
        if !self.live_claims() {
            return Ok(());
        }
        // Include recipients without orders of their own. A previously
        // transferred fragment can be the first lot in an otherwise new book.
        for record in self.capital.position_transfers() {
            self.posted_claims.transfer(record);
        }
        for (owner, books) in &self.posted_claims.books {
            let mut prior = BTreeMap::<&InstrumentId, &Position>::new();
            if let Some(book) = self.ledger.strategy(owner) {
                for lot in &book.lots {
                    let Some(at) = lot.fill_ref.and_then(|key| self.posted_claims.buys.get(&key)) else {
                        // The unpositioned prefix is immutable. Never accept a
                        // snapshot that interleaves it with proved executions.
                        if prior.keys().any(|market| self.instrument_base(market) == Some(&lot.asset)) {
                            return Err(CONFLICT);
                        }
                        continue;
                    };
                    let key = lot.fill_ref.ok_or(CONFLICT)?;
                    let order = self
                        .fill_index
                        .get(&key)
                        .and_then(|id| self.order(id))
                        .ok_or(CONFLICT)?;
                    if self.instrument_base(&order.instrument) != Some(&lot.asset) {
                        return Err(CONFLICT);
                    }
                    let transferred = self.position_transfer_holds(owner, key);
                    if &order.strategy != owner && !transferred
                        || prior
                            .insert(&order.instrument, at)
                            .is_some_and(|last| last > at || last == at && !transferred)
                    {
                        return Err(CONFLICT);
                    }
                }
            }
            // A proved purchase may coexist with legacy history. A proved
            // disposition would have consumed an unproved FIFO and is invalid.
            if books.values().any(|c| c.legacy && c.disposition.is_some()) {
                return Err(CONFLICT);
            }
        }
        Ok(())
    }

    pub(super) fn claim_fifo_insertion(
        &self,
        order: &OrderEntry,
        key: Digest,
        report: &VenueReport,
        base: &AssetId,
        replay: bool,
    ) -> Result<Option<(usize, Digest)>> {
        let cursor = self
            .posted_claims
            .books
            .get(&order.strategy)
            .and_then(|books| books.get(&order.instrument));
        let mut pending = self
            .pending_fills
            .iter()
            .filter_map(|(other, (owner, row, _))| {
                if *other == key {
                    return None;
                }
                let same_book = row.instrument == order.instrument
                    && (*owner == order.id
                        || self
                            .order(owner)
                            .is_some_and(|o| o.strategy == order.strategy));
                Some((
                    same_book,
                    row.claim_position,
                    row.native_trade_id.as_deref(),
                ))
            });
        let Some(at) = report.claim_position else {
            // Old journals retain their unproved arrival order. Synthetic
            // controlled fills are permitted only on an unpositioned book.
            if cursor.is_some_and(|c| c.latest.is_some())
                || pending.any(|(same_book, proof, _)| same_book && proof.is_some())
                || !replay
                    && (self.config.descriptor.mode == Mode::Live
                        || report.provenance.starts_with("polymarket:finalized-"))
            {
                return Err(CONFLICT);
            }
            return Ok(None);
        };
        let native = report.native_trade_id.as_deref().ok_or(CONFLICT)?;
        self.posted_claims.check(at, native)?;
        if order.side == Side::Sell
            && self
                .account_observations
                .claim_predecessor_unresolved(key, &order.instrument, at)
        {
            return Err(CONFLICT);
        }
        let incoming = position(at);
        if (order.side == Side::Sell && cursor.is_some_and(|c| c.legacy))
            || self.account_observations.disputed_fill(key)
        {
            return Err(CONFLICT);
        }
        if self
            .claim_disposals
            .affects(&order.strategy, &order.instrument)
        {
            return Err(CONFLICT);
        }
        let tx = transaction(native)?;
        if pending.any(|(same_book, proof, id)| {
            proof.is_some_and(|prior| {
                incompatible(prior, at)
                    || prior.height != at.height
                        && id.and_then(|value| transaction(value).ok()) == Some(tx)
            }) || same_book && proof.is_none_or(|prior| position(prior) < incoming)
        }) {
            return Err(CONFLICT);
        }
        let Some(last) = cursor
            .and_then(|c| c.latest)
            .filter(|last| *last > incoming)
        else {
            return Ok(None);
        };
        if order.side != Side::Buy
            || cursor
                .and_then(|c| c.disposition)
                .is_some_and(|p| p >= incoming)
            || self.account_observations.unresolved()
            || !self.pending_redemptions.is_empty()
        {
            return Err(CONFLICT);
        }
        let book = self.ledger.strategy(&order.strategy).ok_or(CONFLICT)?;
        let mut parts = BTreeMap::new();
        let mut previous = None;
        let mut target = None;
        for (index, lot) in book
            .lots
            .iter()
            .enumerate()
            .filter(|(_, l)| &l.asset == base)
        {
            let Some(id) = lot.fill_ref else {
                if previous.is_some() {
                    return Err(CONFLICT);
                }
                continue;
            };
            let Some(&p) = self.posted_claims.buys.get(&id) else {
                // Only the already booked unpositioned prefix may be skipped.
                // This proves no ordering relationship across the boundary.
                if previous.is_some() || !cursor.is_some_and(|c| c.legacy) {
                    return Err(CONFLICT);
                }
                continue;
            };
            if previous.is_some_and(|before| before >= p) {
                return Err(CONFLICT);
            }
            previous = Some(p);
            if p < incoming {
                continue;
            }
            let owner = *self.fill_index.get(&id).ok_or(CONFLICT)?;
            let source = if owner == order.id {
                order
            } else {
                self.order(&owner).ok_or(CONFLICT)?
            };
            let fill = self.lot_fill(source, id, &mut parts).ok_or(CONFLICT)?;
            if source.strategy != order.strategy
                || source.instrument != order.instrument
                || source.side != Side::Buy
                || self.position_transfer_holds(&order.strategy, id)
                || lot.qty != fill.qty
                || lot.delivered != fill.qty
                || Some(lot.cost) != fill.gross_quote
                || lot.entry_fee != fill.fee
                || fill.claim_position.map(position) != Some(p)
            {
                return Err(CONFLICT);
            }
            target.get_or_insert((index, id));
        }
        if previous != Some(last) {
            return Err(CONFLICT);
        }
        target.map(Some).ok_or(CONFLICT)
    }
}

// Interleave pending paid claims with the new page. A pending sale must
// not run before an earlier purchase supplied on this very recovery pass.
pub(super) enum Row<'a> {
    Trade(&'a VenueTrade),
    Pending(&'a VenueReport),
}

impl Row<'_> {
    fn proof(&self) -> Option<ClaimPosition> {
        match self {
            Self::Trade(trade) => trade.claim_position,
            Self::Pending(report) => report.claim_position,
        }
    }

    pub(super) fn key(&self) -> Option<Position> {
        self.proof().map(position)
    }

    fn identity(&self, core: &EconomicCore) -> Result<(Digest, Option<LogicalOrderId>)> {
        match self {
            Self::Pending(report) => Ok((
                EconomicCore::fill_key(report)?,
                core.client_index.get(&report.client_order_id).copied(),
            )),
            Self::Trade(trade) => {
                let order = core.order_by_client_id(&trade.client_order_id);
                let d = &core.config.descriptor;
                let symbol = trade
                    .instrument
                    .as_ref()
                    .or_else(|| order.map(|o| &o.instrument))
                    .unwrap_or(&d.instrument);
                let key = crate::ids::NativeFillKey {
                    venue: d.venue.clone(),
                    account: d.account.clone(),
                    instrument: symbol.clone(),
                    native_trade_id: trade.native_trade_id.clone(),
                }
                .digest();
                Ok((key, order.map(|o| o.id)))
            }
        }
    }

    fn fact(&self, core: &EconomicCore) -> Json {
        match self {
            Self::Trade(trade) => core.trade_observation(trade),
            Self::Pending(report) => core.report_observation(
                report,
                core.order_by_client_id(&report.client_order_id)
                    .map(|o| o.side),
            ),
        }
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    Fill(Digest),
    Log(Position),
    Height(u64),
    Block(Digest),
    Transaction(Digest),
}

impl EconomicCore {
    // Each row belongs to at most five groups. A single conflicting peer
    // proves ambiguity for the entire group, even on a large forked page.
    // Never pick an execution by input order or compare every pair.
    pub(super) fn quarantine_claim_page(
        &mut self,
        rows: &mut Vec<Row<'_>>,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<()> {
        if rows.len() < 2 {
            return Ok(());
        }
        let mut groups = BTreeMap::<Group, Vec<usize>>::new();
        let mut identities = Vec::with_capacity(rows.len());
        for (i, row) in rows.iter().enumerate() {
            let (key, owner) = row.identity(self)?;
            identities.push((key, owner));
            // The installed fill and its immutable proof already arbitrate
            // redelivery. Keep that comparison on the settled-duplicate path.
            if self.fill_index.contains_key(&key) {
                continue;
            }
            groups.entry(Group::Fill(key)).or_default().push(i);
            if let Some(p) = row.proof() {
                let native = match row {
                    Row::Trade(t) => t.native_trade_id.as_str(),
                    Row::Pending(r) => r.native_trade_id.as_deref().ok_or(CONFLICT)?,
                };
                p.validate(native)?;
                groups
                    .entry(Group::Transaction(transaction(native)?))
                    .or_default()
                    .push(i);
                groups.entry(Group::Log(position(p))).or_default().push(i);
                groups.entry(Group::Height(p.height)).or_default().push(i);
                groups
                    .entry(Group::Block(p.block_hash))
                    .or_default()
                    .push(i);
            }
        }
        let mut competing = vec![None; rows.len()];
        let mut superseded = vec![false; rows.len()];
        for (group, indices) in groups {
            if indices.len() == 1 {
                continue;
            }
            // Prefer a priced witness for comparison. An incomplete first
            // observation cannot hide two different payments for the same log.
            let first = if matches!(group, Group::Fill(_)) {
                indices
                    .iter()
                    .copied()
                    .max_by_key(|&i| match &rows[i] {
                        Row::Trade(t) => (
                            t.gross_quote.is_some(),
                            t.instrument.is_some() && t.fee_asset.is_some(),
                        ),
                        Row::Pending(r) => (r.gross_quote.is_some(), false),
                    })
                    .unwrap_or(indices[0])
            } else {
                indices[0]
            };
            let differs = |i: usize| {
                i != first
                    && match group {
                        Group::Fill(_) => {
                            rows[first].proof() != rows[i].proof()
                                || rows[first].proof().is_some()
                                    && !account_observations::compatible(
                                        &rows[first].fact(self),
                                        &rows[i].fact(self),
                                    )
                        }
                        Group::Log(_) => identities[first].0 != identities[i].0,
                        Group::Height(_) => {
                            rows[first].proof().map(|p| p.block_hash)
                                != rows[i].proof().map(|p| p.block_hash)
                        }
                        Group::Block(_) | Group::Transaction(_) => {
                            rows[first].proof().map(|p| p.height)
                                != rows[i].proof().map(|p| p.height)
                        }
                    }
            };
            if let Some(other) = indices.iter().copied().find(|&i| differs(i)) {
                for i in indices {
                    competing[i].get_or_insert(if differs(i) { first } else { other });
                }
            } else if matches!(group, Group::Fill(_))
                && rows[first].proof().is_some()
                && matches!(rows[first], Row::Trade(t) if t.gross_quote.is_some() && t.instrument.is_some() && t.fee_asset.is_some())
            {
                // Drop only compatible incomplete duplicates. A newly inserted
                // pending row would otherwise mask the priced witness on this page.
                for i in indices {
                    superseded[i] = matches!(rows[i], Row::Trade(t) if t.gross_quote.is_none() || t.fee_asset.is_none() || t.instrument.is_none());
                }
            }
        }
        for (index, peer) in competing.iter().copied().enumerate() {
            let Some(peer) = peer else { continue };
            let (key, owner) = identities[index];
            // Neither competing position is authoritative. Preserve both
            // witnesses without allowing one confirmation to clear the pair.
            let pair = Json::object().set("competing_claim", rows[peer].fact(self));
            self.record_fill_conflict(key, owner, pair, rows[index].fact(self), logical, mono);
        }
        let mut peers = competing.into_iter().zip(superseded);
        rows.retain(|_| matches!(peers.next(), Some((None, false))));
        Ok(())
    }
}
