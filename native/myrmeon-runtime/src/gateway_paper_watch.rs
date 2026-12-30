//! Disposable shared Spot test only. The independent observer reserves BTC
//! after this writer reaches its first syscall. No scenario or verdict is
//! provided to the writer. All observer I/O is outside the STOP mutex.
use super::*;
use std::time::{Duration, Instant};

use crate::account_watch::{resource_current, ResourceInputs};
use myrmeon_core::core::EconomicCore;

static REQUEST: OnceLock<Json> = OnceLock::new();
static BOOKS: OnceLock<(LogicalOrderId, ResourceInputs)> = OnceLock::new();

pub(crate) fn capture(core: &EconomicCore, order: &ApprovedOrderRef) {
    if CASE.get().map(String::as_str) != Some("watch") {
        return;
    }
    // The experiment observes only base inventory for this SELL. Keep all
    // owners and all BTC obligations, including the accepted reservation.
    let mut books = resource_current(None, core).unwrap();
    books
        .owned_claims
        .retain(|asset, _| asset.as_str() == "BTC");
    books
        .current
        .retain(|_, entry| entry.asset.as_str() == "BTC");
    for assets in books.owner_free.values_mut() {
        assets.retain(|asset, _| asset.as_str() == "BTC");
    }
    let own = &books.current[&order.logical_order_id];
    assert_eq!(own.owner, order.strategy_instance);
    assert_eq!(own.worst, Cash::from(order.reserved_qty));
    BOOKS.set((order.logical_order_id, books)).unwrap();
}

fn challenge(order: &ApprovedOrderRef, now: i64) -> Option<Json> {
    let venue = crate::jsonutil::load(Path::new("venue.json")).ok()?;
    let tape = std::fs::read("venue-tape.jsonl").ok()?;
    let binding = Json::object()
        .set("schema", Json::str("paper-spot-watch/1"))
        .set("account", Json::str(venue.str_field("account").ok()?))
        .set("tape_sha256", Json::str(Digest::of(&tape).hex()))
        .set("order", order.to_json());
    if let Some(prior) = REQUEST.get() {
        return (prior.get("binding") == Some(&binding)).then(|| prior.clone());
    }
    let request = Json::object()
        .set("binding", binding)
        .set("observed_ns", Json::int(now))
        .set("wall_ns", Json::int(crate::jsonutil::now_ns()));
    let path = Path::new("watch-request.json");
    if path.try_exists().ok()? || Path::new("watch-response.json").try_exists().ok()? {
        return None;
    }
    REQUEST.set(request.clone()).ok()?;
    crate::jsonutil::publish_snapshot(path, &request).ok()?;
    Some(request)
}

fn projection(order: &ApprovedOrderRef, request: &Json, reply: &Json) -> Option<ResourceView> {
    let (id, books) = BOOKS.get()?;
    if *id != order.logical_order_id {
        return None;
    }
    project(request, reply, books, "BTC", 3, order.auth_generation)
}

pub(super) fn project(
    request: &Json,
    reply: &Json,
    books: &ResourceInputs,
    asset: &str,
    epoch: u64,
    generation: u64,
) -> Option<ResourceView> {
    reply
        .config_fields("watch", &["request", "total", "locked", "free", "sequence"])
        .ok()?;
    if reply.str_field("request").ok()? != Digest::of_json(request).hex() {
        return None;
    }
    let sequence = reply.uint_field::<u64>("sequence").ok()?;
    if sequence == 0 {
        return None;
    }
    let observed_ns = request.int_field("observed_ns").ok()?;
    let stamp = ResourceStamp {
        epoch,
        generation,
        start_sequence: sequence,
        end_sequence: sequence,
        observed_ns,
        valid_until_ns: observed_ns.checked_add(5_000_000_000)?,
        observed_wall_ns: request.int_field("wall_ns").ok()?,
    };
    let amount = |field| Cash::parse(reply.str_field(field).ok()?).ok();
    let mut snapshot = Snapshot::default();
    snapshot.balances.insert(asset.into(), amount("total")?);
    snapshot.locked.insert(asset.into(), amount("locked")?);
    snapshot.derive_spot_available().ok()?;
    if snapshot.available.get(asset) != Some(&amount("free")?) {
        return None;
    }
    // The outside hold already reduced availability. The current Core
    // reservations are unreflected. Only order_allows excludes its own ID.
    ResourceView::from_observation(
        stamp,
        &snapshot,
        books.owner_free.clone(),
        &books.owned_claims,
        &BTreeMap::new(),
        &books.current,
        &BTreeMap::new(),
    )
    .ok()
}

fn read_watch(order: &ApprovedOrderRef, now: i64) -> Option<(ResourceView, Json)> {
    let request = challenge(order, now)?;
    let path = Path::new("watch-response.json");
    let start = Instant::now();
    while !path.try_exists().ok()? {
        if start.elapsed() > Duration::from_secs(3) {
            return None;
        }
        thread::sleep(Duration::from_millis(2));
    }
    let reply = crate::jsonutil::load(path).ok()?;
    let view = projection(order, &request, &reply)?;
    let record = Json::object()
        .set("order", Json::str(order.logical_order_id.hex()))
        .set("response", Json::str(Digest::of_json(&reply).hex()))
        .set("resources", view.summary());
    Some((view, record))
}

pub(super) fn observe(gate: &Mutex<LaneGate>, order: &ApprovedOrderRef, now: i64) {
    let observation = read_watch(order, now);
    let record = {
        let mut state = gate.lock().unwrap();
        let fence = state.risk.get_or_insert_with(Default::default);
        if let Some((view, record)) = observation {
            // A nonblocking retry cannot replace an earlier observation.
            if let Some(previous) = &fence.resources {
                if previous != &view {
                    fence.conflict = true;
                }
            } else {
                fence.resources = Some(view);
            }
            record
        } else {
            fence.conflict = true;
            Json::object().set("refused", Json::str(order.logical_order_id.hex()))
        }
    };
    crate::jsonutil::publish_snapshot(Path::new("capacity-observed.json"), &record).unwrap();
}
