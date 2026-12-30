//! Test-only pressure on the ordinary historical-order FIFO.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static STAGED: AtomicBool = AtomicBool::new(false);
static RELEASED: AtomicBool = AtomicBool::new(false);
static FULL: AtomicBool = AtomicBool::new(false);

pub(in crate::service) fn enabled() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

pub(super) fn run_owner() {
    let path = Path::new("service.json").canonicalize().unwrap();
    let cfg = ServiceConfig::load(&path).unwrap();
    assert_eq!(cfg.mode, Mode::Paper);
    assert_eq!(cfg.product, Product::Spot);
    assert!(cfg.binance.is_none() && cfg.execution_authorizations.is_empty());
    let options = crate::economic_checkpoint::Options::parse(cfg.recovery.as_ref())
        .unwrap()
        .unwrap();
    assert!(options.requires_identity_index() && options.eviction.is_some());
    assert!(!Path::new("pressure-release").exists() && !Path::new("pressure-full").exists());
    ACTIVE.store(true, Ordering::Release);
    run(&path).unwrap();
    assert!(FULL.load(Ordering::Acquire) && RELEASED.load(Ordering::Acquire));
}

pub(super) fn expand(mut reports: Vec<VenueReport>) -> Vec<VenueReport> {
    use myrmeon_core::event::VenueReportKind::PartiallyFilled;
    if let Some(i) = reports.iter().position(|r| r.kind == PartiallyFilled) {
        assert!(!STAGED.swap(true, Ordering::AcqRel));
        let original = reports[i].clone();
        assert!(original.native_trade_id.is_some());
        reports.splice(i + 1..i + 1, std::iter::repeat_n(original, 96));
    }
    reports
}

// Keep the Service loop available to Control and Journal while the bounded
// financial consumer is paused. No sender is paused artificially.
pub(in crate::service) fn held() -> bool {
    if !STAGED.load(Ordering::Acquire) || RELEASED.load(Ordering::Acquire) {
        return false;
    }
    if Path::new("pressure-release").is_file() {
        RELEASED.store(true, Ordering::Release);
        return false;
    }
    true
}

// Use the ordinary enqueue observation. Only the test owner writes a marker.
pub(in crate::service) fn observed_full() {
    if STAGED.load(Ordering::Acquire) && !FULL.swap(true, Ordering::AcqRel) {
        std::fs::write("pressure-full", "VENUE_REPORT_QUEUE_FULL").unwrap();
    }
}
