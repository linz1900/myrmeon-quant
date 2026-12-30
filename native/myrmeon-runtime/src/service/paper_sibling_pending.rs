//! Hold the real first sibling execution, never its ACK. This module is
//! compiled only into the controlled test owner. No synthetic report or send.
use super::*;
use myrmeon_core::event::VenueReportKind::{Accepted, Filled, PartiallyFilled};

struct Gate {
    between: bool,
    original: OnceLock<VenueReport>,
}

static GATE: OnceLock<Gate> = OnceLock::new();

pub(super) fn install(name: &str, cfg: &ServiceConfig) {
    let marker = Path::new("fixture-sibling-pending");
    if name != "shared-inflight" || !marker.is_file() {
        return;
    }
    assert!(Path::new("fixture-partial").is_file());
    assert!(Path::new("fixture-fee-confirmation").is_file());
    assert!(!Path::new("fixture-release-sibling").exists());
    assert!(!Path::new("fixture-arm").exists());
    assert_eq!(cfg.fee_bps.raw(), 10);
    assert!(cfg
        .venue_addr
        .parse::<std::net::SocketAddr>()
        .unwrap()
        .ip()
        .is_loopback());
    let between = match std::fs::read_to_string(marker).unwrap().as_str() {
        "solo" => {
            assert!(!Path::new("fixture-repeat-reports").exists());
            false
        }
        "between" => true,
        _ => panic!("unknown sibling hold mode"),
    };
    assert!(GATE
        .set(Gate {
            between,
            original: OnceLock::new()
        })
        .is_ok());
}

// Solo keeps the original batch intact and waits before the FIFO send.
// Between lets the same adapter forward later ACKs, then rejoins the first
// execution to the three-report batch before Delivery accounts for it.
pub(super) fn capture(mut reports: Vec<VenueReport>) -> Vec<VenueReport> {
    let Some(gate) = GATE.get() else {
        return reports;
    };
    if Path::new("fixture-arm").is_file() {
        assert!(gate.between && gate.original.get().is_some());
        return reports;
    }
    reports.retain(|r| {
        if r.kind == Accepted {
            return true;
        }
        assert_eq!(r.kind, Filled);
        assert_eq!(r.native_trade_id.as_deref(), Some("binance-spott1"));
        assert_eq!(r.provenance, "sim-venue");
        assert_eq!(r.qty.to_canonical(), "1");
        assert_eq!(r.price.to_canonical(), "101");
        assert_eq!(r.fee.to_canonical(), "0.101");
        assert_eq!(r.fee_asset.as_str(), "USDT");
        assert!(gate.original.set(r.clone()).is_ok());
        publish("sibling-held.json", &r.to_json());
        !gate.between
    });
    reports
}

pub(super) fn interleave(reports: &mut Vec<VenueReport>) {
    let Some(gate) = GATE.get() else { return };
    assert!(gate.between);
    let sibling = gate.original.get().unwrap();
    let [first, last, other] = reports.as_slice() else {
        panic!("expected three target executions")
    };
    assert_eq!(first.kind, PartiallyFilled);
    for (report, native) in [
        (first, "binance-spott2"),
        (last, "binance-spott3"),
        (other, "binance-spott4"),
    ] {
        assert_eq!(report.native_trade_id.as_deref(), Some(native));
    }
    assert_eq!(first.client_order_id, last.client_order_id);
    for r in [first, other] {
        assert_ne!(sibling.client_order_id, r.client_order_id);
        assert_ne!(sibling.venue_order_id, r.venue_order_id);
    }
    reports.insert(1, sibling.clone());
}

// In the independent reference run the original Worker stays attached.
// Once all three purchases have been released, the next ACK and execution
// must reach the normal financial FIFO without re-entering the BUY barrier.
pub(super) fn reference_sale(reports: &[VenueReport]) -> bool {
    if !Path::new("fixture-interleaved-reference").is_file() {
        return false;
    }
    let gate = GATE.get().unwrap();
    assert!(gate.between && gate.original.get().is_some());
    for marker in [
        "fixture-release",
        "second-fill-held.json",
        "reports-received.json",
        "sibling-waiting.json",
        "fixture-release-sibling",
    ] {
        assert!(Path::new(marker).is_file());
    }
    static ACK: OnceLock<String> = OnceLock::new();
    static EXECUTED: OnceLock<()> = OnceLock::new();
    for report in reports {
        assert_eq!(report.venue_order_id, "binance-spoto4");
        assert_eq!(report.provenance, "sim-venue");
        assert_eq!(report.price.to_canonical(), "100.5");
        match report.kind {
            Accepted => {
                assert!(report.native_trade_id.is_none());
                assert!(ACK.set(report.client_order_id.clone()).is_ok());
            }
            Filled => {
                assert_eq!(ACK.get(), Some(&report.client_order_id));
                assert_eq!(report.native_trade_id.as_deref(), Some("binance-spott5"));
                assert_eq!(report.qty.to_canonical(), "1");
                assert_eq!(report.fee.to_canonical(), "0.1005");
                assert_eq!(report.fee_asset.as_str(), "USDT");
                assert!(EXECUTED.set(()).is_ok());
            }
            _ => panic!("unexpected report after the reference purchases"),
        }
    }
    true
}

pub(super) fn before_delivery(report: &VenueReport) -> bool {
    let Some(gate) = GATE.get() else { return false };
    if gate.original.get() != Some(report) {
        return false;
    }
    if gate.between {
        assert!(Path::new("fixture-release-one").is_file());
    }
    assert!(!Path::new("sibling-waiting.json").exists());
    assert!(!Path::new("fixture-release-sibling").exists());
    publish("sibling-waiting.json", &report.to_json());
    wait_for_file("fixture-release-sibling");
    true
}
