//! Contract-level evidence for cash outside order fills. These projections use
//! settled Journal facts only and never change the books or their totals.
use super::*;
use myrmeon_core::{ids::InstrumentId, perp::PositionSide};

type Buys<'a> = BTreeMap<Digest, (&'a AssetId, &'a InstrumentId, Cash)>;

#[derive(Default)]
pub(in crate::history) struct Burns(BTreeMap<(u64, usize), Vec<(Digest, Cash)>>);

fn redemptions(event: &DomainEvent) -> &[Json] {
    if event.event_type == DomainEventType::RecoveryObserved
        && event.payload.str_field("disposition") == Ok("PREDICTION_REDEMPTION_SETTLED")
    {
        if let Some(rows) = event.payload.get("attribution").and_then(Json::as_array) {
            return rows;
        }
    }
    &[]
}

// The redemption consumes FIFO lots in the receiving book. Inspect the exact
// remainder after earlier sales, transfers and burns, before this one commits.
fn sources(mut qty: Cash, lots: impl Iterator<Item = (Option<Digest>, Cash)>) -> Option<Vec<(Digest, Cash)>> {
    let mut refs = Vec::new();
    for (key, available) in lots {
        if !qty.is_positive() { break; }
        let take = qty.min(available);
        refs.push((key?, take));
        qty = qty.checked_sub(take).ok()?;
    }
    (qty.is_zero() && !refs.is_empty()).then_some(refs)
}

fn selected_burn(
    origins: Option<&Vec<(Digest, Cash)>>, buys: &Buys<'_>, instrument: &InstrumentId, base: &AssetId,
) -> bool {
    origins.is_some_and(|legs| !legs.is_empty() && legs.iter().all(|(key, qty)| {
        buys.get(key).is_some_and(|(asset, symbol, remaining)| {
            *asset == base && *symbol == instrument && qty.is_positive() && qty <= remaining
        })
    }))
}

impl Burns {
    pub(in crate::history) fn observe(&mut self, core: &EconomicCore, event: &DomainEvent) {
        for (index, row) in redemptions(event).iter().enumerate() {
            // Provisional observations are used only if Core accepts the entire
            // batch, including equality with its own per-book attribution.
            let Some((book, asset, qty)) = (|| {
                let strategy = StrategyId::new(row.str_field("strategy").ok()?).ok()?;
                let instrument = InstrumentId::new(row.str_field("instrument").ok()?).ok()?;
                let qty = Cash::parse(row.str_field("burned_shares").ok()?).ok()?;
                Some((core.ledger().strategy(&strategy)?, core.instrument_base(&instrument)?, qty))
            })() else { continue; };
            let lots = book.lots.iter().filter(|lot| &lot.asset == asset).map(|lot| (lot.fill_ref, lot.qty));
            if let Some(legs) = sources(qty, lots) {
                self.0.insert((event.sequence, index), legs);
            }
        }
    }

    pub(super) fn project(
        &self, core: &EconomicCore, strategy: &StrategyId, events: &[&DomainEvent], buys: &mut Buys<'_>,
    ) -> Result<Json> {
        let mut burned = Amounts::default();
        let mut received = Amounts::default();
        let mut fees = Amounts::default();
        let mut reserved = Amounts::default();
        let (mut allocated, mut excluded) = (0, 0);
        for event in events {
            for (index, row) in redemptions(event).iter().enumerate() {
                if row.str_field("strategy")? != strategy.as_str() { continue; }
                let instrument = InstrumentId::new(row.str_field("instrument")?)?;
                let base = core.instrument_base(&instrument).ok_or_else(mismatch)?;
                let origins = self.0.get(&(event.sequence, index));
                if !selected_burn(origins, buys, &instrument, base) {
                    excluded += 1;
                    continue;
                }
                for (key, qty) in origins.into_iter().flatten() {
                    let left = &mut buys.get_mut(key).ok_or_else(mismatch)?.2;
                    *left = left.checked_sub(*qty)?;
                    if left.is_negative() { return Err(mismatch()); }
                }
                allocated += 1;
                burned.add(base, Cash::parse(row.str_field("burned_shares")?)?)?;
                received.add(&AssetId::new(row.str_field("collateral_asset")?)?,
                    Cash::parse(row.str_field("received")?)?)?;
                fees.add(&AssetId::new(row.str_field("fee_asset")?)?, Cash::parse(row.str_field("fee")?)?)?;
            }
        }
        for ((owner, asset), qty) in core.pending_redemption_reservations()? {
            if &owner == strategy { reserved.add(&asset, qty)?; }
        }
        Ok(Json::object()
            .set("allocated", Json::int(allocated))
            .set("excluded_book", Json::int(excluded))
            .set("burned", burned.rows())
            .set("received", received.rows())
            .set("fees", fees.rows())
            .set("book_reserved", reserved.rows()))
    }
}

// An opening or reversal establishes the source of exposure. A reduction,
// including one ordered by the successor, cannot make that successor its owner.
#[derive(Default)]
struct Exposure {
    sides: BTreeMap<PositionSide, (Cash, u64, bool)>,
    timeline: Vec<(i64, bool)>,
    incomplete: bool,
}

impl Exposure {
    fn fill(&mut self, at: i64, side: PositionSide, delta: Cash, after: Cash, selected: bool) -> Result<()> {
        let (qty, count, original) = self.sides.entry(side).or_default();
        if at <= 0 || self.timeline.last().is_some_and(|(last, _)| at < *last)
            || qty.checked_add(delta)? != after
        {
            self.incomplete = true;
        }
        if qty.is_zero() || qty.is_positive() != after.is_positive() {
            *original = selected;
        } else if qty.is_positive() == delta.is_positive() {
            *original &= selected;
        }
        *qty = after;
        *count += 1;
        let mut open = self.sides.values().filter(|(qty, _, _)| !qty.is_zero());
        let unique = open.next().is_some_and(|(_, _, mine)| *mine) && open.next().is_none();
        self.timeline.push((at, unique));
        Ok(())
    }

    fn owns(&self, at: i64) -> bool {
        if self.incomplete { return false; }
        // A payment at the same time as a trade has no proven ordering.
        matches!(self.timeline.binary_search_by_key(&at, |row| row.0), Err(i) if i > 0 && self.timeline[i - 1].1)
    }
}

fn exposures(
    core: &EconomicCore, strategy: &StrategyId, orders: &[(&LogicalOrderId, &OrderEntry)],
    events: &[&DomainEvent], traces: &mut BTreeMap<InstrumentId, Exposure>,
) -> Result<()> {
    let selected: BTreeSet<_> = orders.iter().map(|(id, _)| **id).collect();
    let mut pending = BTreeMap::new();
    for (id, order) in core.orders().filter(|(_, o)| &o.strategy == strategy) {
        let Some(trace) = traces.get_mut(&order.instrument) else { continue; };
        let mut filled = Cash::ZERO;
        for fill in &order.fills {
            filled = filled.checked_add(fill.qty)?;
            let key = NativeFillKey {
                venue: order.venue.clone(),
                account: core.config().descriptor.account.clone(),
                instrument: order.instrument.clone(),
                native_trade_id: fill.native_trade_id.clone(),
            }.digest();
            if pending.insert(key, (order, fill, selected.contains(id))).is_some() {
                return Err(mismatch());
            }
        }
        trace.incomplete |= filled != order.filled_qty
            || order.terminal_cumulative_qty.is_some_and(|expected| expected != filled);
    }
    for event in events {
        if event.event_type != DomainEventType::FillApplied { continue; }
        let Some((order, fill, mine)) = event.fill_ref.and_then(|key| pending.remove(&key)) else { continue; };
        let trace = traces.get_mut(&order.instrument).ok_or_else(mismatch)?;
        let settlement = PerpSettlement::from_json(event.payload.get("perp_settlement").ok_or_else(mismatch)?)?;
        let trade_time = event.payload.get("report").is_some_and(|r| {
            r.str_field("provenance") == Ok("binance:userTrades:trade-time")
        });
        trace.incomplete |= !trade_time || event.order_ref != Some(order.id)
            || settlement.flat != settlement.position_qty_after.is_zero();
        let delta = if order.side == Side::Buy { fill.qty } else { fill.qty.checked_neg()? };
        trace.fill(fill.at_ns, order.perp_position_side()?, delta, settlement.position_qty_after, mine)?;
    }
    for (order, _, _) in pending.values() {
        traces.get_mut(&order.instrument).ok_or_else(mismatch)?.incomplete = true;
    }
    for (instrument, trace) in traces {
        for side in [PositionSide::Both, PositionSide::Long, PositionSide::Short] {
            let (qty, count, _) = trace.sides.get(&side).copied().unwrap_or_default();
            let actual = core.perp().position_on(strategy, instrument, side);
            trace.incomplete |= actual.map(|p| (p.qty, p.fill_count)).unwrap_or_default() != (qty, count);
        }
    }
    Ok(())
}

pub(super) fn funding(
    core: &EconomicCore, strategy: &StrategyId, orders: &[(&LogicalOrderId, &OrderEntry)], events: &[&DomainEvent],
) -> Result<Json> {
    let mut traces = BTreeMap::new();
    let mut rows = Vec::new();
    let (mut allocated, mut excluded, mut unassigned) = (0, 0, 0);
    for (owner, row) in core.posted_funding() {
        let Some(owner) = owner else { unassigned += 1; continue; };
        if owner != strategy.as_str() { continue; }
        let Some(instrument) = row.str_field("instrument").ok().and_then(|id| InstrumentId::new(id).ok()) else {
            excluded += 1;
            continue;
        };
        traces.entry(instrument.clone()).or_insert_with(Exposure::default);
        rows.push((instrument, row));
    }
    if !traces.is_empty() {
        exposures(core, strategy, orders, events, &mut traces)?;
    }
    let (mut received, mut paid) = (Cash::ZERO, Cash::ZERO);
    for (instrument, row) in rows {
        if row.str_field("asset")? != core.config().quote.as_str() || !traces[&instrument].owns(row.int_field("at_ns")?) {
            excluded += 1;
            continue;
        }
        let amount = Cash::parse(row.str_field("amount")?)?;
        if amount.is_negative() {
            paid = paid.checked_sub(amount)?;
        } else {
            received = received.checked_add(amount)?;
        }
        allocated += 1;
    }
    Ok(Json::object()
        .set("allocated", Json::int(allocated))
        .set("excluded_book", Json::int(excluded))
        .set("unassigned_account", Json::int(unassigned))
        .set("received", Json::str(received.to_canonical()))
        .set("paid", Json::str(paid.to_canonical())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_keeps_reduced_exposure_and_never_splits_a_mixed_position() {
        let mut trace = Exposure::default();
        let side = PositionSide::Both;
        let n = Cash::from_raw;
        // A opens, B reduces, B adds to A's remainder, then B flips short.
        trace.fill(10, side, n(5), n(5), true).unwrap();
        trace.fill(20, side, n(-2), n(3), false).unwrap();
        trace.fill(30, side, n(1), n(4), false).unwrap();
        trace.fill(40, side, n(-6), n(-2), false).unwrap();
        trace.fill(50, side, n(3), n(1), true).unwrap();
        assert!(!trace.owns(9) && !trace.owns(10) && !trace.owns(20));
        assert!(trace.owns(15) && trace.owns(25));
        assert!(!trace.owns(31) && !trace.owns(41));
        assert!(trace.owns(51));

        let mut hedged = Exposure::default();
        hedged.fill(10, PositionSide::Long, n(3), n(3), true).unwrap();
        hedged.fill(20, PositionSide::Short, n(-2), n(-2), false).unwrap();
        assert!(hedged.owns(19) && !hedged.owns(21));
        // The settlement quantities prove the transition order even if two
        // trades share a venue timestamp. A payment at that instant stays out.
        let mut tied = Exposure::default();
        tied.fill(10, side, n(3), n(3), true).unwrap();
        tied.fill(20, side, n(1), n(4), true).unwrap();
        tied.fill(20, side, n(1), n(5), true).unwrap();
        assert!(tied.owns(15) && !tied.owns(20) && tied.owns(21));
        for (at, after) in [(9, 4), (20, 5)] {
            let mut partial = Exposure::default();
            partial.fill(10, side, n(3), n(3), true).unwrap();
            partial.fill(at, side, n(1), n(after), true).unwrap();
            assert!(!partial.owns(25));
        }
    }

    #[test]
    fn burn_uses_remaining_fifo_lots_and_requires_a_complete_single_contract() {
        let symbol = InstrumentId::new("YES").unwrap();
        let base = AssetId::new("YES").unwrap();
        let old = Digest::of(b"old");
        let new = Digest::of(b"new");
        let n = Cash::from_raw;
        let lots = [(Some(old), n(2)), (Some(new), n(3))];
        let buys = BTreeMap::from([(old, (&base, &symbol, n(2)))]);
        let successor = BTreeMap::from([(new, (&base, &symbol, n(3)))]);
        let first = sources(n(1), lots.into_iter()).unwrap();
        assert_eq!(first, vec![(old, n(1))]);
        assert!(selected_burn(Some(&first), &buys, &symbol, &base));
        assert!(!selected_burn(Some(&first), &successor, &symbol, &base));
        let mixed = sources(n(3), lots.into_iter()).unwrap();
        assert_eq!(mixed, vec![(old, n(2)), (new, n(1))]);
        assert!(!selected_burn(Some(&mixed), &buys, &symbol, &base));
        assert!(!selected_burn(Some(&mixed), &successor, &symbol, &base));
        assert!(sources(n(7), lots.into_iter()).is_none());
        assert!(sources(n(1), [(None, n(1))].into_iter()).is_none());
    }
}
