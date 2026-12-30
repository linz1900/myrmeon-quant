//! Reconcile a managed simulation with its independent, unaltered tape.
//! This projection is in memory only. A discrepancy rejects the whole cut.
use super::*;

pub(super) fn invalid() -> EconError {
    EconError::Conflict { what: "incomplete managed PAPER split fee history" }
}

pub(super) fn project(
    core: &EconomicCore,
    trades: &mut [VenueTrade],
    terminals: &mut [VenueTerminalWitness],
    wallet: &Json,
    logical: &LogicalTime,
    mono: &MonoTime,
) -> Result<()> {
    let mut expected = BTreeMap::new();
    let mut clients = BTreeMap::new();
    for native in core.split_paper_terminals() {
        let trade = native.native_trade_id.clone().ok_or_else(invalid)?;
        if clients.insert(native.client_order_id.clone(), trade.clone()).is_some()
            || expected.insert(trade, native).is_some()
        {
            return Err(invalid());
        }
    }
    let mut matched = BTreeSet::new();
    for terminal in terminals.iter_mut() {
        let Some(id) = clients.get(&terminal.report.client_order_id) else { continue };
        let order = core.order_by_client_id(&terminal.report.client_order_id).ok_or_else(invalid)?;
        if expected.get(id) != Some(&terminal.report) || !matched.insert(id)
            || Cash::from(terminal.cumulative_qty) != order.qty
            || terminal.product != order.product
        {
            return Err(invalid());
        }
        terminal.report.fee = Cash::ZERO;
    }
    if matched.len() != expected.len() {
        return Err(invalid());
    }
    let mut seen = BTreeSet::new();
    for t in trades.iter_mut() {
        if !seen.insert(t.native_trade_id.clone()) {
            return Err(invalid());
        }
        let Some(native) = expected.remove(&t.native_trade_id) else { continue };
        if t.side != Side::Buy || t.claim_position.is_some()
            || t.client_order_id != native.client_order_id || t.venue_order_id != native.venue_order_id
            || t.instrument.as_ref() != Some(&native.instrument)
            || t.qty != native.qty || t.price != native.price || t.gross_quote != native.gross_quote
            || t.fee_asset.as_ref() != Some(&native.fee_asset) || t.fee != native.fee
            || t.at_ns != native.time.ticks_ns
        {
            return Err(invalid());
        }
        t.fee = Cash::ZERO;
    }
    if !expected.is_empty() {
        return Err(invalid());
    }
    // Verify even a sibling observed only in the tape. The pre-apply
    // terminal coverage diagnostic must remain unchanged on the real owner.
    let mut image = core.clone();
    let observed = ObservedVenueState { trades: trades.to_vec(), open_client_order_ids: vec![] };
    let report = image.reconcile_observed(&observed, logical, mono)?;
    for terminal in terminals.iter() {
        image.reconcile_terminal(terminal, logical, mono)?;
    }
    if !report.unresolved_fills.is_empty() || !report.unattributable_trades.is_empty()
        || !report.unknown_open_orders.is_empty()
        || image.orders().map(|(_, o)| o.fills.len()).sum::<usize>() != trades.len()
    {
        return Err(invalid());
    }
    // A matching count cannot stand in for exact coverage of the earlier
    // partial executions or a sibling charged in the same wallet.
    for trade in trades.iter() {
        let order = image.order_by_client_id(&trade.client_order_id).ok_or_else(invalid)?;
        let fill = order.has_fill(&trade.native_trade_id).ok_or_else(invalid)?;
        if order.side != trade.side || trade.instrument.as_ref() != Some(&order.instrument)
            || fill.venue_order_id != trade.venue_order_id || fill.claim_position != trade.claim_position
            || fill.gross_quote != trade.gross_quote || fill.qty != Cash::from(trade.qty)
            || fill.price != trade.price || fill.fee != trade.fee || fill.at_ns != trade.at_ns
            || trade.fee_asset.as_ref() != Some(&fill.fee_asset)
        {
            return Err(invalid());
        }
    }
    image.reconcile_split_paper_quotes(wallet, logical, mono)?;
    if !image.paper_terminal_coverage(terminals) {
        return Err(invalid());
    }
    Ok(())
}
