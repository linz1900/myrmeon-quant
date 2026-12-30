//! Test-only rendezvous for two actual managed PAPER orders before transport.
//! Both reservations come from Core. Only the balance observation comes
//! from the parent, outside the STOP mutex. A missing observation vetoes.
use super::*;
use crate::account_watch::{resource_current, ResourceInputs};
use myrmeon_core::core::EconomicCore;
use std::path::PathBuf;
use std::time::{Duration, Instant};

static FIRST: OnceLock<ApprovedOrderRef> = OnceLock::new();
static BOTH: OnceLock<(ApprovedOrderRef, ResourceInputs)> = OnceLock::new();
static OBSERVATION: OnceLock<Option<ResourceView>> = OnceLock::new();
// After both refusals, the same account may be sufficient for a new single
// order. Take a separate balance sample and the actual released Core book.
static NEXT: OnceLock<(ApprovedOrderRef, ResourceInputs)> = OnceLock::new();
static REFRESH: OnceLock<Option<ResourceView>> = OnceLock::new();

pub(super) fn capture(core: &EconomicCore, order: &ApprovedOrderRef, gateway: &GatewayWriter) {
    assert_eq!(order.mode, Mode::Paper);
    assert_eq!((order.product, order.side), (Product::Spot, Side::Buy));
    assert_eq!(order.instrument.as_str(), "BTCUSDT");
    assert_eq!(order.reserved_cash.to_canonical(), "101");
    let Some(first) = FIRST.get() else {
        FIRST.set(order.clone()).unwrap();
        return;
    };
    assert_ne!(first.logical_order_id, order.logical_order_id);
    if let Some((second, _)) = BOTH.get() {
        assert!(Path::new("fixture-next").is_file());
        assert_ne!(second.logical_order_id, order.logical_order_id);
        assert_eq!(first.auth_generation, order.auth_generation);
        let books = resource_current(None, core).unwrap();
        assert_eq!(books.current.len(), 1);
        let row = &books.current[&order.logical_order_id];
        assert_eq!(row.owner, order.strategy_instance);
        assert_eq!(row.worst, order.reserved_cash);
        NEXT.set((order.clone(), books)).unwrap();
        // A previous observation exists, so the normal queue check also
        // requires the new order in the view. Publish before enqueue, then
        // check that exact observation again at the first write.
        let current = REFRESH.get_or_init(|| read_view(gateway.clock.now().ticks_ns, true));
        let mut fence = gateway.lock_gate().risk.clone().unwrap();
        if let (Some(previous), Some(view)) = (OBSERVATION.get().and_then(Option::as_ref), current) {
            assert_eq!(fence.resources.as_ref(), Some(previous));
            assert!(view.stamp.start_sequence > previous.stamp.end_sequence);
            fence.resources = Some(view.clone());
        } else {
            fence.conflict = true;
        }
        gateway.set_risk_fence(fence);
        return;
    }
    assert_ne!(first.strategy_instance, order.strategy_instance);
    assert_eq!(first.domain, order.domain);
    assert_eq!(first.auth_generation, order.auth_generation);
    let books = resource_current(None, core).unwrap();
    assert_eq!(books.current.len(), 2);
    for item in [first, order] {
        let row = &books.current[&item.logical_order_id];
        assert_eq!(row.owner, item.strategy_instance);
        assert_eq!(row.asset.as_str(), "USDT");
        assert_eq!(row.worst, item.reserved_cash);
    }
    BOTH.set((order.clone(), books)).unwrap();
}

fn read_view(now: i64, single: bool) -> Option<ResourceView> {
    let start = Instant::now();
    let wait = || {
        if start.elapsed() >= Duration::from_secs(4) {
            return None;
        }
        thread::sleep(Duration::from_millis(1));
        Some(())
    };
    while BOTH.get().is_none() {
        wait()?;
    }
    let (orders, books, suffix, generation) = if single {
        let (next, books) = NEXT.get()?;
        (vec![next.to_json()], books, "-next", next.auth_generation)
    } else {
        let first = FIRST.get()?;
        let (second, books) = BOTH.get()?;
        (
            vec![first.to_json(), second.to_json()],
            books,
            "",
            first.auth_generation,
        )
    };
    let venue = crate::jsonutil::load(Path::new("venue.json")).ok()?;
    let request = Json::object()
        .set("schema", Json::str("paper-pair-watch/1"))
        .set("account", Json::str(venue.str_field("account").ok()?))
        .set("orders", Json::array(orders))
        .set("observed_ns", Json::int(now))
        .set("wall_ns", Json::int(crate::jsonutil::now_ns()));
    let path = PathBuf::from(format!("watch-request{suffix}.json"));
    let response = PathBuf::from(format!("watch-response{suffix}.json"));
    if path.try_exists().ok()? || response.try_exists().ok()? {
        return None;
    }
    crate::jsonutil::publish_snapshot(&path, &request).ok()?;
    while !response.try_exists().ok()? {
        wait()?;
    }
    let reply = crate::jsonutil::load(&response).ok()?;
    let view = watch::project(&request, &reply, books, "USDT", 1, generation)?;
    let record = Json::object()
        .set("response", Json::str(Digest::of_json(&reply).hex()))
        .set("resources", view.summary());
    crate::jsonutil::publish_snapshot(
        Path::new(&format!("capacity-observed{suffix}.json")),
        &record,
    )
    .ok()?;
    Some(view)
}

pub(super) fn observe(gate: &Mutex<LaneGate>, order: &ApprovedOrderRef, now: i64) {
    let single = NEXT.get().is_some_and(|(next, _)| next == order);
    let view = if single { &REFRESH } else { &OBSERVATION }.get_or_init(|| read_view(now, single));
    let mut state = gate.lock().unwrap();
    let fence = state.risk.get_or_insert_with(Default::default);
    match view {
        Some(view) if single => {
            if fence.resources.as_ref() != Some(view) {
                fence.conflict = true;
            }
        }
        Some(view) if FIRST.get() == Some(order) || BOTH.get().is_some_and(|(b, _)| b == order) => {
            if fence
                .resources
                .as_ref()
                .is_some_and(|previous| previous != view)
            {
                fence.conflict = true;
            } else {
                fence.resources = Some(view.clone());
            }
        }
        _ => fence.conflict = true,
    }
}
