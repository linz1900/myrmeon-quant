//! Preserve the exchange's fill order while individual orders await native amounts.
//! Only unresolved evidence is examined. Installed ledger history is never reordered.
use super::*;

pub(super) const FULL: &str = "binance:spot-full:order-transact-time";
const TAPE: &str = "recovery-observed";
const TRADES: &str = "binance:myTrades:trade-time";
const ALLOCATIONS: &str = "binance:myAllocations:allocation-time";
pub(super) const WAITING: &str = "earlier native spot consideration";

#[derive(Clone, Copy, Debug)]
pub(super) struct PendingStamp {
    pub sequence: u64,
    pub order_transaction_ns: Option<i64>,
}

impl From<u64> for PendingStamp {
    fn from(sequence: u64) -> Self {
        Self {
            sequence,
            order_transaction_ns: None,
        }
    }
}

impl PendingStamp {
    pub(super) fn write(&self, row: Json) -> Json {
        match self.order_transaction_ns {
            Some(ns) => row.set("order_transaction_ns", Json::int(ns)),
            None => row,
        }
    }

    pub(super) fn read(
        row: &Json,
        sequence: u64,
        report: &VenueReport,
        live_spot: bool,
    ) -> Result<Self> {
        let mut stamp = Self::from(sequence);
        if row.get("order_transaction_ns").is_some() {
            if !live_spot
                || !matches!(report.provenance.as_str(), TRADES | TAPE)
                || report.gross_quote.is_none()
            {
                return Err(EconError::Conflict {
                    what: "unexpected pending order time",
                });
            }
            stamp.order_transaction_ns = Some(row.int_field("order_transaction_ns")?);
        }
        Ok(stamp)
    }

    fn check_time(&self, stored: &VenueReport, incoming: &VenueReport) -> Result<()> {
        let known = match incoming.provenance.as_str() {
            TRADES | ALLOCATIONS | TAPE => trade_time(stored),
            FULL if stored.provenance == FULL => Some(stored.time.ticks_ns),
            FULL => self.order_transaction_ns,
            _ => None,
        };
        if known.is_some_and(|ns| ns != incoming.time.ticks_ns) {
            return Err(EconError::Conflict {
                what: "inconsistent native execution time evidence",
            });
        }
        Ok(())
    }

    // A myTrades payment supplies a precise execution time. The FULL time
    // belongs to the original order and must survive a checkpoint between
    // the quote observation and the eventual FillApplied.
    pub(super) fn merge(
        &mut self,
        stored: &mut VenueReport,
        incoming: &VenueReport,
        live_spot: bool,
    ) -> Result<Option<Json>> {
        // A verified recovery tape supplies an execution time too. Keep
        // its provenance separate from authenticated myTrades evidence.
        let precise = live_spot
            && (incoming.provenance == TRADES
                || (incoming.provenance == TAPE && stored.provenance == FULL));
        if live_spot {
            self.check_time(stored, incoming)?;
            // Either native message can arrive while the paid fill waits
            // behind a different order. Preserve both, independently of
            // their order of arrival and without replacing the payment.
            if stored.gross_quote.is_some() {
                let order_time = incoming.provenance == FULL
                    && matches!(stored.provenance.as_str(), TRADES | TAPE)
                    && self.order_transaction_ns.is_none()
                    && incoming.gross_quote.is_none();
                let trade_time = incoming.provenance == TRADES
                    && stored.provenance == TAPE
                    && stored.gross_quote == incoming.gross_quote;
                if order_time || trade_time {
                    if order_time {
                        self.order_transaction_ns = Some(incoming.time.ticks_ns);
                    } else {
                        stored.time = incoming.time.clone();
                        stored.provenance = incoming.provenance.clone();
                    }
                    return Ok(Some(
                        self.write(
                            Json::object()
                                .set("disposition", Json::str("FILL_PENDING_TIME"))
                                .set("observed", incoming.to_json()),
                        ),
                    ));
                }
            }
        }
        let upgrade = precise && stored.provenance == FULL;
        if incoming.gross_quote.is_none() || (stored.gross_quote.is_some() && !upgrade) {
            return Ok(None);
        }
        if upgrade {
            self.order_transaction_ns = Some(stored.time.ticks_ns);
        }
        stored.gross_quote = incoming.gross_quote;
        if precise {
            stored.time = incoming.time.clone();
            stored.provenance = incoming.provenance.clone();
        }
        Ok(Some(
            self.write(
                Json::object()
                    .set("disposition", Json::str("FILL_PENDING_QUOTE"))
                    .set("observed", incoming.to_json()),
            ),
        ))
    }

    pub(super) fn replay(
        &mut self,
        stored: &mut VenueReport,
        incoming: &VenueReport,
        payload: &Json,
        live_spot: bool,
    ) -> Result<()> {
        if payload.str_field("disposition") == Ok("FILL_PENDING_TIME") {
            let mut candidate = stored.clone();
            let mut stamp = *self;
            if !live_spot || stamp.merge(&mut candidate, incoming, true)?.as_ref() != Some(payload)
            {
                return Err(EconError::Conflict {
                    what: "invalid pending spot time evidence",
                });
            }
            *stored = candidate;
            *self = stamp;
            return Ok(());
        }
        if live_spot {
            self.check_time(stored, incoming)?;
        }
        if payload.get("order_transaction_ns").is_some() {
            if !live_spot
                || stored.provenance != FULL
                || !matches!(incoming.provenance.as_str(), TRADES | TAPE)
                || stored.time.ticks_ns != payload.int_field("order_transaction_ns")?
                || stored.gross_quote.is_some() && stored.gross_quote != incoming.gross_quote
            {
                return Err(EconError::Conflict {
                    what: "inconsistent pending order time",
                });
            }
            self.order_transaction_ns = Some(stored.time.ticks_ns);
        } else if stored.gross_quote.is_some() {
            return Err(EconError::Conflict {
                what: "duplicate pending consideration",
            });
        }
        // Old events did not retain both times. Preserve their exact state.
        stored.gross_quote = incoming.gross_quote;
        if live_spot
            && (incoming.provenance == TRADES
                || (incoming.provenance == TAPE && payload.get("order_transaction_ns").is_some()))
        {
            stored.time = incoming.time.clone();
            stored.provenance = incoming.provenance.clone();
        }
        Ok(())
    }
}

fn trade_time(report: &VenueReport) -> Option<i64> {
    matches!(report.provenance.as_str(), TRADES | ALLOCATIONS | TAPE)
        .then_some(report.time.ticks_ns)
}

fn sequence(id: &str) -> Option<(bool, u64)> {
    let digits = id.strip_prefix("sor:").unwrap_or(id);
    if digits.is_empty()
        || !digits.bytes().all(|b| b.is_ascii_digit())
        || (digits.len() > 1 && digits.starts_with('0'))
    {
        return None;
    }
    Some((digits != id, digits.parse().ok()?))
}

// Trade IDs and SOR allocation IDs have independent sequences. Only use
// exchange execution times across them, never the FULL transaction time.
fn precedes(first: &VenueReport, later_id: &str, later_ns: Option<i64>) -> bool {
    let Some(id) = first.native_trade_id.as_deref() else {
        return false;
    };
    let timed = trade_time(first).zip(later_ns);
    let ids = sequence(id).zip(sequence(later_id));
    // Within one stream the native sequence and execution times must agree.
    // Otherwise neither pending payment can safely post ahead of the other.
    if let Some((a, b)) = ids {
        if a.0 == b.0 {
            return a.1 < b.1 && timed.is_none_or(|(x, y)| x <= y);
        }
    }
    timed.is_some_and(|(x, y)| x < y || x == y && ids.is_some_and(|(a, b)| a < b))
}

// Derived solely from posted OMS fills. One position per book and symbol,
// independent of order count. Neither snapshots nor old events gain a field.
#[derive(Debug, Clone, Default)]
pub(super) struct PostedSpot {
    books: std::collections::BTreeMap<
        StrategyId,
        std::collections::BTreeMap<InstrumentId, LastExecution>,
    >,
}

#[derive(Debug, Clone, Default)]
struct LastExecution {
    // Ordinary trades and SOR allocations have separate native sequences.
    sequence: [Option<u64>; 2],
    timed: Option<(i64, bool, u64)>,
    sale: [Option<(i64, u64)>; 2],
    sale_id: [Option<u64>; 2],
    unknown_sale: bool,
}

fn occurrence(fill: &crate::oms::FillRecord) -> Option<i64> {
    // A legacy FULL transaction time is not execution evidence.
    fill.trade_occurrence_ns
        .or_else(|| (fill.order_transaction_ns != Some(fill.at_ns)).then_some(fill.at_ns))
}

impl PostedSpot {
    pub(super) fn observe(&mut self, order: &OrderEntry, fill: &crate::oms::FillRecord) {
        let last = self
            .books
            .entry(order.strategy.clone())
            .or_default()
            .entry(order.instrument.clone())
            .or_default();
        let Some((sor, id)) = sequence(&fill.native_trade_id) else {
            last.unknown_sale |= order.side == Side::Sell;
            return;
        };
        if order.side == Side::Sell {
            let sale_id = &mut last.sale_id[usize::from(sor)];
            *sale_id = (*sale_id).max(Some(id));
            if let Some(ns) = occurrence(fill) {
                let sale = &mut last.sale[usize::from(sor)];
                *sale = (*sale).max(Some((ns, id)));
            }
        }
        let cursor = &mut last.sequence[usize::from(sor)];
        *cursor = (*cursor).max(Some(id));
        if let Some(ns) = occurrence(fill) {
            last.timed = last.timed.max(Some((ns, sor, id)));
        }
    }
}

impl EconomicCore {
    pub(super) fn live_spot_payments(&self) -> bool {
        self.profile.spot_payments(self.config.descriptor.mode)
    }

    // A new purchase can precede posted purchases without revising past
    // earnings only when every displaced lot is still intact. Walk the
    // affected inventory only on an out-of-order arrival. The current
    // order is temporarily detached from the OMS by the calling writer.
    pub(super) fn spot_fifo_insertion(
        &self,
        order: &OrderEntry,
        report: &VenueReport,
        base: &AssetId,
    ) -> Result<Option<(usize, Digest)>> {
        let Some(last) = self
            .posted_spot
            .books
            .get(&order.strategy)
            .and_then(|books| books.get(&order.instrument))
        else {
            return Ok(None);
        };
        let Some((sor, id)) = report.native_trade_id.as_deref().and_then(sequence) else {
            return Ok(None);
        };
        let time = trade_time(report);
        let earlier = last.sequence[usize::from(sor)].is_some_and(|n| id < n)
            || time
                .zip(last.timed)
                .is_some_and(|(ns, prior)| (ns, sor, id) < prior);
        if !earlier {
            return Ok(None);
        }
        const CONFLICT: EconError = EconError::Conflict {
            what: "native spot execution precedes settled FIFO history",
        };
        let incoming = (time.ok_or(CONFLICT)?, sor, id);
        let other = usize::from(!sor);
        if order.side != Side::Buy
            || last.unknown_sale
            || last.sale_id[other] != last.sale[other].map(|(_, n)| n)
            || last
                .sale
                .iter()
                .enumerate()
                .any(|(stream, sale)| sale.is_some_and(|(ns, n)| (ns, stream != 0, n) >= incoming))
            || last.sale_id[usize::from(sor)].is_some_and(|n| n >= id)
            || self.account_observations.unresolved()
        {
            return Err(CONFLICT);
        }
        let book = self.ledger.strategy(&order.strategy).ok_or(CONFLICT)?;
        let mut parts = std::collections::BTreeMap::new();
        let mut target = None;
        // An equal FULL and tape timestamp has no distinct time witness
        // in old checkpoints. Within one native stream its numeric order
        // is still provable. Never use this fallback across SOR streams.
        let single_stream = last.sequence[other].is_none();
        let mut prior = None;
        let mut prior_time = None;
        for (index, lot) in book
            .lots
            .iter()
            .enumerate()
            .filter(|(_, lot)| &lot.asset == base)
        {
            let Some(key) = lot.fill_ref else {
                // Opening inventory may precede this account's executions.
                if prior.is_some() {
                    return Err(CONFLICT);
                }
                continue;
            };
            let owner = self.fill_index.get(&key).ok_or(CONFLICT)?;
            let old = if *owner == order.id {
                order
            } else {
                self.order(owner).ok_or(CONFLICT)?
            };
            if old.strategy != order.strategy && !self.position_transfer_holds(&order.strategy, key)
                || old.instrument != order.instrument
                || old.side != Side::Buy
            {
                return Err(CONFLICT);
            }
            let fill = self.lot_fill(old, key, &mut parts).ok_or(CONFLICT)?;
            let (stream, number) = sequence(&fill.native_trade_id).ok_or(CONFLICT)?;
            let witnessed = occurrence(fill);
            if let Some(ns) = witnessed {
                let current = (ns, stream, number);
                if prior_time.is_some_and(|before| before >= current)
                    || (stream == sor && (number < id) != (current < incoming))
                {
                    return Err(CONFLICT);
                }
                prior_time = Some(current);
            } else if !single_stream {
                return Err(CONFLICT);
            }
            if single_stream && (stream != sor || prior.is_some_and(|n| n >= number)) {
                return Err(CONFLICT);
            }
            prior = Some(number);
            let later = if single_stream {
                number > id
            } else {
                prior_time.is_some_and(|t| t > incoming)
            };
            if later {
                let delivered = if &fill.fee_asset == base {
                    fill.qty.checked_sub(fill.fee)?
                } else {
                    fill.qty
                };
                if lot.qty != delivered || fill.gross_quote != Some(lot.cost) {
                    return Err(CONFLICT);
                }
                target.get_or_insert((index, key));
            }
        }
        // Never move an execution into an unproven gap in inventory.
        if (single_stream && prior != last.sequence[usize::from(sor)])
            || (!single_stream && prior_time != last.timed)
        {
            return Err(CONFLICT);
        }
        target.map(Some).ok_or(CONFLICT)
    }

    pub(super) fn lot_fill<'a>(
        &self,
        order: &'a OrderEntry,
        key: Digest,
        parts: &mut std::collections::BTreeMap<Digest, &'a crate::oms::FillRecord>,
    ) -> Option<&'a crate::oms::FillRecord> {
        if let [one] = order.fills.as_slice() {
            return Some(one);
        }
        if !parts.contains_key(&key) {
            for part in &order.fills {
                let id = crate::ids::NativeFillKey {
                    venue: order.venue.clone(),
                    account: self.config.descriptor.account.clone(),
                    instrument: order.instrument.clone(),
                    native_trade_id: part.native_trade_id.clone(),
                }
                .digest();
                parts.insert(id, part);
            }
        }
        parts.get(&key).copied()
    }

    // A previously installed, inverted pair must not pass reconciliation
    // just because the amounts of both trades agree individually. Examine
    // only open FIFO lots and their original OMS evidence, never reprice them.
    pub(super) fn check_open_spot_fifo(&mut self, logical: &LogicalTime, mono: &MonoTime) {
        if !self.live_spot_payments() {
            return;
        }
        let mut conflicts = Vec::new();
        for (owner, book) in self.ledger.strategies() {
            if book.lots.len() < 2 {
                continue;
            }
            let mut prior = std::collections::BTreeMap::new();
            let mut parts = std::collections::BTreeMap::new();
            for key in book.lots.iter().filter_map(|lot| lot.fill_ref) {
                let Some(order) = self.fill_index.get(&key).and_then(|id| self.order(id)) else {
                    continue;
                };
                if &order.strategy != owner || order.side != Side::Buy {
                    continue;
                }
                let Some(fill) = self.lot_fill(order, key, &mut parts) else {
                    continue;
                };
                let Some(id) = sequence(&fill.native_trade_id) else {
                    continue;
                };
                let time = occurrence(fill);
                if let Some((last, last_id, last_time)) =
                    prior.insert(&order.instrument, (key, id, time))
                {
                    if id.0 == last_id.0 && id.1 < last_id.1
                        || time
                            .zip(last_time)
                            .is_some_and(|(a, b)| (a, id) < (b, last_id))
                    {
                        conflicts.push((key, order.id, last));
                        break;
                    }
                }
            }
        }
        for (key, owner, preceding) in conflicts {
            // A single confirmed trade cannot resolve a disputed ordering.
            let pair = Json::object()
                .set("preceding_fifo_fill", Json::str(preceding.hex()))
                .set("following_fifo_fill", Json::str(key.hex()));
            let fact = self.installed_fill_observation(key, &self.orders[&owner]);
            self.record_fill_conflict(key, Some(owner), pair, fact, logical, mono);
        }
    }

    pub(super) fn wait_for_predecessor(
        &self,
        order: &OrderEntry,
        key: Digest,
        report: &VenueReport,
    ) -> bool {
        if self.pending_fills.is_empty()
            || report
                .gross_quote
                .is_none_or(|amount| !amount.is_positive())
            || !self.live_spot_payments()
        {
            return false;
        }
        self.pending_fills.iter().any(|(other, (id, row, _))| {
            *other != key
                && row.instrument == order.instrument
                && (*id == order.id
                    || self
                        .order(id)
                        .is_some_and(|prior| prior.strategy == order.strategy))
                && !precedes(
                    report,
                    row.native_trade_id.as_deref().unwrap_or(""),
                    trade_time(row),
                )
        })
    }

    // The order currently being applied has already been put back. Each
    // retry uses the single-report path, so a long queue cannot recurse.
    pub(super) fn resume_paid_spot(
        &mut self,
        submitted: &VenueReport,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<()> {
        let Some(order) = self.order_by_client_id(&submitted.client_order_id) else {
            return Ok(());
        };
        let mut ready: Vec<_> = self
            .pending_fills
            .iter()
            .filter_map(|(key, (id, row, _))| {
                (row.instrument == submitted.instrument
                    && row.gross_quote.is_some()
                    && self
                        .order(id)
                        .is_some_and(|other| other.strategy == order.strategy)
                    && !self.account_observations.disputed_fill(*key))
                .then(|| row.clone())
            })
            .collect();
        // Nothing can pass a missing predecessor in a single sequence.
        // Avoid retrying the entire suffix on every out-of-order payment.
        if ready.len() == 1 && ready[0].native_trade_id == submitted.native_trade_id {
            return Ok(());
        }
        sort_payments(&mut ready);
        let all_timed = ready.iter().all(|row| trade_time(row).is_some());
        for row in ready {
            match self.apply_report_once(&row, logical, mono) {
                Err(EconError::NotFound { what: WAITING }) if all_timed => break,
                Err(EconError::NotFound { what: WAITING }) => continue,
                result => result?,
            }
        }
        Ok(())
    }

    // A quote saved before a crash can be absent from the next page. Retry
    // it at its proper position, never in front of an earlier tape entry.
    pub(super) fn retry_paid_before(
        &mut self,
        paid: &mut Vec<VenueReport>,
        next: Option<&VenueTrade>,
        report: &mut ReconcileReport,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) {
        paid.retain(|row| {
            if let Some(trade) = next {
                let symbol = trade
                    .instrument
                    .as_ref()
                    .unwrap_or(&self.config.descriptor.instrument);
                if symbol != &row.instrument
                    || !precedes(row, &trade.native_trade_id, Some(trade.at_ns))
                {
                    return true;
                }
            }
            let id = row.native_trade_id.clone().expect("validated pending fill");
            match self.apply_report_once(row, logical, mono) {
                Ok(()) => report.installed_fills.push(id),
                Err(EconError::NotFound { what: WAITING }) if next.is_some() => return true,
                Err(_) => report.unresolved_fills.push(id),
            }
            false
        });
    }
}

pub(super) fn sort_payments(ready: &mut [VenueReport]) {
    ready.sort_by_key(|row| {
        (
            trade_time(row),
            row.native_trade_id.as_deref().and_then(sequence),
        )
    });
}
