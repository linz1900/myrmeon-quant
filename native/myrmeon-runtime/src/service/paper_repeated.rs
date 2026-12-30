//! Retry the target partial through the normal financial FIFO. Only retry
//! a sibling already delivered before the pause. Never change the tape.
use super::*;
use myrmeon_core::event::VenueReportKind::{Filled, PartiallyFilled};

struct Repeat {
    sibling: OnceLock<VenueReport>,
    first: OnceLock<VenueReport>,
    evidence: std::sync::Mutex<Vec<Json>>,
}
static CASE: OnceLock<Repeat> = OnceLock::new();

pub(super) fn install(name: &str) {
    if name == "shared-inflight" && Path::new("fixture-repeat-reports").is_file() {
        assert!(cfg!(all(
            feature = "capital-controlled-fixtures",
            feature = "client-range-fixtures"
        )));
        for path in ["fixture-partial", "fixture-overlap"] {
            assert!(Path::new(path).is_file());
        }
        // The overlap collector has already validated the snapshot marker,
        // including the original pending sibling and fee-bearing partials.
        let builtin = Path::new("fixture-builtin-snapshot").try_exists().unwrap();
        for path in ["fixture-fill-policy", "fixture-observe"] {
            assert_eq!(Path::new(path).is_file(), !builtin);
        }
        assert!(CASE
            .set(Repeat {
                sibling: OnceLock::new(),
                first: OnceLock::new(),
                evidence: Default::default()
            })
            .is_ok());
    }
}

pub(super) fn capture_sibling(reports: &[VenueReport]) {
    let Some(case) = CASE.get() else { return };
    if !Path::new("fixture-arm").is_file() {
        for report in reports.iter().filter(|r| r.kind == Filled) {
            assert!(case.sibling.set(report.clone()).is_ok());
        }
    }
}

pub(super) fn insert_copies(reports: &mut Vec<VenueReport>) {
    let Some(case) = CASE.get() else { return };
    let delivered = case.sibling.get();
    let (first, sibling, last, other) = match (reports.as_slice(), delivered) {
        ([first, last, other], Some(prior)) => (first, prior, last, other),
        // The sibling gate has withheld t1 since the ACK. It is already
        // staged for its first delivery, so only t2 may be duplicated.
        ([first, pending, last, other], None) => {
            assert_eq!(pending.native_trade_id.as_deref(), Some("binance-spott1"));
            (first, pending, last, other)
        }
        _ => panic!("unexpected native execution batch"),
    };
    assert_eq!(first.kind, PartiallyFilled);
    assert_eq!(first.client_order_id, last.client_order_id);
    assert_ne!(first.client_order_id, sibling.client_order_id);
    assert_ne!(other.client_order_id, sibling.client_order_id);
    let repeat = first.clone();
    assert!(case.first.set(repeat.clone()).is_ok());
    reports.insert(1, repeat);
    if let Some(prior) = delivered {
        reports.insert(2, prior.clone());
    }
}

pub(super) fn is_copy(report: &VenueReport, released: bool) -> bool {
    let Some(case) = CASE.get() else { return false };
    released && (case.first.get() == Some(report) || case.sibling.get() == Some(report))
}

// Called only after the owner has resolved the domain, applied the report
// and classified the result. The post-apply comparisons are independent of
// the queue's accounting and the parent's later PostgreSQL read.
pub(in crate::service) fn observed(runtime: &Runtime, report: &VenueReport, applied: bool) {
    let Some(case) = CASE.get() else { return };
    let Some(first) = case.first.get() else {
        return;
    };
    let sibling = case.sibling.get();
    if report != first && Some(report) != sibling {
        return;
    }
    let mut rows = case.evidence.lock().unwrap();
    assert!(applied);
    let expected = 2 + usize::from(sibling.is_some());
    assert!(rows.len() < expected);
    assert_eq!(
        report,
        if rows.len() == 2 {
            sibling.unwrap()
        } else {
            first
        }
    );
    let core = runtime.core();
    let row = Json::object()
        .set("report", Json::str(report.report_digest().hex()))
        .set("sequence", Json::int(core.seq() as i64))
        .set("event_id", Json::str(core.last_event_id().unwrap().hex()))
        .set("revision", Json::int(core.financial_revision() as i64))
        .set(
            "ledger",
            Json::str(crate::recovery::paper_settlement::ledger(core)),
        );
    rows.push(row);
    if rows.len() == expected {
        assert!(!Path::new("reports-received.json").exists());
        publish("reports-received.json", &Json::array(rows.clone()));
    }
}
