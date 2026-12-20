//! Preserve the exchange's fill order while individual orders await native amounts.
//! Only unresolved evidence is examined. Installed ledger history is never reordered.
use super::*;

const FULL: &str = "binance:spot-full:order-transact-time";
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
    if let Some((a, b)) = timed {
        if a != b {
            return a < b;
        }
    }
    match (sequence(id), sequence(later_id)) {
        (Some(a), Some(b)) if a.0 == b.0 || timed.is_some() => a < b,
        _ => false,
    }
}

impl EconomicCore {
    pub(super) fn live_spot_payments(&self) -> bool {
        let d = &self.config.descriptor;
        d.mode == Mode::Live && d.product == Product::Spot && d.venue.as_str() == "binance"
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
