// The controlled peer accepted exactly three Spot BUYs. Build its open-order
// snapshot solely from those acknowledgements and the reports it actually sent.
fn venue_cut(
    accepted: &[VenueReport],
    delivered: &[VenueReport],
) -> crate::recovery::NativeRecoveryReport {
    use crate::recovery::{NativeRecoveryReport, RecoveryOrderObservation, RecoveryOrderState};
    use myrmeon_core::{event::VenueReportKind, ids::Side, simulation::VenueTrade};
    use std::collections::{BTreeMap, BTreeSet};

    assert_eq!(accepted.len(), 3);
    let mut clients = BTreeSet::new();
    let mut native_orders = BTreeSet::new();
    let mut executions = BTreeMap::new();
    let mut cut = NativeRecoveryReport::default();
    for acknowledgement in accepted {
        assert_eq!(acknowledgement.kind, VenueReportKind::Accepted);
        let client = &acknowledgement.client_order_id;
        let native = &acknowledgement.venue_order_id;
        assert!(clients.insert(client));
        assert!(native_orders.insert(native));
        let mut trades = Vec::new();
        let mut closed = false;
        for report in delivered.iter().filter(|r| &r.client_order_id == client) {
            assert_eq!(report.venue_order_id, *native);
            assert_eq!(report.instrument, acknowledgement.instrument);
            assert_eq!(report.account, acknowledgement.account);
            assert_eq!(report.venue, acknowledgement.venue);
            match report.kind {
                VenueReportKind::PartiallyFilled | VenueReportKind::Filled => {
                    let id = report.native_trade_id.as_ref().expect("peer trade id");
                    if let Some(previous) = executions.insert(id, report) {
                        assert_eq!(previous, report, "conflicting trade redelivery");
                        continue;
                    }
                    assert!(!closed, "unexpected execution after terminal report");
                    trades.push(VenueTrade {
                        claim_position: report.claim_position,
                        gross_quote: report.gross_quote,
                        instrument: Some(report.instrument.clone()),
                        fee_asset: Some(report.fee_asset.clone()),
                        venue_order_id: native.clone(),
                        client_order_id: client.clone(),
                        native_trade_id: id.clone(),
                        side: Side::Buy,
                        qty: report.qty,
                        price: report.price,
                        fee: report.fee,
                        at_ns: report.time.ticks_ns,
                    });
                    closed = report.kind == VenueReportKind::Filled;
                }
                VenueReportKind::Canceled => {
                    assert!(!closed && report.native_trade_id.is_none());
                    closed = true;
                }
                _ => panic!("unexpected RV5 peer report"),
            }
        }
        // These terminal reports are already durable at the test's restart
        // boundaries. Recovery asks only for outstanding client obligations.
        if !closed {
            cut.orders.push(RecoveryOrderObservation {
                client_order_id: client.clone(),
                venue_order_id: Some(native.clone()),
                state: RecoveryOrderState::Open,
                native_trade_ids: trades.iter().map(|t| t.native_trade_id.clone()).collect(),
                issue: None,
            });
            cut.evidence.trades.extend(trades);
        }
    }
    assert!(delivered
        .iter()
        .all(|r| clients.contains(&r.client_order_id)));
    cut.order_coverage_complete = true;
    cut
}
