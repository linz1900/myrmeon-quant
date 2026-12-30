//! Controlled partial-fill fixtures only. Recreate the original Journal rows
//! in a disposable Core. No callback, approval or writer is installed here.
use super::*;
use myrmeon_core::event::VenueReport;

#[path = "paper_settlement_fee.rs"]
pub(in crate::recovery) mod fee;

#[path = "paper_settlement_first.rs"]
mod first;

pub(crate) const SCHEMA: &str = "myrmeon-paper-settlement/3";
pub(crate) const FEE_SCHEMA: &str = "myrmeon-paper-settlement/4";

pub(crate) const SIBLING_SCHEMA: &str = "myrmeon-paper-settlement/5";
pub(crate) const FIRST_SCHEMA: &str = "myrmeon-paper-settlement/6";

const FIRST_MARKER: &str = "fixture-first-fee";

// An unreadable path or broken link is a failed opt-in, never a request to
// fall back to the statement that confirms an already debited fee.
pub(crate) fn first_marker() -> bool {
    !matches!(std::fs::symlink_metadata(FIRST_MARKER),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound)
}

pub(crate) fn first_fee() -> bool {
    cfg!(feature = "paper-fee-fixtures")
        && interleaved()
        && std::fs::symlink_metadata(FIRST_MARKER)
            .is_ok_and(|file| file.is_file() && file.len() == 0)
        && std::fs::read(FIRST_MARKER).is_ok_and(|body| body.is_empty())
}

pub(crate) fn sibling_marker() -> bool {
    Path::new("fixture-sibling-pending")
        .try_exists()
        .unwrap_or(true)
}

pub(crate) fn interleaved() -> bool {
    let path = Path::new("fixture-sibling-pending");
    enabled()
        && fee_marker()
        && path.is_file()
        && std::fs::read(path).is_ok_and(|value| value.as_slice() == b"between")
}

pub(crate) fn selected_schema() -> Option<&'static str> {
    if first_marker() {
        first_fee().then_some(FIRST_SCHEMA)
    } else if sibling_marker() {
        interleaved().then_some(SIBLING_SCHEMA)
    } else if enabled() {
        Some(if fee_marker() { FEE_SCHEMA } else { SCHEMA })
    } else {
        None
    }
}

// Keep the other owner's single IOC separate from the target's decision.
// Match by receipt ownership, never by native order or delivery order.
pub(super) fn pending_interleaved(
    core: &EconomicCore,
    target: &StrategyId,
    batch: bool,
) -> Option<Json> {
    if !batch
        || !matches!(selected_schema(), Some(SIBLING_SCHEMA | FIRST_SCHEMA))
        || target.as_str() != "example-paper"
        || core.config().fee_bps.raw() != 10
        || core.config().descriptor.spot_fees != myrmeon_core::event::SpotFeePolicy::Quote
        || core.orders().count() != 3
    {
        return None;
    }
    let sibling = StrategyId::new("second-paper").ok()?;
    let mut decisions = core
        .accepted_receipts()
        .filter(|r| !r.order_refs.is_empty());
    let first = decisions.next()?;
    let next = decisions.next()?;
    if decisions.next().is_some() {
        return None;
    }
    let (single, pair) = match (first.order_refs.as_slice(), next.order_refs.as_slice()) {
        ([s], [a, b]) | ([a, b], [s]) => (s, [a, b]),
        _ => return None,
    };
    let mut venues = BTreeSet::new();
    let mut rows = Vec::new();
    for (approved, owner, qty) in [
        (single, &sibling, "1"),
        (pair[0], target, "0.4"),
        (pair[1], target, "0.6"),
    ] {
        let entry = core.order(&approved.logical_order_id)?;
        if entry.qty != Cash::parse(qty).ok()?
            || entry.price != Price::parse("101").ok()?
            || entry.instrument != core.config().descriptor.instrument
            || !core.order_obligation_open(entry)
            || !venues.insert(entry.venue_order_id.as_deref()?)
        {
            return None;
        }
        rows.push(pending_row(core, owner, entry)?);
    }
    Some(
        Json::object()
            .set("schema", Json::str(BATCH))
            .set("sibling_order", rows.remove(0))
            .set("orders", Json::array(rows)),
    )
}

pub(crate) fn fee_marker() -> bool {
    Path::new("fixture-fee-confirmation").is_file()
}

pub(crate) fn enabled() -> bool {
    Path::new("fixture-partial").is_file()
}

pub(in crate::recovery) fn witness(
    opening: &EconomicCore,
    epochs: &[DurableEpoch],
) -> Option<Json> {
    let schema = selected_schema()?;
    let charged = schema != SCHEMA;
    let mixed = matches!(schema, SIBLING_SCHEMA | FIRST_SCHEMA);
    let proof = prove(opening, epochs, schema)?;
    // Exercise the same proof builder on disposable copies of the actual
    // replay. Do this before the parent has any closure file to present.
    if proof.str_field("schema").ok()? != schema {
        return None;
    }
    let extra = if mixed { &SIBLING_MUTATIONS[..] } else { &[] };
    for case in MUTATIONS.into_iter().chain(extra.iter().copied()) {
        let mut copy = epochs.to_vec();
        let third = if mixed { 3 } else { 1 };
        let start = copy[0].events.len() - (third + 4);
        let tail = &mut copy[0].events[start..];
        match case {
            "trade-swap" => {
                let earlier = tail[0].clone();
                let later = tail[third].clone();
                replace_trade(&mut tail[0], &later);
                replace_trade(&mut tail[third], &earlier);
                mirror_terminal(&mut tail[third..]);
            }
            "trade-repeat" => {
                let earlier = tail[0].clone();
                replace_trade(&mut tail[third], &earlier);
                mirror_terminal(&mut tail[third..]);
            }
            "other-order" => tail[third].order_ref = tail[third + 2].order_ref,
            "other-owner" => {
                tail[0].strategy_instance = Some(StrategyId::new("second-paper").ok()?)
            }
            "wrong-principal" => {
                let report = tail[0]
                    .payload
                    .get("report")?
                    .clone()
                    .set("gross_quote", Json::str("20.3"));
                tail[0].payload = tail[0].payload.clone().set("report", report);
            }
            "short-terminal" => {
                let last = tail.last_mut()?;
                last.payload = last.payload.clone().set("filled_qty", Json::str("0.5"));
            }
            "sibling-owner" => tail[1].strategy_instance = tail[0].strategy_instance.clone(),
            "sibling-order" => tail[1].order_ref = tail[0].order_ref,
            "sibling-trade" => {
                let other = tail[0].clone();
                replace_trade(&mut tail[1], &other);
                mirror_terminal(&mut tail[1..]);
            }
            "sibling-fee" => {
                let report = tail[1]
                    .payload
                    .get("report")?
                    .clone()
                    .set("fee", Json::str("0"));
                tail[1].payload = tail[1].payload.clone().set("report", report);
                mirror_terminal(&mut tail[1..]);
            }
            "sibling-terminal" => tail[2].order_ref = tail[0].order_ref,
            "sibling-after-terminal" => {
                // Keep t2 and both outer anchors. Move the intact sibling
                // pair behind t3 while retaining the destination clocks,
                // positions and revisions. Both pairs are fill + terminal.
                let positions = tail[1..5].to_vec();
                tail[1..5].rotate_left(2);
                for (row, slot) in tail[1..5].iter_mut().zip(positions) {
                    row.sequence = slot.sequence;
                    row.logical_time = slot.logical_time;
                    row.mono_time = slot.mono_time;
                    row.financial_revision = slot.financial_revision;
                }
            }
            "sibling-displaced" => {
                // Keep all absolute positions intact while moving the complete
                // sibling pair ahead of the first target trade.
                let first = tail[0].sequence;
                tail[..3].rotate_left(1);
                for (index, row) in tail[..3].iter_mut().enumerate() {
                    row.sequence = first + index as u64;
                }
            }
            _ => unreachable!(),
        }
        for row in tail.iter_mut() {
            row.payload_digest = Digest::of_json(&row.payload);
            row.event_id = row.compute_event_id();
        }
        let head = tail.last()?.event_id;
        copy[0].durable_digest = head;
        assert_ne!(copy, epochs, "unchanged partial fixture {case}");
        assert!(
            prove(opening, &copy, schema).is_none(),
            "accepted partial fixture {case}"
        );
    }
    if charged {
        fee::challenge_history(opening, epochs, schema)?;
    }
    Some(proof)
}

pub(in crate::recovery) const MUTATIONS: [&str; 6] = [
    "trade-swap",
    "trade-repeat",
    "other-order",
    "other-owner",
    "wrong-principal",
    "short-terminal",
];

pub(in crate::recovery) const SIBLING_MUTATIONS: [&str; 7] = [
    "sibling-owner",
    "sibling-order",
    "sibling-trade",
    "sibling-fee",
    "sibling-terminal",
    "sibling-displaced",
    "sibling-after-terminal",
];

fn replace_trade(row: &mut DomainEvent, source: &DomainEvent) {
    let native = source.payload.get("native_trade_id").unwrap();
    let report = row
        .payload
        .get("report")
        .unwrap()
        .clone()
        .set("native_trade_id", native.clone());
    row.fill_ref = source.fill_ref;
    row.payload = row
        .payload
        .clone()
        .set("native_trade_id", native.clone())
        .set("fill_ref", source.payload.get("fill_ref").unwrap().clone())
        .set("report", report);
}

fn mirror_terminal(rows: &mut [DomainEvent]) {
    rows[1].payload = rows[1]
        .payload
        .clone()
        .set("report", rows[0].payload.get("report").unwrap().clone());
    if rows[1].fill_ref.is_some() {
        rows[1].fill_ref = rows[0].fill_ref;
    }
}

// Validate the exact pause and seven-row tail before the first debit.
// This check alone produces no settlement witness or resumption authority.
pub(in crate::recovery) fn verify_first_prefix(
    opening: &EconomicCore,
    epochs: &[DurableEpoch],
) -> bool {
    let [one] = epochs else { return false };
    rebuild(opening, one, FIRST_SCHEMA).is_some()
}

fn rebuild(
    opening: &EconomicCore,
    first: &DurableEpoch,
    schema: &str,
) -> Option<(EconomicCore, Json)> {
    let charged = schema != SCHEMA;
    let mixed = matches!(schema, SIBLING_SCHEMA | FIRST_SCHEMA);
    if selected_schema()? != schema {
        return None;
    }
    let count = if mixed { 7 } else { 5 };
    let (prefix, rows) = first
        .events
        .split_at_checked(first.events.len().checked_sub(count)?)?;
    let anchor = prefix.last()?;
    let target = rows[0].strategy_instance.as_ref()?;
    if opening.seq() != 0
        || opening.config().descriptor.mode != Mode::Paper
        || first.epoch != 1
        || first.durable_prefix != first.events.len() as u64
        || first.durable_digest != rows.last()?.event_id
        || prefix
            .iter()
            .enumerate()
            .any(|(i, e)| e.stream_epoch != 1 || e.sequence != (i + 1) as u64)
        || prefix.iter().any(|e| {
            (mixed || e.strategy_instance.as_ref() == Some(target))
                && e.event_type == DomainEventType::FillApplied
        })
    {
        return None;
    }
    let mut image = opening.clone().replay_owned_batch(prefix).ok()?;
    let original = pending(&image, target, true)?;
    let [a, b] = original.get("orders")?.as_array()?.as_slice() else {
        return None;
    };
    let before = ledger(&image);
    let revision = image.financial_revision();
    let mut previous = anchor;
    // These are actual Journal positions. Regenerate each trade in sequence,
    // including the unrelated sibling before completing the target's IOC.
    let sibling = StrategyId::new("second-paper").ok()?;
    let mut schedule = vec![(2, a, target, &rows[..1])];
    if mixed {
        schedule.push((1, original.get("sibling_order")?, &sibling, &rows[1..3]));
    }
    let third = count - 4;
    schedule.push((3, a, target, &rows[third..third + 2]));
    schedule.push((4, b, target, &rows[third + 2..]));
    for (trade, order, owner, group) in schedule {
        let (total, qty, gross, fee) = match trade {
            1 => ("1", "1", "101", "0.101"),
            2 | 3 => ("0.4", "0.2", "20.2", "0.0202"),
            4 => ("0.6", "0.6", "60.6", "0.0606"),
            _ => unreachable!(),
        };
        let id = group[0].order_ref?;
        let entry = image.order(&id)?;
        if order.str_field("order_ref").ok()? != id.hex()
            || entry.qty != Cash::parse(total).ok()?
            || entry.price != Price::parse("101").ok()?
            || entry.instrument != image.config().descriptor.instrument
        {
            return None;
        }
        // The simulator issues one timestamp for an IOC, from ACK through
        // its last trade. Delivery can be held well past that timestamp.
        let mut acks = prefix.iter().filter(|e| {
            e.event_type == DomainEventType::OrderAcknowledged && e.order_ref == Some(id)
        });
        let ack = acks.next()?;
        let mut report = VenueReport::from_json(ack.payload.get("report")?).ok()?;
        if acks.next().is_some()
            || ack.strategy_instance.as_ref() != Some(owner)
            || ack.attempt_ref != entry.attempt_id
            || ack.fill_ref.is_some()
            || ack.auth_generation != entry.auth_generation
            || report.kind != VenueReportKind::Accepted
            || report.provenance != "sim-venue"
            || report.client_order_id != entry.client_order_id.as_str()
            || report.venue_order_id != order.str_field("venue_order_id").ok()?
            || report.account != image.config().descriptor.account
            || report.venue != entry.venue
            || report.instrument != entry.instrument
            || report.price != entry.price
            || report.qty != Qty::ZERO
            || !report.fee.is_zero()
            || report.fee_asset.as_str() != "USDT"
            || report.native_trade_id.is_some()
            || report.gross_quote.is_some()
            || report.claim_position.is_some()
            || report.time.timeline_id != *image.timeline()
            || report.time.ticks_ns <= 0
            || report.time.ticks_ns > ack.logical_time.ticks_ns
        {
            return None;
        }
        let fill = &group[0];
        if fill.logical_time.timeline_id != *image.timeline()
            || fill.logical_time.ticks_ns < previous.logical_time.ticks_ns
            || fill.logical_time.ticks_ns < report.time.ticks_ns
            || fill.mono_time.checked_diff(&previous.mono_time).ok()? < 0
        {
            return None;
        }
        report.native_trade_id = Some(format!("{}t{trade}", report.venue.as_str()));
        report.kind = if trade == 2 {
            VenueReportKind::PartiallyFilled
        } else {
            VenueReportKind::Filled
        };
        report.qty = Qty::parse(qty).ok()?;
        report.gross_quote = Some(Cash::parse(gross).ok()?);
        if schema == FIRST_SCHEMA && trade == 3 {
            // Preserve the zero-fee native report and the separate hold.
            #[cfg(feature = "paper-fee-fixtures")]
            {
                let hold = image
                    .apply_paper_buy_awaiting_fee(&report, &fill.logical_time, &fill.mono_time)
                    .ok()?;
                if fill.payload.get("pending_quote_fee_v1") != Some(&hold) {
                    return None;
                }
            }
            #[cfg(not(feature = "paper-fee-fixtures"))]
            return None;
        } else {
            if charged {
                report.fee = Cash::parse(fee).ok()?;
            }
            image
                .apply_report(&report, &fill.logical_time, &fill.mono_time)
                .ok()?;
        }
        // Include attempt, order and fill IDs, strategy, clocks, auth,
        // revision, payload and terminal. Only t2 has no terminal yet.
        if image.drain_events().as_slice() != group {
            return None;
        }
        let updated = image.order(&id)?;
        if updated.fills.len() != if trade == 3 { 2 } else { 1 }
            || updated.fills.last()?.at_ns != report.time.ticks_ns
            || (trade == 2
                && (updated.state != OrderState::PartiallyFilled
                    || !image.order_obligation_open(updated)))
            || (trade != 2
                && (updated.state != OrderState::Filled
                    || updated.filled_qty != updated.qty
                    || updated.terminal_cumulative_qty != Some(updated.qty)))
        {
            return None;
        }
        previous = fill;
    }
    let event = |index: usize| Json::str(rows[index].event_id.hex());
    let executions = vec![
        Json::object()
            .set("order_ref", a.get("order_ref")?.clone())
            .set("fill_events", Json::array(vec![event(0), event(third)]))
            .set("terminal_event", event(third + 1)),
        Json::object()
            .set("order_ref", b.get("order_ref")?.clone())
            .set("fill_events", Json::array(vec![event(third + 2)]))
            .set("terminal_event", event(third + 3)),
    ];
    let mut proof = Json::object()
        .set("schema", Json::str(schema))
        .set("executions", Json::array(executions))
        .set("durable_prefix", Json::int(anchor.sequence as i64))
        .set("durable_digest", Json::str(anchor.event_id.hex()))
        .set("economic_revision", Json::int(revision as i64))
        .set("ledger_digest", Json::str(before));
    if mixed {
        proof = proof.set(
            "sibling_execution",
            Json::object()
                .set(
                    "order_ref",
                    original.get("sibling_order")?.get("order_ref")?.clone(),
                )
                .set("fill_event", event(1))
                .set("terminal_event", event(2)),
        );
    }
    if schema == FIRST_SCHEMA {
        first::fact(&image, first, true)?;
        let replay = opening.clone().replay_owned_batch(&first.events).ok()?;
        if image.semantic_digest() != replay.semantic_digest() {
            return None;
        }
        proof = proof.set("pending_ledger_digest", Json::str(ledger(&image)));
    } else if image
        .orders()
        .any(|(_, order)| image.order_obligation_open(order))
        || image.has_unresolved_settlement()
    {
        return None;
    }
    Some((image, proof.set("pending_order", original)))
}

fn prove(opening: &EconomicCore, epochs: &[DurableEpoch], schema: &str) -> Option<Json> {
    let [first, second] = epochs else { return None };
    let charged = schema != SCHEMA;
    let account = match (charged, second.events.as_slice()) {
        (true, [_, account]) | (false, [account]) => account,
        _ => return None,
    };
    if second.epoch != 2
        || second.durable_prefix != account.sequence
        || second.durable_digest != account.event_id
        || account.logical_time.ticks_ns < first.events.last()?.logical_time.ticks_ns
    {
        return None;
    }
    let (mut image, mut proof) = rebuild(opening, first, schema)?;
    let statement = account.payload.get("witness")?;
    if schema == FIRST_SCHEMA {
        let fact = first::fact(&image, first, true)?;
        if !first::statement_matches(&image, statement, &fact, 0) {
            return None;
        }
        first::reconcile(&mut image, statement, &fact, 2, &second.events)?;
    } else {
        let last_fill = image
            .orders()
            .flat_map(|(_, order)| &order.fills)
            .map(|f| f.at_ns)
            .max()?;
        if charged {
            if second.events[0].payload.str_field("disposition") != Ok("ACCOUNT_SETTLEMENT")
                || account.payload.str_field("disposition") != Ok("ACCOUNT_DIFFERENCES")
                || !fee::statement_matches(&image, statement, 0)
            {
                return None;
            }
        } else if !clean_account(image.clone(), account, last_fill) {
            return None;
        }
        let settled = ledger(&image);
        image.set_stream_epoch(2);
        let issues = image
            .reconcile_account_witness(statement, &account.logical_time, &account.mono_time)
            .ok()?;
        if !issues.is_empty() || image.drain_events() != second.events || ledger(&image) != settled
        {
            return None;
        }
    }
    if charged {
        proof = proof.set("fee_event", Json::str(second.events[0].event_id.hex()));
    }
    Some(
        proof
            .set("settled_ledger_digest", Json::str(ledger(&image)))
            .set("prior_head", Json::str(account.event_id.hex())),
    )
}
