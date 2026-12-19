use super::*;
use myrmeon_core::event::VenueReport;
use myrmeon_core::core::EconomicCore;
use myrmeon_core::simulation::VenueTrade;
use myrmeon_core::time::AuthorityClockHandle;

/// A single unbounded scan would let one malformed or stuck venue response pin
/// startup indefinitely. Every round must either complete or make progress;
/// legitimate paginated history is far below this ceiling.
const MAX_RECOVERY_POLL_ROUNDS: usize = 100_000;
/// Spot order lists poll one child per round. Allow a full small list to be
/// visited before deciding that an unfilled child is genuinely still open.
const MAX_IDLE_POLL_ROUNDS: usize = 8;

/// Keep identity-based deduplication independent of FIFO order. Binance trade
/// numbers are scoped to a symbol and SOR allocation IDs have their own sequence.
fn ordered_trades(rows: impl Iterator<Item = VenueTrade>) -> Vec<VenueTrade> {
    let mut trades: Vec<_> = rows.collect();
    trades.sort_by(|a, b| {
        a.instrument.cmp(&b.instrument)
            .then_with(|| a.at_ns.cmp(&b.at_ns))
            .then_with(|| {
                fn sequence(id: &str) -> (bool, usize, &str) {
                    let digits = id.strip_prefix("sor:").unwrap_or(id);
                    (digits != id, digits.len(), digits)
                }
                sequence(&a.native_trade_id).cmp(&sequence(&b.native_trade_id))
            })
    });
    trades
}

/// Collect read-only venue evidence after durable replay and before the one
/// recovery reconciliation. It never sends an order or cancel, never touches
/// the live scheduler and never invents missing coverage.
pub(crate) fn collect_recovery_evidence(
    service: &ServiceConfig,
    native: &NativeConfig,
    core: &EconomicCore,
    clock: &AuthorityClockHandle,
) -> Result<crate::recovery::NativeRecoveryEvidence> {
    // Reuse the exact credential, TLS, Scope, identity-confirmation and signed
    // query path of the writer, but not its rule reads or scheduler.
    let client = BinanceTransport::connect(
        service,
        native,
        Arc::new(|_| true),
        true,
        false,
    )?;
    let mut trades = BTreeMap::<(InstrumentId, String), VenueTrade>::new();
    let mut terminals = Vec::new();
    let mut close_activations = Vec::new();
    let mut terminal_ids = BTreeSet::new();
    for (_, order) in core
        .orders()
        .filter(|(_, order)| order.is_open() || !order.terminal_fills_complete())
    {
        let (order_trades, terminal, activation) = recovery_order_evidence(&client, order)?;
        close_activations.extend(activation);
        for trade in order_trades {
            let instrument = trade
                .instrument
                .clone()
                .ok_or_else(|| invalid("Binance recovery trade lacks an instrument"))?;
            let key = (instrument, trade.native_trade_id.clone());
            if let Some(previous) = trades.get(&key) {
                if previous != &trade {
                    return Err(invalid("conflicting Binance recovery trades"));
                }
            } else {
                trades.insert(key, trade);
            }
        }
        if let Some(witness) = terminal {
            if !terminal_ids.insert(witness.report.client_order_id.clone()) {
                return Err(invalid("duplicate Binance recovery terminal witness"));
            }
            terminals.push(witness);
        }
    }
    let latest_evidence_ns = trades
        .values()
        .map(|trade| trade.at_ns)
        .chain(
            terminals
                .iter()
                .map(|witness| witness.report.time.ticks_ns),
        )
        .max()
        .unwrap_or(0);
    let account = if service.mode == myrmeon_core::ids::Mode::LiveControlled {
        super::watch::controlled_recovery_account_witness(
            &client,
            service,
            core,
            clock,
            latest_evidence_ns,
        )?
    } else {
        // Real LIVE balances/positions are only a point-in-time observation:
        // they cannot prove complete history from ns=0 or enumerate every
        // settlement, and the exchange aggregate margin is not Core's booked
        // per-position entry-basis margin. Returning no witness keeps recovery
        // blocked instead of fabricating `coverage.complete=true`.
        None
    };
    Ok(crate::recovery::NativeRecoveryEvidence {
        trades: ordered_trades(trades.into_values()),
        terminals,
        close_activations,
        account,
    })
}

pub(super) fn recovery_order_evidence(
    client: &Client,
    order: &myrmeon_core::oms::OrderEntry,
) -> Result<(Vec<VenueTrade>, Option<crate::venue::VenueTerminalWitness>, Option<VenueReport>)> {
    // Same defaulting as resume_observations: legacy/native-IOC orders without
    // an explicit native_order are the LIMIT/IOC terms the Core approved for
    // them. A real terms mismatch is still rejected by Tracker's order checks.
    let terms = OrderTerms::new(order.product, order.side, order.reduce_only, order.native_order.clone())?;
    let is_list = terms.list_kind().is_some();
    let mut tracked = Tracker::new(NativeOrder {
        client: order.client_order_id.clone(),
        instrument: order.instrument.clone(),
        side: order.side,
        price: order.price,
        qty: myrmeon_core::ledger::cash_to_qty(order.qty)?,
        reduce_only: order.reduce_only,
        terms,
    });
    if let Some(id) = &order.venue_order_id {
        tracked.restore_identity(id)?;
    }
    let scope = &client.scope;
    let mut reports = Vec::new();
    let mut idle = 0usize;
    let mut complete = false;
    for _ in 0..MAX_RECOVERY_POLL_ROUNDS {
        if tracked.complete() {
            complete = true;
            break;
        }
        let before = reports.len();
        client.poll(&mut tracked, &mut reports)?;
        tracked.flush_confirmed_reports(scope, &mut reports);
        if tracked.complete() {
            complete = true;
            break;
        }
        if !tracked.needs_trade_page() && !is_list {
            return Err(invalid("Binance recovery order is not terminal"));
        }
        if reports.len() == before {
            idle = idle.checked_add(1).ok_or(EconError::Overflow("Binance recovery poll rounds"))?;
            if idle >= MAX_IDLE_POLL_ROUNDS {
                return Err(invalid("Binance recovery history made no progress"));
            }
        } else {
            idle = 0;
        }
    }
    if !complete {
        return Err(invalid("Binance recovery history exceeds the poll bound"));
    }
    let witness = tracked
        .terminal_witness(scope, &reports)?
        .ok_or_else(|| invalid("Binance recovery order completed without a terminal state"))?;
    let mut order_trades = BTreeMap::<String, VenueTrade>::new();
    for report in &reports {
        if !matches!(report.kind, Kind::PartiallyFilled | Kind::Filled) {
            continue;
        }
        let native_trade_id = report
            .native_trade_id
            .clone()
            .ok_or_else(|| invalid("Binance recovery fill lacks a native trade id"))?;
        let trade = VenueTrade {
            gross_quote: report.gross_quote,
            instrument: Some(report.instrument.clone()),
            fee_asset: Some(report.fee_asset.clone()),
            venue_order_id: report.venue_order_id.clone(),
            client_order_id: report.client_order_id.clone(),
            native_trade_id: native_trade_id.clone(),
            side: order.side,
            qty: report.qty,
            price: report.price,
            fee: report.fee,
            at_ns: report.time.ticks_ns,
        };
        if let Some(previous) = order_trades.get(&native_trade_id) {
            // A FULL order reply carries the order transaction time, then the
            // signed trade page re-emits the same trade with its native time and
            // (for Spot) gross quote. Keep that later, richer evidence; all
            // economic fields must still be identical.
            if previous.qty != trade.qty
                || previous.price != trade.price
                || previous.fee != trade.fee
                || previous.fee_asset != trade.fee_asset
                || previous.venue_order_id != trade.venue_order_id
                || previous.client_order_id != trade.client_order_id
                || previous.side != trade.side
            {
                return Err(invalid("conflicting Binance recovery fills"));
            }
        }
        order_trades.insert(native_trade_id, trade);
    }
    let order_trades = ordered_trades(order_trades.into_values());
    let mut cumulative = Qty::ZERO;
    for trade in &order_trades {
        cumulative = cumulative.checked_add(trade.qty)?;
    }
    if cumulative != witness.cumulative_qty {
        return Err(invalid("Binance recovery fills do not match the terminal cumulative"));
    }
    if order_trades.is_empty() && !witness.cumulative_qty.is_zero() {
        return Err(invalid("Binance recovery history is missing executed fills"));
    }
    // A trigger is distinct from both the parent ACK and the cumulative
    // terminal quantity. Preserve only the verified signed child's origQty.
    let activation = reports.iter().find(|r| r.kind == Kind::Accepted
        && r.provenance == "binance:close-child").cloned();
    if let Some(child) = &activation {
        if order.close_authority_ref.as_deref().is_none_or(|id| id.trim().is_empty())
            || child.venue_order_id != witness.report.venue_order_id
            || child.client_order_id != witness.report.client_order_id
            || !child.qty.is_positive() || child.qty < cumulative
            || order.close_activation_qty.is_some_and(|qty| qty != Cash::from(child.qty)) {
            return Err(invalid("unverified or conflicting Binance close activation"));
        }
    } else if order.close_authority_ref.is_some() && !cumulative.is_zero() {
        return Err(invalid("missing Binance close activation"));
    }
    Ok((order_trades, Some(witness), activation))
}
