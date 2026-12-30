//! Shared managed PAPER settlement. The policy is independent of fixture
//! markers. Replay observes the source Core without changing its authority.
use super::*;
use myrmeon_core::event::{SpotFeePolicy, VenueReport};
use myrmeon_core::oms::OrderEntry;

pub(crate) const SCHEMA: &str = "myrmeon-paper-settlement/7";

/// The original accepted hold must equal posted principal, posted quote
/// fees and the remaining reservation. Never infer a missing fee or price.
pub(super) fn original_hold(core: &EconomicCore, order: &OrderEntry) -> Option<Cash> {
    if order.state == OrderState::Acked && order.fills.is_empty() && order.filled_qty.is_zero() {
        return Some(order.reserved_cash);
    }
    if order.state != OrderState::PartiallyFilled
        || core.config().descriptor.spot_fees != SpotFeePolicy::Quote
        || !order.filled_qty.is_positive()
        || order.filled_qty >= order.qty
        || order.fills.is_empty()
    {
        return None;
    }
    let mut seen = BTreeSet::new();
    let mut cash = order.reserved_cash;
    let mut qty = Cash::ZERO;
    for fill in &order.fills {
        let principal = fill.gross_quote?;
        if !principal.is_positive() || !fill.qty.is_positive() || fill.fee.is_negative()
            || fill.claim_position.is_some() || fill.fee_asset != core.config().quote
            || fill.native_trade_id.trim().is_empty() || !seen.insert(&fill.native_trade_id)
            || order.venue_order_id.as_ref() != Some(&fill.venue_order_id)
        {
            return None;
        }
        qty = qty.checked_add(fill.qty).ok()?;
        cash = cash.checked_add(principal).ok()?.checked_add(fill.fee).ok()?;
    }
    (qty == order.filled_qty).then_some(cash)
}

/// Preserve proposal order and account for every open obligation, even if
/// a different strategy supplied the first order in Core's iteration order.
/// Each sibling requires its own original receipt and independent STOP.
pub(super) fn pending_set(core: &EconomicCore, target: &StrategyId, batch: bool) -> Option<Json> {
    let (_, owned) = core.orders().find(|(_, o)| &o.strategy == target && core.order_obligation_open(o))?;
    let decision = |order: &OrderEntry| {
        core.accepted_receipts()
            .find(|receipt| receipt.order_refs.iter().any(|r| r.logical_order_id == order.id))
    };
    let refs = &decision(owned)?.order_refs;
    if !(if batch { valid_batch(refs.len()) } else { refs.len() == 1 }) {
        return None;
    }
    let mut venues = BTreeSet::new();
    let mut clients = BTreeSet::new();
    let mut ids = BTreeSet::new();
    let mut orders = Vec::new();
    for reference in refs {
        let order = core.order(&reference.logical_order_id)?;
        if !core.order_obligation_open(order) || !venues.insert(order.venue_order_id.as_deref()?)
            || !ids.insert(order.id) || !clients.insert(order.client_order_id.as_str())
        {
            return None;
        }
        orders.push(pending_row(core, target, order)?);
    }
    let mut others = BTreeMap::new();
    for (_, order) in core.orders().filter(|(_, o)| core.order_obligation_open(o)) {
        if &order.strategy == target {
            if !ids.contains(&order.id) { return None; }
            continue;
        }
        if !venues.insert(order.venue_order_id.as_deref()?)
            || !clients.insert(order.client_order_id.as_str())
            || decision(order)?.order_refs.len() != 1
            || others.insert(&order.strategy, pending_row(core, &order.strategy, order)?).is_some()
        {
            return None;
        }
    }
    let original = if batch {
        Json::object().set("schema", Json::str(BATCH)).set("orders", Json::array(orders))
    } else {
        orders.pop()?
    };
    Some(match others.len() {
        0 => original,
        1 => original.set("sibling_order", others.into_values().next()?),
        _ => original.set("sibling_orders", Json::array(others.into_values().collect())),
    })
}

// If the old format already proves one complete buy (or one pair), retain
// it. A contiguous tail from another owner can hide an earlier shared cut.
pub(super) fn crosses_owners(epochs: &[DurableEpoch]) -> bool {
    let [.., source, replacement] = epochs else { return false };
    let mut owner = None;
    for event in source.events.iter().rev().take_while(|e| movement(e))
        .chain(replacement.events.iter().filter(|e| movement(e)))
    {
        if let Some(id) = event.strategy_instance.as_ref() {
            if owner.replace(id).is_some_and(|previous| previous != id) {
                return true;
            }
        }
    }
    false
}

fn movement(event: &DomainEvent) -> bool {
    matches!(event.event_type, DomainEventType::FillApplied | DomainEventType::OrderTerminal)
}

// The manager reads its sealed pause after economic replay. Do not guess
// where the pause occurred among contiguous partial fills. Preserve only
// cuts that can be reproduced by the same pending-order validator.
fn collect_cuts(core: &EconomicCore, cuts: &mut Vec<Json>) {
    let mut owners = BTreeMap::new();
    for (_, order) in core.orders().filter(|(_, o)| core.order_obligation_open(o)) {
        *owners.entry(&order.strategy).or_insert(0usize) += 1;
    }
    for (owner, count) in owners {
        let Some(active) = pending(core, owner, count > 1) else { continue };
        let Some(head) = core.last_event_id() else { continue };
        // Store fill bodies once at the end of replay. The sealed order
        // digest binds the exact fill count and content at this cut.
        let mut orders = Json::object();
        for (_, entry) in core.orders().filter(|(_, o)| core.order_obligation_open(o)) {
            orders = orders.set(entry.id.hex(), entry.to_state_json()
                .set("fills", Json::int(entry.fills.len() as i64)));
        }
        cuts.push(Json::object()
            .set("orders", orders)
            .set("strategy_id", Json::str(owner.as_str()))
            .set("durable_prefix", Json::int(core.seq() as i64))
            .set("durable_digest", Json::str(head.hex()))
            .set("ledger_digest", Json::str(ledger(core)))
            .set("economic_revision", Json::int(core.financial_revision() as i64))
            .set("pending_digest", Json::str(Digest::of_json(&active).hex())));
    }
}

fn verified_report(core: &EconomicCore, order: &OrderEntry, event: &DomainEvent) -> Option<VenueReport> {
    let report = VenueReport::from_json(event.payload.get("report")?).ok()?;
    if event.strategy_instance.as_ref() != Some(&order.strategy)
        || event.order_ref != Some(order.id)
        || event.attempt_ref != order.attempt_id || event.attempt_ref.is_none()
        || event.auth_generation != order.auth_generation
        || report.venue != order.venue
        || report.account != core.config().descriptor.account
        || report.instrument != order.instrument
        || report.client_order_id != order.client_order_id.as_str()
        || order.venue_order_id.as_ref() != Some(&report.venue_order_id)
        || report.time.timeline_id != *core.timeline()
        || report.time.ticks_ns <= 0 || report.time.ticks_ns > event.logical_time.ticks_ns
        || report.claim_position.is_some() || report.fee_asset != core.config().quote
    {
        return None;
    }
    Some(report)
}

fn verify_ack(core: &EconomicCore, order: &OrderEntry, event: &DomainEvent) -> Option<()> {
    let report = verified_report(core, order, event)?;
    (report.kind == VenueReportKind::Accepted && report.provenance == "sim-venue"
        && report.price == order.price && report.qty == Qty::ZERO
        && report.native_trade_id.is_none() && report.fee.is_zero()
        && report.gross_quote.is_none() && event.fill_ref.is_none()).then_some(())
}

// Replay has re-computed every reservation and fill. This pass independently
// joins each event to its own acknowledged order and tape observation.
fn executions(
    image: &EconomicCore,
    source: &DurableEpoch,
    events: &[&DomainEvent],
    charges: &[DomainEvent],
) -> Option<Vec<Json>> {
    use DomainEventType::*;
    let mut debits = BTreeMap::new();
    for charge in charges {
        if charge.event_type != RecoveryObserved
            || charge.payload.str_field("disposition") != Ok("PAPER_QUOTE_FEE_REPORTED_V1")
            || charge.auth_generation != image.auth_generation()
            || debits.insert(charge.fill_ref?, charge).is_some()
        {
            return None;
        }
    }
    let mut acks = BTreeMap::new();
    let mut terminal = BTreeSet::new();
    let mut traded = BTreeSet::new();
    let mut rows = Vec::new();
    let mut observed: Option<&DomainEvent> = None;
    for ack in source.events.iter().filter(|e| e.event_type == OrderAcknowledged) {
        acks.entry(ack.order_ref?).or_insert_with(Vec::new).push(ack);
    }
    for (i, &e) in events.iter().enumerate() {
        let id = e.order_ref?;
        let order = image.order(&id)?;
        let tape = e.stream_epoch != source.epoch;
        if e.event_type == RecoveryObserved {
            let fill = observed.take()?;
            let report = VenueReport::from_json(fill.payload.get("report")?).ok()?;
            if !tape || e.order_ref != fill.order_ref || e.fill_ref != fill.fill_ref
                || e.auth_generation != fill.auth_generation || e.strategy_instance.is_some()
                || e.attempt_ref.is_some() || e.logical_time != fill.logical_time
                || e.mono_time != fill.mono_time
                || !matches_tape(&e.payload, &fill.payload, report.time.ticks_ns, e.logical_time.ticks_ns)
            {
                return None;
            }
            continue;
        }
        let [ack] = acks.get(&id)?.as_slice() else { return None };
        verify_ack(image, order, ack)?;
        if ack.sequence >= e.sequence || terminal.contains(&id)
            || order.auth_generation != image.auth_generation()
            || order.side != Side::Buy || order.product != Product::Spot
            || order.terminal_cumulative_qty != Some(order.filled_qty)
            || image.order_obligation_open(order)
        {
            return None;
        }
        let report = verified_report(image, order, e)?;
        let mut row = Json::object()
            .set("order_ref", Json::str(id.hex()))
            .set("strategy", Json::str(order.strategy.as_str()))
            .set("event", Json::str(e.event_id.hex()))
            .set("report", e.payload.get("report")?.clone())
            .set("sequence", Json::int(e.sequence as i64));
        match e.event_type {
            FillApplied => {
                let fill = e.fill_ref?;
                let deferred = report.provenance == EconomicCore::SPLIT_BUY_GROSS;
                if deferred {
                    let charge = debits.remove(&fill)?;
                    let hold = e.payload.get("pending_quote_fee_v1")?;
                    let (pending, paid) = image.separate_quote_fee(id, fill);
                    if tape || !report.fee.is_zero() || report.kind != VenueReportKind::Filled
                        || !paid.is_positive() || !pending.is_zero()
                        || hold.str_field("reserved").ok()? != paid.to_canonical()
                        || charge.payload.get("fact")?.get("hold")? != hold
                        || charge.order_ref != Some(id) || charge.sequence <= e.sequence
                        || charge.strategy_instance != e.strategy_instance
                    {
                        return None;
                    }
                    row = row.set("first_fee_event", Json::str(charge.event_id.hex()))
                        .set("first_fee", Json::str(paid.to_canonical()));
                }
                if observed.is_some() || !traded.insert(fill)
                    || !matches!(report.kind, VenueReportKind::PartiallyFilled | VenueReportKind::Filled)
                    || report.native_trade_id.as_ref().is_none_or(|id| id.trim().is_empty())
                    || !report.qty.is_positive() || report.fee.is_negative()
                    || report.gross_quote.is_none_or(|q| !q.is_positive())
                    || (!deferred && report.provenance != if tape { "recovery-observed" } else { "sim-venue" })
                    || (tape && report.kind != VenueReportKind::PartiallyFilled)
                {
                    return None;
                }
                row = row.set("fill_id", Json::str(fill.hex()));
                if tape { observed = Some(e); }
            }
            OrderTerminal => {
                if e.fill_ref.is_some() || !terminal.insert(id) {
                    return None;
                }
                match order.state {
                    OrderState::Filled => {
                        let prior = events.get(i.checked_sub(1)?)?;
                        if prior.event_type != FillApplied || prior.order_ref != Some(id)
                            || prior.payload.get("report") != e.payload.get("report")
                            || order.filled_qty != order.qty
                        {
                            return None;
                        }
                    }
                    OrderState::Canceled | OrderState::Expired => {
                        if observed.is_some() || order.filled_qty >= order.qty
                            || !matches!((order.state, report.kind),
                                (OrderState::Canceled, VenueReportKind::Canceled)
                                | (OrderState::Expired, VenueReportKind::Expired))
                            || report.native_trade_id.is_some() || !report.fee.is_zero()
                            || report.gross_quote.is_some() || Cash::from(report.qty) != order.filled_qty
                            || report.provenance != if tape { "recovery-terminal:sim-venue" } else { "sim-venue" }
                        {
                            return None;
                        }
                    }
                    _ => return None,
                }
                if !order.reserved_cash.is_zero() || !order.reserved_qty.is_zero()
                    || !order.reserved_fee.is_zero()
                    || (order.filled_qty.is_zero() && (!order.fills.is_empty()
                        || order.state != OrderState::Canceled || !order.released.is_positive()))
                    || Cash::parse(e.payload.str_field("released").ok()?).ok()? != order.released
                {
                    return None;
                }
                row = row.set("terminal", Json::Bool(true))
                    .set("state", e.payload.get("state")?.clone())
                    .set("filled_qty", e.payload.get("filled_qty")?.clone())
                    .set("released", e.payload.get("released")?.clone());
            }
            _ => return None,
        }
        rows.push(row);
    }
    (observed.is_none() && !terminal.is_empty() && debits.is_empty()).then_some(rows)
}

pub(super) fn witness(opening: &EconomicCore, epochs: &[DurableEpoch]) -> Option<Json> {
    let [.., source, replacement] = epochs else { return None };
    let (account, recovered) = replacement.events.split_last()?;
    let fee_start = recovered.iter().position(|e| matches!(e.payload.str_field("disposition"),
        Ok("ACCOUNT_SETTLEMENT" | "PAPER_QUOTE_FEE_REPORTED_V1")))
        .unwrap_or(recovered.len());
    let (recovered, confirmations) = recovered.split_at(fee_start);
    let end = source.events.last()?;
    if opening.seq() != 0 || opening.config().descriptor.mode != Mode::Paper
        || opening.config().descriptor.product != Product::Spot
        || opening.config().descriptor.spot_fees != SpotFeePolicy::Quote
        || account.event_type != DomainEventType::RecoveryObserved
        || account.order_ref.is_some() || account.strategy_instance.is_some()
        || account.fill_ref.is_some() || account.attempt_ref.is_some()
        || account.sequence != replacement.durable_prefix || account.event_id != replacement.durable_digest
        || end.sequence != source.durable_prefix || end.event_id != source.durable_digest
        || epochs.iter().enumerate().any(|(i, e)| e.epoch != i as u64 + 1)
    {
        return None;
    }
    let first = source.events.iter().rposition(|e| !movement(e))? + 1;
    let tail: Vec<_> = source.events[first..].iter().chain(recovered).collect();
    let start = tail.first()?.sequence;
    let replacement_start = source.durable_prefix.checked_add(1)?;
    if !movement(tail[0]) || tail.iter().any(|e| !movement(e) && e.event_type != DomainEventType::RecoveryObserved) {
        return None;
    }
    let mut image = opening.clone();
    let mut cuts = Vec::new();
    let history: Vec<_> = epochs.iter().flat_map(|e| &e.events)
        .take_while(|e| e.sequence < account.sequence).collect();
    image.replay_batch_observed(&history, |core, event| {
        if event.sequence >= start && event.sequence <= replacement_start
            && movement(event)
        {
            collect_cuts(core, &mut cuts);
        }
    }).ok()?;
    let prefix = cuts.first()?.uint_field::<u64>("durable_prefix").ok()?;
    let events = tail.get(usize::try_from(prefix.checked_add(1)?.checked_sub(start)?).ok()?..)?;
    if image.seq().checked_add(1)? != account.sequence || image.auth_generation() != account.auth_generation
        || image.has_unresolved_settlement() || image.external_order_obligations().len() != 0
        || image.orders().any(|(_, o)| image.order_obligation_open(o))
    {
        return None;
    }
    // Do not reinterpret an unproven ordinary whole-fill witness as a split.
    let first_owner = &image.order(&events.first()?.order_ref?)?.strategy;
    let large_batch = cuts.iter().any(|cut| cut.get("orders").and_then(Json::as_object)
        .is_some_and(|orders| orders.len() > 2));
    if !large_batch && !events.iter().any(|e| e.order_ref.and_then(|id| image.order(&id)).is_some_and(|order| {
        &order.strategy != first_owner || order.fills.len() > 1 || order.filled_qty < order.qty
    })) {
        return None;
    }
    let (charges, confirmations) = if confirmations.first().is_some_and(|e|
        e.payload.str_field("disposition") == Ok("PAPER_QUOTE_FEE_REPORTED_V1"))
    {
        (confirmations, &[][..])
    } else {
        (&[][..], confirmations)
    };
    let executions = Json::array(executions(&image, source, events, charges)?);
    let mut posted = Json::object();
    for id in events.iter().filter_map(|e| e.order_ref).collect::<BTreeSet<_>>() {
        let entry = image.order(&id)?;
        posted = posted.set(id.hex(), Json::array(entry.fills.iter().map(|f| f.to_state_json()).collect()));
    }
    let last = image.orders().flat_map(|(_, order)| &order.fills).map(|f| f.at_ns).max()?;
    let settled = ledger(&image);
    let proof = if confirmations.is_empty() {
        if !clean_account(image, account, last) { return None; }
        if charges.is_empty() {
            Json::object()
        } else {
            let ids = charges.iter().map(|e| Json::str(e.event_id.hex())).collect();
            Json::object().set("first_fees", Json::array(ids))
        }
    } else {
        let fees = confirmed_fees(&image, account, confirmations, events)?;
        if !reconciled_account(image, account, last) { return None; }
        Json::object().set("confirmed_fees", fees)
    };
    Some(proof
        .set("schema", Json::str(SCHEMA))
        .set("service_epoch", Json::int(source.epoch as i64))
        .set("service_head", Json::str(source.durable_digest.hex()))
        .set("settlement_epoch", Json::int(replacement.epoch as i64))
        .set("auth_generation", Json::int(account.auth_generation as i64))
        .set("prior_head", Json::str(account.event_id.hex()))
        .set("settled_ledger_digest", Json::str(settled))
        .set("cuts", Json::array(cuts))
        .set("posted_fills", posted)
        .set("execution_digest", Json::str(Digest::of_json(&executions).hex()))
        .set("executions", executions))
}

// A late disclosure can only attest to a quote fee already charged by a
// specific native execution. No inferred owner, adjustment or second debit.
fn confirmed_fees(
    image: &EconomicCore, account: &DomainEvent, rows: &[DomainEvent], events: &[&DomainEvent],
) -> Option<Json> {
    let statement = account.payload.get("witness")?;
    let mut declarations = BTreeMap::new();
    for row in statement.get("settlements")?.as_array()? {
        let id = row.str_field("id").ok()?;
        if id.is_empty() || declarations.insert(id, row).is_some_and(|prior| prior != row) {
            return None;
        }
    }
    let mut seen = BTreeSet::new();
    let mut pins = Vec::new();
    for e in rows {
        let row = e.payload.get("settlement")?;
        let trade = row.str_field("native_trade_id").ok()?;
        let order = image.order_by_client_id(row.str_field("client_order_id").ok()?)?;
        let fill = order.has_fill(trade)?;
        if e.event_type != DomainEventType::RecoveryObserved || e.order_ref.is_some()
            || e.strategy_instance.is_some() || e.fill_ref.is_some() || e.attempt_ref.is_some()
            || e.auth_generation != account.auth_generation
            || e.payload.str_field("disposition") != Ok("ACCOUNT_SETTLEMENT")
            || e.payload.get("cutoff_ns") != statement.get("cutoff_ns")
            || e.payload.get("account") != statement.get("account")
            || declarations.remove(row.str_field("id").ok()?) != Some(row)
            || row.str_field("kind") != Ok("TRADE_FEE")
            || row.str_field("strategy").ok()? != order.strategy.as_str()
            || row.str_field("instrument").ok()? != order.instrument.as_str()
            || row.str_field("venue_order_id").ok()? != fill.venue_order_id
            || row.str_field("asset").ok()? != image.config().quote.as_str()
            || fill.fee_asset != image.config().quote || !fill.fee.is_positive()
            || row.int_field("at_ns").ok()? != fill.at_ns
            || Cash::parse(row.str_field("amount").ok()?).ok()?.checked_neg().ok()? != fill.fee
            || !seen.insert(trade)
            || !events.iter().any(|event| event.event_type == DomainEventType::FillApplied
                && event.order_ref == Some(order.id)
                && event.payload.get("report").is_some_and(|r| r.str_field("native_trade_id") == Ok(trade)))
        {
            return None;
        }
        pins.push(Json::str(e.event_id.hex()));
    }
    declarations.is_empty().then_some(Json::array(pins))
}

// Recreate the exact order at the selected cut from its immutable fill
// prefix. Each subsequent native execution must consume the next posted
// fill on that order, including when another strategy settles in between.
struct Progress<'a> {
    order: OrderEntry,
    pending: &'a [Json],
    filled: Cash,
    reserved: Cash,
}

impl<'a> Progress<'a> {
    fn at_cut(active: &Json, cut: &Json, proof: &'a Json) -> Option<Self> {
        let id = active.str_field("order_ref").ok()?;
        let compact = cut.get("orders")?.get(id)?;
        let fills = proof.get("posted_fills")?.get(id)?.as_array()?;
        let count = compact.uint_field::<usize>("fills").ok()?;
        let (prior, pending) = fills.split_at_checked(count)?;
        let state = compact.clone().set("fills", Json::array(prior.to_vec()));
        if active.str_field("order_digest").ok()? != Digest::of_json(&state).hex() {
            return None;
        }
        let order = OrderEntry::from_state_json(&state).ok()?;
        if order.id.hex() != id || order.strategy.as_str() != active.str_field("strategy").ok()?
            || order.client_order_id.as_str() != active.str_field("client_order_id").ok()?
            || order.venue_order_id.as_deref()? != active.str_field("venue_order_id").ok()?
            || order.auth_generation != proof.uint_field::<u64>("auth_generation").ok()?
            || order.state.is_terminal() || !order.released.is_zero() || !order.reserved_cash.is_positive()
        {
            return None;
        }
        Some(Self { filled: order.filled_qty, reserved: order.reserved_cash, order, pending })
    }

    fn apply(&mut self, row: &Json, terminal: bool) -> Option<()> {
        let report = VenueReport::from_json(row.get("report")?).ok()?;
        if row.str_field("strategy").ok()? != self.order.strategy.as_str()
            || report.client_order_id != self.order.client_order_id.as_str()
            || self.order.venue_order_id.as_ref() != Some(&report.venue_order_id)
            || report.venue != self.order.venue || report.instrument != self.order.instrument
        {
            return None;
        }
        if terminal {
            if !self.pending.is_empty()
                || Cash::parse(row.str_field("filled_qty").ok()?).ok()? != self.filled
                || Cash::parse(row.str_field("released").ok()?).ok()? != self.reserved
            {
                return None;
            }
            let complete = match (row.str_field("state").ok()?, report.kind) {
                ("FILLED", VenueReportKind::Filled | VenueReportKind::PartiallyFilled) =>
                    self.filled == self.order.qty,
                ("CANCELED", VenueReportKind::Canceled) | ("EXPIRED", VenueReportKind::Expired) =>
                    self.filled < self.order.qty && self.filled == Cash::from(report.qty)
                        && report.native_trade_id.is_none() && report.gross_quote.is_none() && report.fee.is_zero(),
                _ => false,
            };
            return complete.then_some(());
        }
        let (entry, rest) = self.pending.split_first()?;
        let fill = myrmeon_core::oms::FillRecord::from_state_json(entry).ok()?;
        let key = myrmeon_core::ids::NativeFillKey {
            venue: report.venue.clone(), account: report.account.clone(), instrument: report.instrument.clone(),
            native_trade_id: report.native_trade_id.clone()?,
        };
        if row.str_field("fill_id").ok()? != key.digest().hex()
            || fill.source_report_digest != report.report_digest()
            || fill.native_trade_id != key.native_trade_id || fill.venue_order_id != report.venue_order_id
            || fill.gross_quote != report.gross_quote || fill.fee != report.fee
            || fill.qty != Cash::from(report.qty) || fill.price != report.price
            || fill.fee_asset != report.fee_asset || fill.at_ns != report.time.ticks_ns
            || !fill.qty.is_positive() || !fill.gross_quote?.is_positive() || fill.fee.is_negative()
        {
            return None;
        }
        self.filled = self.filled.checked_add(fill.qty).ok()?;
        let fee = if report.provenance == EconomicCore::SPLIT_BUY_GROSS {
            let amount = Cash::parse(row.str_field("first_fee").ok()?).ok()?;
            if !amount.is_positive() || !fill.fee.is_zero() || report.kind != VenueReportKind::Filled {
                return None;
            }
            amount
        } else {
            if row.get("first_fee").is_some() || row.get("first_fee_event").is_some() { return None; }
            fill.fee
        };
        self.reserved = self.reserved.checked_sub(fill.gross_quote?.checked_add(fee).ok()?).ok()?;
        self.pending = rest;
        (!self.reserved.is_negative() && self.filled <= self.order.qty).then_some(())
    }
}

pub(crate) fn matches(paused: &Json, proof: &Json, ledger: &str) -> bool {
    selected(paused, proof, ledger).is_some()
}

fn selected(paused: &Json, proof: &Json, ledger: &str) -> Option<()> {
    let target = paused.str_field("strategy_id").ok()?;
    let active = paused.get("pending_order")?;
    let epoch = paused.uint_field::<u64>("service_epoch").ok()?;
    let prefix = paused.uint_field::<u64>("durable_prefix").ok()?;
    if proof.str_field("schema").ok()? != SCHEMA || target.is_empty()
        || proof.str_field("settled_ledger_digest").ok()? != ledger
        || proof.uint_field::<u64>("service_epoch").ok()? != epoch
        || proof.uint_field::<u64>("settlement_epoch").ok()? != epoch.checked_add(1)?
        || proof.uint_field::<u64>("auth_generation").ok()? != paused.uint_field::<u64>("expected_auth_generation").ok()?
    {
        return None;
    }
    for key in ["prior_head", "service_head"] {
        Digest::parse_hex(proof.str_field(key).ok()?).ok()?;
    }
    let digest = Digest::of_json(active).hex();
    let mut cuts = proof.get("cuts")?.as_array()?.iter().filter(|cut| {
        cut.str_field("strategy_id") == Ok(target)
            && cut.uint_field::<u64>("durable_prefix") == Ok(prefix)
    });
    let cut = cuts.next()?;
    if cuts.next().is_some() || cut.str_field("pending_digest").ok()? != digest
        || ["durable_digest", "ledger_digest", "economic_revision"].iter()
            .any(|k| paused.get(k).is_none() || paused.get(k) != cut.get(k))
    {
        return None;
    }
    let mut remaining = BTreeMap::new();
    let orders = match paused.str_field("schema").ok()? {
        "myrmeon-paper-pause/3" if active.get("schema").is_none() => std::slice::from_ref(active),
        "myrmeon-paper-pause/4" if active.str_field("schema") == Ok(BATCH) => {
            let rows = active.get("orders")?.as_array()?;
            if !valid_batch(rows.len()) { return None; }
            rows.as_slice()
        }
        _ => return None,
    };
    for row in orders {
        if row.str_field("strategy").ok()? != target
            || remaining.insert(row.str_field("order_ref").ok()?, Progress::at_cut(row, cut, proof)?).is_some()
        {
            return None;
        }
    }
    for other in siblings(active)? {
        let owner = other.str_field("strategy").ok()?;
        if owner == target || owner.is_empty()
            || remaining.insert(other.str_field("order_ref").ok()?, Progress::at_cut(other, cut, proof)?).is_some()
        {
            return None;
        }
    }
    if remaining.len() != cut.get("orders")?.as_object()?.len() { return None; }
    let rows = proof.get("executions")?;
    if proof.str_field("execution_digest").ok()? != Digest::of_json(rows).hex() {
        return None;
    }
    let mut fills = BTreeSet::new();
    let mut events = BTreeSet::new();
    let mut last = 0;
    let mut charges = BTreeSet::new();
    if let Some(ids) = proof.get("first_fees") {
        for id in ids.as_array()? {
            if !charges.insert(Digest::parse_hex(id.as_str()?).ok()?) { return None; }
        }
    }
    let mut started = false;
    for row in rows.as_array()? {
        let seq = row.uint_field::<u64>("sequence").ok()?;
        if seq <= last || !events.insert(Digest::parse_hex(row.str_field("event").ok()?).ok()?) {
            return None;
        }
        last = seq;
        let id = row.str_field("order_ref").ok()?;
        let terminal = match (row.get("fill_id"), row.get("terminal")) {
            (Some(key), None) if fills.insert(Digest::parse_hex(key.as_str()?).ok()?) => false,
            (None, Some(Json::Bool(true))) => true,
            _ => return None,
        };
        if let Some(event) = row.get("first_fee_event") {
            if terminal || !charges.remove(&Digest::parse_hex(event.as_str()?).ok()?) { return None; }
        } else if row.get("first_fee").is_some() {
            return None;
        }
        if seq <= prefix { continue; }
        if !started && seq != prefix.checked_add(1)? { return None; }
        started = true;
        remaining.get_mut(id)?.apply(row, terminal)?;
        if terminal { remaining.remove(id); }
    }
    (started && remaining.is_empty() && charges.is_empty()).then_some(())
}
