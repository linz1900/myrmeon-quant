//! Task 12 release-profile measurement with actual Core unclaimed observations.
mod common;

use common::{asset, spot_core};
use myrmeon_core::{
    core::{EconomicCore, ObservedVenueState, ReconcileReport},
    fixed::{Cash, Price, Qty},
    ids::{Digest, Side},
    json::Json,
    simulation::VenueTrade,
    time::MonoTime,
};
use std::time::Instant;

fn assert_empty_tape_report(report: &ReconcileReport, expected_ids: &[String]) {
    assert_eq!(report.can_send, expected_ids.is_empty());
    assert!(report.installed_fills.is_empty());
    assert!(report.unresolved_fills.is_empty());
    assert!(report.unknown_open_orders.is_empty());
    assert_eq!(report.unattributable_trades, expected_ids);
}

#[test]
#[ignore = "release-scale timing of retained unclaimed fills"]
fn task12_unclaimed_reconcile_scale() {
    for population in [0, 100, 1_000, 3_000] {
        let mut fixture = spot_core();
        fixture.mono = MonoTime::new("task12-reconcile-fixture", 1_000);
        let opening = fixture.core.to_state_json();
        let venue_tape = ObservedVenueState {
            trades: (0..population)
                .map(|i| VenueTrade {
                    claim_position: None,
                    gross_quote: None,
                    instrument: Some(fixture.core.config().descriptor.instrument.clone()),
                    fee_asset: Some(asset("USDT")),
                    client_order_id: format!("foreign-client-{i}"),
                    venue_order_id: format!("foreign-order-{i}"),
                    native_trade_id: format!("{i}"),
                    side: Side::Buy,
                    qty: Qty::parse("0.001").unwrap(),
                    price: Price::parse("100").unwrap(),
                    fee: Cash::ZERO,
                    at_ns: 800 + i,
                })
                .collect(),
            open_client_order_ids: vec![],
        };
        let mut ids: Vec<_> = venue_tape
            .trades
            .iter()
            .map(|trade| trade.native_trade_id.clone())
            .collect();
        ids.sort();
        let report = fixture
            .core
            .reconcile(&venue_tape, &fixture.logical, &fixture.mono)
            .unwrap();
        assert_empty_tape_report(&report, &ids);
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        let events = fixture.core.drain_events();
        assert_eq!(events.len(), population as usize);
        replay.replay_events(&events).unwrap();
        assert_eq!(
            replay.durable_state_digest(),
            fixture.core.durable_state_digest()
        );
        let identity = fixture.core.durable_state_digest();
        let empty = ObservedVenueState::default();
        let mut samples_ns = Vec::new();
        for _ in 0..20 {
            let start = Instant::now();
            let report = fixture
                .core
                .reconcile(&empty, &fixture.logical, &fixture.mono)
                .unwrap();
            samples_ns.push(start.elapsed().as_nanos());
            assert_empty_tape_report(&report, &ids);
        }
        assert_eq!(fixture.core.durable_state_digest(), identity);
        assert!(fixture.core.drain_events().is_empty());
        let mut restored = EconomicCore::from_state_json(&fixture.core.to_state_json()).unwrap();
        let restored_report = restored
            .reconcile(&empty, &fixture.logical, &fixture.mono)
            .unwrap();
        assert_empty_tape_report(&restored_report, &ids);
        assert_eq!(restored.durable_state_digest(), identity);
        let mut ordered = samples_ns.clone();
        ordered.sort_unstable();
        let event_digest = Digest::of_json(&Json::array(
            events.iter().map(|event| event.to_json()).collect(),
        ));
        println!("TASK12_UNCLAIMED n={population} samples_ns={samples_ns:?} p50_ns={} p95_ns={} p99_ns={} core_digest={identity} ordered_event_digest={event_digest}",
            ordered[9], ordered[18], ordered[19]);
    }
}
