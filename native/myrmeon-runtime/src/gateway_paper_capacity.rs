//! One resource or authority change before the first write in a disposable shared PAPER owner.
//! No callback, ledger mutation, new authority, or route to an external account.
use super::*;
use crate::account_watch::{ResourceExposure, ResourceStamp, ResourceView, Snapshot};
use myrmeon_core::fixed::Cash;
use myrmeon_core::ids::{AssetId, Product, Side};
use std::sync::OnceLock;

#[path = "gateway_paper_watch.rs"]
mod watch;
#[path = "gateway_paper_pair.rs"]
mod pair;

pub(crate) fn arm_pair() {
    CASE.set("pair".into()).unwrap();
}

pub(crate) fn paired() -> bool {
    CASE.get().map(String::as_str) == Some("pair")
}

pub(crate) fn capture(
    core: &myrmeon_core::core::EconomicCore,
    order: &ApprovedOrderRef,
    gateway: &GatewayWriter,
) {
    if paired() {
        pair::capture(core, order, gateway);
    } else {
        watch::capture(core, order);
    }
}

static CASE: OnceLock<String> = OnceLock::new();

pub(crate) fn arm() {
    let path = Path::new("fixture-first-capacity");
    if path.try_exists().unwrap() {
        let case = std::fs::read_to_string(path).unwrap();
        assert!(matches!(case.as_str(), "exact" | "short" | "conflict" | "lease" | "gateway" | "watch" | "reader"));
        CASE.set(case).unwrap();
    }
}

pub(super) fn observe(gate: &Mutex<LaneGate>, order: &ApprovedOrderRef, now: i64) {
    let Some(case) = CASE.get() else { return };
    assert_eq!(order.mode, Mode::Paper);
    if paired() {
        return pair::observe(gate, order, now);
    }
    assert_eq!(order.strategy_instance.as_str(), "example-paper");
    assert_eq!(order.instrument.as_str(), "BTCUSDT");
    assert_eq!((order.product, order.side), (Product::Spot, Side::Sell));
    assert_eq!(order.reserved_qty.to_canonical(), "1");
    if case == "watch" {
        watch::observe(gate, order, now);
        return;
    }
    if matches!(case.as_str(), "lease" | "gateway" | "reader") {
        restrict_authority(gate, order, now, case);
        return;
    }
    let asset = AssetId::new("BTC").unwrap();
    let total = Cash::parse("2").unwrap();
    let locked = Cash::parse(if case == "short" { "0.00000001" } else { "0" }).unwrap();
    let available = total.checked_sub(locked).unwrap();
    let mut snapshot = Snapshot::default();
    snapshot.balances.insert("BTC".into(), total);
    snapshot.locked.insert("BTC".into(), locked);
    snapshot.available.insert("BTC".into(), available);
    let other = LogicalOrderId(Digest::of(b"disposable-unreflected-sibling"));
    let exposure = |owner| ResourceExposure {
        owner,
        asset: asset.clone(),
        worst: Cash::parse("1").unwrap(),
    };
    let current = BTreeMap::from([
        (
            order.logical_order_id,
            exposure(order.strategy_instance.clone()),
        ),
        (other, exposure(StrategyId::new("second-paper").unwrap())),
    ]);
    let stamp = ResourceStamp {
        epoch: 3,
        generation: order.auth_generation,
        start_sequence: 1,
        end_sequence: 1,
        observed_ns: now,
        valid_until_ns: now + 60_000_000_000,
        observed_wall_ns: crate::jsonutil::now_ns(),
    };
    let resources = ResourceView::from_observation(
        stamp,
        &snapshot,
        BTreeMap::new(),
        &BTreeMap::from([(asset, total)]),
        &BTreeMap::new(),
        &current,
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(resources.conflict.is_none() && resources.shortages.is_empty());
    let covers = resources.order_allows(&order.logical_order_id, now, order.auth_generation);
    assert_eq!(covers, case != "short");
    // Keep the enqueue generation unchanged. Only the live predicate at the
    // syscall can veto this placement. Preserve all existing restrictions.
    {
        let mut state = gate.lock().unwrap();
        let fence = state.risk.get_or_insert_with(Default::default);
        assert!(!fence.conflict && fence.resources.is_none() && !fence.order(order, now));
        fence.resources = Some(resources);
        fence.conflict = case == "conflict";
    }
    let record = Json::object()
        .set("case", Json::str(case.as_str()))
        .set("order", Json::str(order.logical_order_id.0.hex()))
        .set("other", Json::str(other.0.hex()))
        .set("available", Json::str(available.to_canonical()))
        .set("covers", Json::Bool(covers))
        .set("conflict", Json::Bool(case == "conflict"));
    std::fs::File::create_new("capacity-observed.json")
        .unwrap()
        .write_all(&record.canonical_bytes())
        .unwrap();
}

// Use the shared order that really passed the queue. Do not change the
// enqueue generation, the risk fence or the order's own deadline.
fn restrict_authority(gate: &Mutex<LaneGate>, order: &ApprovedOrderRef, now: i64, case: &str) {
    let (review, worker, gateway, original) = {
        let state = gate.lock().unwrap();
        let scope = state.shared_paper.as_ref().unwrap();
        assert_eq!(scope.strategy, order.strategy_instance);
        assert_eq!(scope.generation, order.auth_generation);
        assert!(!scope.review_failed && !scope.lease.expired(state.clock.contract_now_ns(), now));
        let live = state.strategy_leases[order.strategy_instance.as_str()];
        assert_eq!(live.approval, scope.lease.approval);
        assert_eq!(live.expires_mono_ns, scope.lease.expires_mono_ns);
        (
            scope.first_review.as_ref().unwrap().clone(),
            live.approval,
            scope.gateway_approval,
            live.expires_mono_ns,
        )
    };
    assert!(review.current(worker, gateway));
    let mut worker_eof = false;
    if case == "reader" {
        // Park outside the write mutex. Only the real ingress can set EOF.
        let sessions = gate.lock().unwrap().shared_paper.as_ref().unwrap().first_sessions.clone();
        assert!(sessions.iter().all(|s| !s.load(Ordering::Acquire)));
        crate::jsonutil::save_durable(
            Path::new("first-reader-ready.json"),
            &Json::object().set("order", Json::str(order.logical_order_id.0.hex())),
        ).unwrap();
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while !sessions[1].load(Ordering::Acquire) {
            assert!(std::time::Instant::now() < limit, "missing Reader EOF");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        worker_eof = sessions[0].load(Ordering::Acquire);
    } else if case == "lease" {
        // Advance only the effective monotonic lease boundary in both copies.
        let mut state = gate.lock().unwrap();
        state.shared_paper.as_mut().unwrap().lease.expires_mono_ns = now;
        state.strategy_leases.get_mut(order.strategy_instance.as_str()).unwrap().expires_mono_ns = now;
    } else {
        let PaperReview::Files { approvals, .. } = review.as_ref() else {
            panic!("expected a file-backed review");
        };
        let path = Path::new("approvals.json");
        assert_eq!(approvals.canonicalize().unwrap(), path.canonicalize().unwrap());
        let doc = crate::jsonutil::load(path).unwrap();
        let mut rows = doc.get("approvals").unwrap().as_array().unwrap().clone();
        let count = rows.len();
        rows.retain(|row| Digest::of_json(row) != gateway);
        assert_eq!(rows.len() + 1, count);
        crate::jsonutil::save_durable(approvals, &doc.set("approvals", Json::array(rows))).unwrap();
    }
    let current = review.current(worker, gateway);
    assert_eq!(current, case != "gateway");
    let record = Json::object()
        .set("case", Json::str(case))
        .set("order", Json::str(order.logical_order_id.0.hex()))
        .set("worker", Json::str(worker.hex()))
        .set("gateway", Json::str(gateway.hex()))
        .set("review_current", Json::Bool(current))
        .set("original_deadline", Json::int(original))
        .set("observed", Json::int(now));
    let record = if case == "reader" {
        record.set("reader_eof", Json::Bool(true)).set("worker_eof", Json::Bool(worker_eof))
    } else {
        record
    };
    std::fs::File::create_new("capacity-observed.json")
        .unwrap()
        .write_all(&record.canonical_bytes())
        .unwrap();
}
