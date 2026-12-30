//! Cross-check typed terminal witnesses before applying any of their trades.
use super::*;
use myrmeon_core::ids::Product;
use myrmeon_core::oms::{OrderEntry, OrderState};

pub(super) fn preflight(
    report: &NativeRecoveryReport,
    history: &BTreeMap<&str, Vec<&VenueTrade>>,
    refused: &mut BTreeMap<String, &'static str>,
    core: &mut EconomicCore,
    logical: &LogicalTime,
    mono: &MonoTime,
) {
    let mut witnesses = BTreeMap::new();
    for witness in &report.evidence.terminals {
        let client = witness.report.client_order_id.as_str();
        if witnesses.insert(client, witness).is_some() {
            refused.insert(client.into(), "duplicate native terminal observation");
        }
    }
    for row in report
        .orders
        .iter()
        .filter(|r| r.state == RecoveryOrderState::Terminal)
    {
        let client = row.client_order_id.as_str();
        if refused.contains_key(client) {
            continue;
        }
        let Some(order) = core.order_by_client_id(client) else {
            continue;
        };
        let trades = history.get(client).map(Vec::as_slice).unwrap_or_default();
        let Some(witness) = witnesses.get(client).filter(|w| {
            report.order_coverage_complete
                && logical.timeline_id == *core.timeline()
                && verified_terminal(core, order, row, trades, w)
        }) else {
            refused.insert(
                client.into(),
                "native terminal identity or execution history unverified",
            );
            continue;
        };
        // A first terminal is applied only after its trades. A previously
        // bound terminal can be contradicted even if the same batch pays
        // exactly the old difference. Record that contradiction first.
        if matches!(order.state, OrderState::Canceled | OrderState::Expired)
            && core
                .observe_terminal_dispute(&witness.report, logical, mono)
                .is_err()
        {
            refused.insert(client.into(), "terminal dispute could not be attributed");
        }
    }
}

fn verified_terminal(
    core: &EconomicCore,
    order: &OrderEntry,
    row: &RecoveryOrderObservation,
    trades: &[&VenueTrade],
    witness: &VenueTerminalWitness,
) -> bool {
    let r = &witness.report;
    let scope = &core.config().descriptor;
    let qty = witness.cumulative_qty;
    if !scope.mode.uses_native_venue()
        || r.time.timeline_id != *core.timeline()
        || r.account != scope.account
        || r.venue != scope.venue
        || r.venue != order.venue
        || witness.product != scope.product
        || witness.product != order.product
        || r.instrument != order.instrument
        || core.instrument_base(&r.instrument).is_none()
        || r.client_order_id != order.client_order_id.as_str()
        || r.venue_order_id.trim().is_empty()
        || order.product == Product::PredictionClaim && !verified_prediction_id(&r.venue_order_id)
        || order.product == Product::Spot
            && order
                .native_order
                .as_ref()
                .is_none_or(|terms| terms.exchange_order_count() == 1)
            && !r
                .venue_order_id
                .parse::<i64>()
                .is_ok_and(|id| id > 0 && id.to_string() == r.venue_order_id)
        || row.venue_order_id.as_ref() != Some(&r.venue_order_id)
        || order
            .venue_order_id
            .as_ref()
            .is_some_and(|old| old != &r.venue_order_id)
        || verified_execution_total(core, order, row, trades) != Some(Cash::from(qty))
    {
        return false;
    }

    // Filled carries the last individual execution. All other supported
    // terminal reports carry a cumulative quantity and no execution.
    if r.kind == VenueReportKind::Filled {
        return r.native_trade_id.as_deref().is_some_and(|id| {
            trades.iter().any(|t| {
                t.native_trade_id == id
                    && t.qty == r.qty
                    && t.price == r.price
                    && t.fee == r.fee
                    && t.fee_asset.as_ref() == Some(&r.fee_asset)
                    && t.gross_quote == r.gross_quote
                    && t.claim_position == r.claim_position
                    && t.at_ns == r.time.ticks_ns
            })
        });
    }
    if r.native_trade_id.is_some() || r.gross_quote.is_some() || r.claim_position.is_some()
        || !r.fee.is_zero() || r.qty != qty {
        return false;
    }
    match r.kind {
        VenueReportKind::Canceled | VenueReportKind::Expired => true,
        VenueReportKind::FilledCumulative => {
            order.product == Product::PredictionClaim && qty.is_positive()
        }
        VenueReportKind::Rejected => qty.is_zero() && order.accepts_verified_zero_rejection(r),
        _ => false,
    }
}
