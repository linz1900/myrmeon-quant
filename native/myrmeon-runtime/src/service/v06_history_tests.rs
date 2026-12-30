//! Round-3 V06: 0/100/1000/10000 finished-order history measurement on the isolated
//! managed-personal lane. No sockets, credentials, Journal service or real
//! accounts are used. Run explicitly with:
//!
//! `cargo test --release -p myrmeon-runtime \
//!   --features capital-controlled-fixtures,polymarket-native,interval \
//!   --lib v06_history_curve -- --ignored --nocapture`
//!
//! The benchmark keeps the same active obligations (3 open BUY claims) while
//! accumulating 0/100/1000/10000 filled-and-terminal BUY claims. It reports wall-clock
//! nanoseconds for the real protection tick that runs `observe_inventory`, for
//! `refresh_resource`, for the exact PREVIEW path, and for the Gateway's first
//! write callback. `V06_EXPORT_DIR` writes one JSON summary per history size.

#![cfg(feature = "capital-controlled-fixtures")]

use super::*;
use std::time::Instant;

const V06_HISTORY: [usize; 4] = [0, 100, 1000, 10000];
const V06_ACTIVE: usize = 3;
const V06_REPEAT: usize = 40;
const V06_OBSERVE_REPEAT: usize = 5;

fn v06_fixture() -> Sim {
    let mut sim = Sim::fixture(
        false,
        Some((Cash::parse("6").unwrap(), Cash::parse("6").unwrap())),
        true,
    );
    let rt = &mut sim.rt;
    rt.config.balances[0].1 = Cash::parse("30000").unwrap();
    rt.config.allocations[0].2 = Cash::parse("30000").unwrap();
    rt.config.allocations[0].0 = "desk-tickets".into();
    if let Some(row) = rt.config.inventory.get_mut(0) {
        row.0 = "desk-tickets".into();
    }
    rt.config.execution_authorizations.clear();
    rt.config.execution_risk = Some(
        Json::object()
            .set("manual_operator", Json::str("private-operator"))
            .set("account_watch", Json::Bool(true))
            .set("refresh_ms", Json::int(5000))
            .set("valid_ms", Json::int(20000)),
    );
    rt.config.recovery = Some(Json::object());
    rt.config.capital_fixture = Some((Digest::of(b"v06-history"), sim._scratch.0.clone()));
    rt.config.opening_book = rt.config.desktop_opening();
    let (domains, mut lanes, _) = install_lanes(std::slice::from_ref(&rt.config)).unwrap();
    rt.domains = domains;
    rt.risk_domain = lanes.pop().unwrap();
    rt.gateway.authorize_strategy("desk-tickets");
    rt.gateway.set_auth_generation(rt.core().auth_generation());
    assert!(rt.config.has_manual_book());
    assert!(rt.config.managed_personal_resource_scope());
    sim
}

fn v06_ack_all(sim: &mut Sim) {
    let mut rounds = 0;
    while sim.rt.journal.has_outstanding() && sim.rt.journal_awaiting_ack.is_some() && rounds < 32 {
        sim.ack();
        rounds += 1;
    }
}

fn v06_admit(sim: &mut Sim, slot: u32, claim_id: &str) -> (ApprovedOrderRef, VenueReport) {
    let order = manual_fixture_order(&mut sim.rt, slot, CLAIM, Side::Buy, "2");
    let accepted = accept_identified(&mut sim.rt, &order, claim_id);
    (order, accepted)
}

fn v06_finish(sim: &mut Sim, slot: u32, accepted: &VenueReport) {
    let fill = VenueReport {
        kind: VenueReportKind::Filled,
        qty: Qty::parse("2").unwrap(),
        native_trade_id: Some(format!("137:0x{:064x}:0", slot)),
        gross_quote: Some(Cash::parse("1").unwrap()),
        ..accepted.clone()
    };
    apply_sale_report(&mut sim.rt, fill);
    flush_core_events(&mut sim.rt);
    v06_ack_all(sim);
}

fn v06_total(sim: &Sim, asset: &str) -> Cash {
    sim.rt
        .core()
        .ledger()
        .total(&AssetId::new(asset).unwrap())
        .unwrap()
}

fn v06_snapshot(
    sim: &Sim,
    active: &[ApprovedOrderRef],
    history: usize,
    mismatch: bool,
) -> Snapshot {
    let quote = v06_total(sim, &sim.rt.config.quote);
    let base = v06_total(sim, &sim.rt.config.base);
    let held = if mismatch {
        Cash::from_raw(base.raw() - 1)
    } else {
        base
    };
    let mut snapshot = cut_snapshot(&sim.rt, quote, held);
    // Every finished fill has finalized receipt coverage at the observed cut:
    // the completed history is reflected, exactly as a settled account would be.
    for slot in 0..history {
        let order_hash = format!("v06-hist-{slot}");
        let native = format!("137:0x{:064x}:0", slot);
        snapshot.pm_fill_coverage.insert(
            native.clone(),
            crate::account_watch::FillCoverage {
                native_trade_id: native,
                tx_hash: format!("0x{:064x}", slot),
                log_index: 0,
                block_number: 100,
                block_hash: format!("0x{:064x}", 100u64),
                wallet: "0x00000000000000000000000000000000000000aa".into(),
                chain_id: 137,
                asset_id: "123".into(),
                order_hash,
                side: Side::Buy,
                shares: Cash::parse("2").unwrap(),
                gross_quote: Cash::parse("1").unwrap(),
                fee: Cash::ZERO,
                fee_asset: sim.rt.config.quote.clone(),
            },
        );
    }
    // Keep the 3 active obligations constant and visible in the wallet page.
    for (index, _order) in active.iter().enumerate() {
        let id = format!("v06-active-{index}");
        snapshot
            .pm_open_order(CLAIM, &id, &wallet_claim_row(&id, "BUY", "2", "0", "0.5"))
            .unwrap();
        snapshot
            .pm_own_verified
            .insert((CLAIM.to_owned(), id), Some(Cash::ZERO));
    }
    snapshot
}

fn v06_status(rt: &Runtime) -> Json {
    rt.protection.status(rt)
}

fn v06_inventory_sample(rt: &Runtime) -> i64 {
    v06_status(rt)
        .get("inventory")
        .and_then(|inventory| inventory.int_field("sample").ok())
        .unwrap_or(-1)
}

fn v06_watch_ready(rt: &Runtime) -> bool {
    let status = v06_status(rt);
    let state = status
        .get("account_watch")
        .and_then(|watch| watch.str_field("state").ok());
    state == Some("MATCHED")
        && status
            .get("resource")
            .is_some_and(|r| !matches!(r, Json::Null))
}

/// Time the actual protection tick that consumes a fresh observation and runs
/// `observe_inventory`. The read is deliberately a one-share base mismatch so
/// `observe_inventory` has an evidence target and performs its history scans.
fn v06_measure_observe(
    sim: &mut Sim,
    active: &[ApprovedOrderRef],
    history: usize,
) -> (Vec<u64>, Vec<u64>, Vec<u64>) {
    let snapshot = v06_snapshot(sim, active, history, true);
    let mut out = Vec::new();
    let mut full = Vec::new();
    let mut dispatch = Vec::new();
    for _ in 0..V06_OBSERVE_REPEAT {
        let read = CutRead::new(snapshot.clone());
        read.install(&mut sim.rt);
        let before = v06_inventory_sample(&sim.rt);
        let wall = Instant::now();
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let started = Instant::now();
            protection::tick(&mut sim.rt);
            let elapsed = started.elapsed().as_nanos() as u64;
            if dispatch.len() == out.len() {
                dispatch.push(elapsed);
            }
            v06_ack_all(sim);
            let after = v06_inventory_sample(&sim.rt);
            if after > before {
                full.push(wall.elapsed().as_nanos() as u64);
                out.push(elapsed);
                break;
            }
            assert!(
                Instant::now() < until,
                "V06 observe_inventory sample did not advance: {}",
                v06_status(&sim.rt).canonical_string()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    (out, full, dispatch)
}

fn v06_install_clean(sim: &mut Sim, active: &[ApprovedOrderRef], history: usize) {
    let read = CutRead::new(v06_snapshot(sim, active, history, false));
    read.install(&mut sim.rt);
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        protection::tick(&mut sim.rt);
        v06_ack_all(sim);
        if v06_watch_ready(&sim.rt) {
            break;
        }
        assert!(
            Instant::now() < until,
            "V06 clean observation did not match: {}",
            v06_status(&sim.rt).canonical_string()
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn v06_preview_message(rt: &Runtime) -> Json {
    let terms = Json::object()
        .set("schema", Json::str("myrmeon-order-request/2"))
        .set("request_id", Json::str("v06-preview"))
        .set("account_scope", Json::str(&rt.config.account))
        .set("book", Json::str("personal"))
        .set("origin", Json::str("PERSONAL"))
        .set(
            "authorization_generation",
            Json::int(rt.core().auth_generation() as i64),
        )
        .set("policy_version", Json::int(1))
        .set(
            "deadline_ns",
            Json::str((rt.authority.utc_now_ns() + 60_000_000_000).to_string()),
        )
        .set("wait_policy", Json::str("UNTIL_DEADLINE"))
        .set(
            "order",
            Json::object()
                .set("venue", Json::str(&rt.config.venue_name))
                .set("product", Json::str("PREDICTION_CLAIM"))
                .set("instrument", Json::str(CLAIM))
                .set("side", Json::str("BUY"))
                .set("order_type", Json::str("GTC"))
                .set("quantity_kind", Json::str("SHARES"))
                .set("quantity", Json::str("2"))
                .set("price", Json::str("0.5"))
                .set("fee_upper_bps", Json::int(rt.config.fee_bps.0)),
        );
    Json::object()
        .set("principal", Json::str("private-operator"))
        .set("command_id", Json::str("v06-preview-command"))
        .set(
            "request",
            Json::object()
                .set("operation", Json::str("PREVIEW"))
                .set("request_id", Json::str("v06-preview"))
                .set("terms", terms),
        )
}

fn v06_timing_summary(values: &[u64]) -> Json {
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let pick = |q: f64| -> i64 {
        if sorted.is_empty() {
            return 0;
        }
        let index = (((sorted.len() - 1) as f64) * q).round() as usize;
        sorted[index.min(sorted.len() - 1)] as i64
    };
    Json::object()
        .set("n", Json::int(sorted.len() as i64))
        .set(
            "min_ns",
            Json::int(sorted.first().copied().unwrap_or(0) as i64),
        )
        .set("p50_ns", Json::int(pick(0.50)))
        .set("p90_ns", Json::int(pick(0.90)))
        .set("p95_ns", Json::int(pick(0.95)))
        .set("p99_ns", Json::int(pick(0.99)))
        .set(
            "max_ns",
            Json::int(sorted.last().copied().unwrap_or(0) as i64),
        )
}

fn v06_one(history: usize) {
    let setup_started = Instant::now();
    let mut sim = v06_fixture();
    for slot in 0..history {
        let claim = format!("v06-hist-{slot}");
        let (_order, accepted) = v06_admit(&mut sim, slot as u32, &claim);
        v06_finish(&mut sim, slot as u32, &accepted);
    }
    let mut active = Vec::new();
    for index in 0..V06_ACTIVE {
        let slot = (history + index) as u32;
        let claim = format!("v06-active-{index}");
        let (order, _accepted) = v06_admit(&mut sim, slot, &claim);
        flush_core_events(&mut sim.rt);
        v06_ack_all(&mut sim);
        active.push(order);
    }
    let setup_ns = setup_started.elapsed().as_nanos() as u64;
    let core_orders = sim.rt.core().orders().count();
    let core_fills: usize = sim.rt.core().orders().map(|(_, o)| o.fills.len()).sum();
    assert_eq!(core_orders, history + V06_ACTIVE);
    assert_eq!(core_fills, history);

    let (observe_ns, full, dispatch) = v06_measure_observe(&mut sim, &active, history);

    // Clean, fully matched view: same history, same three active obligations.
    v06_install_clean(&mut sim, &active, history);
    assert!(v06_watch_ready(&sim.rt));

    let mut status_ns = Vec::new();
    let status = Json::object();
    let historical = Json::object().set("performance", Json::str("historical"));
    for _ in 0..V06_REPEAT {
        let started = Instant::now();
        let reply = control_status(&sim.rt, &status);
        status_ns.push(started.elapsed().as_nanos() as u64);
        assert!(reply.get("strategy_performance").is_none());
    }
    let mut historical_ns = Vec::new();
    for _ in 0..5 {
        let started = Instant::now();
        let reply = control_status(&sim.rt, &historical);
        historical_ns.push(started.elapsed().as_nanos() as u64);
        assert!(reply.get("strategy_performance").and_then(Json::as_array).is_some_and(|rows| !rows.is_empty()));
    }
    let mut refresh_ns = Vec::new();
    for _ in 0..V06_REPEAT {
        let started = Instant::now();
        protection::refresh_resource(&mut sim.rt);
        refresh_ns.push(started.elapsed().as_nanos() as u64);
    }

    let preview_message = v06_preview_message(&sim.rt);
    let warm = personal::dispatch(&mut sim.rt, &preview_message).unwrap();
    assert_ne!(warm.str_field("reason"), Ok("REQUEST_EXPIRED"));
    let terms = preview_message.get("request").unwrap().get("terms").unwrap();
    let sell = terms.clone().set("order", terms.get("order").unwrap().clone().set("side", Json::str("SELL")));
    let manual = StrategyId::new("desk-tickets").unwrap();
    let mut balance_ns = Vec::new();
    let mut sell_ns = Vec::new();
    for _ in 0..V06_REPEAT {
        let core = sim.rt.core();
        let started = Instant::now();
        let available = std::hint::black_box(core.ledger().strategy(&manual).unwrap()
            .assets.balance(&core.config().quote).free);
        balance_ns.push(started.elapsed().as_nanos() as u64);
        assert!(available.is_positive());
        let started = Instant::now();
        assert!(core.personal_reduction_available(&manual, &sell, None).unwrap());
        sell_ns.push(started.elapsed().as_nanos() as u64);
    }
    let mut preview_ns = Vec::new();
    for _ in 0..V06_REPEAT {
        let started = Instant::now();
        let reply = personal::dispatch(&mut sim.rt, &preview_message).unwrap();
        preview_ns.push(started.elapsed().as_nanos() as u64);
        assert_eq!(reply.get("allowed"), warm.get("allowed"));
    }

    // Let the service's fence be freshly published before the real Gateway writes.
    protection::refresh_resource(&mut sim.rt);
    let final_ready: Vec<bool> = active
        .iter()
        .map(|order| protection::final_write_ready(&sim.rt, order, sim.rt.authority.now().ticks_ns))
        .collect();
    assert!(
        final_ready.iter().all(|ready| *ready),
        "V06 final-write fence denied the active orders at history={history}: {final_ready:?}"
    );
    let mut gateway_ns = Vec::new();
    for order in &active {
        let started = Instant::now();
        assert!(
            sim.rt.gateway.submit(order.clone(), 0),
            "gateway enqueue failed"
        );
        let first = match sim.cancels.recv_timeout(Duration::from_secs(5)) {
            Ok(first) => first,
            Err(error) => panic!(
                "gateway did not reach its first-write callback (history={history}, attempted={}, sent={}, not_sent={:?}): {error}",
                sim.rt.gateway.attempted_count(),
                sim.rt.gateway.sent_count(),
                sim.rt.gateway.not_sent_counts(),
            ),
        };
        gateway_ns.push(started.elapsed().as_nanos() as u64);
        assert_eq!(first, "simulated-placement");
    }

    let state = sim.rt.core().to_state_json();
    let restored = EconomicCore::from_state_json(&state).expect("V06 restore");
    assert_eq!(restored.to_state_json(), state, "recovery changed state");
    v06_equivalence(&sim, &active, history, &restored);
    let reserved =
        restored
            .orders()
            .fold((Cash::ZERO, Cash::ZERO, Cash::ZERO), |(c, q, f), (_, o)| {
                (
                    c.checked_add(o.reserved_cash).unwrap(),
                    q.checked_add(o.reserved_qty).unwrap(),
                    f.checked_add(o.reserved_fee).unwrap(),
                )
            });
    let result = Json::object()
        .set(
            "ledger_sha256",
            Json::str(Digest::of_json(&restored.ledger().to_state_json()).hex()),
        )
        .set(
            "cash",
            Json::str(v06_total(&sim, &sim.rt.config.quote).to_canonical()),
        )
        .set(
            "position",
            Json::str(v06_total(&sim, &sim.rt.config.base).to_canonical()),
        )
        .set("reserved", Json::str(format!("{reserved:?}")))
        .set("cold_cycle", v06_timing_summary(&full))
        .set("cold_dispatch", v06_timing_summary(&dispatch))
        .set("status", v06_timing_summary(&status_ns))
        .set("historical_status", v06_timing_summary(&historical_ns))
        .set("history", Json::int(history as i64))
        .set("active_obligations", Json::int(V06_ACTIVE as i64))
        .set("core_orders", Json::int(core_orders as i64))
        .set("core_fills", Json::int(core_fills as i64))
        .set("setup_ns", Json::int(setup_ns as i64))
        .set("observe_inventory", v06_timing_summary(&observe_ns))
        .set("refresh_resource", v06_timing_summary(&refresh_ns))
        .set("balance", v06_timing_summary(&balance_ns))
        .set("sell_available", v06_timing_summary(&sell_ns))
        .set("preview", v06_timing_summary(&preview_ns))
        .set("gateway_first_write", v06_timing_summary(&gateway_ns))
        .set(
            "preview_allowed",
            warm.get("allowed").cloned().unwrap_or(Json::Null),
        )
        .set(
            "preview_reason",
            warm.get("reason").cloned().unwrap_or(Json::Null),
        )
        .set(
            "gateway_sent",
            Json::int(sim.rt.gateway.sent_count() as i64),
        );
    let line = result.canonical_string();
    eprintln!("V06_RESULT {line}");
    if let Ok(dir) = std::env::var("V06_EXPORT_DIR") {
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("ledger-{history}.json")), restored.ledger().to_state_json().canonical_string()).unwrap();
        std::fs::write(dir.join(format!("v06-{history}.json")), &line).unwrap();
    }
    sim.rt.gateway.shutdown();
}

#[test]
fn status_omits_historical_performance_unless_requested() {
    let mut sim = v06_fixture();
    let before = sim.rt.core().to_state_json();
    let status = Json::object();
    let detailed = status.clone().set("performance", Json::str("historical"));
    assert!(control_status(&sim.rt, &status).get("strategy_performance").is_none());
    assert!(control_status(&sim.rt, &detailed).get("strategy_performance")
        .and_then(Json::as_array).is_some_and(|rows| !rows.is_empty()));
    sim.rt.economic_restore_complete = false;
    assert!(control_status(&sim.rt, &detailed).get("strategy_performance").is_none());
    assert_eq!(sim.rt.core().to_state_json(), before);
}

#[test]
#[ignore = "manual V06 0/100/1000/10000 history measurement; run with --ignored --nocapture"]
fn v06_history_curve() {
    for history in V06_HISTORY {
        v06_one(history);
    }
}

// Compare the derived view with the original exhaustive projection, including
// one missing witness and the same-cut fallback. Not in the timed sections.
fn v06_equivalence(
    sim: &Sim,
    active: &[ApprovedOrderRef],
    history: usize,
    restored: &EconomicCore,
) {
    use crate::account_watch::{self as aw, archive};
    let core = sim.rt.core();
    let stamp = aw::ResourceStamp {
        epoch: 1,
        generation: core.auth_generation(),
        start_sequence: 1,
        end_sequence: 1,
        observed_ns: 1,
        valid_until_ns: 100,
        observed_wall_ns: 1,
    };
    let mut s = v06_snapshot(sim, active, history, false);
    let cut = s.pm_cut.as_mut().unwrap();
    cut.block_number = 100;
    cut.block_hash = format!("0x{:064x}", 100u64);
    let mut index = archive::Index::default();
    let mut sender = archive::Sender::default();
    let mut prior = Default::default();
    let mut archive = archive::Proofs::default();
    let empty = Default::default();
    for (step, c) in [core, core, restored].into_iter().enumerate() {
        if step == 1 {
            s.pm_fill_coverage.pop_first();
        }
        if step == 2 {
            s.pm_cut.as_mut().unwrap().block_number += 1;
        }
        let mut delta = sender.prepare(c);
        sender.sent(c);
        let mut input = aw::WatchInput::default();
        index.update(&mut delta, &mut input);
        assert_eq!(input, aw::watch_input(c, Default::default()));
        let mut prep = index.verify(delta, &s);
        assert!(prep.valid(c, &aw::resource_asset_set(c, &sim.rt.config)));
        let all =
            aw::resource_inputs(None, &Default::default(), c, &s, &stamp, &prior, None).unwrap();
        let small = aw::resource_inputs(
            prep.selection.as_ref(),
            &archive,
            c,
            &s,
            &stamp,
            &empty,
            None,
        )
        .unwrap();
        if step == 0 {
            assert_eq!(small.current.len(), active.len());
        }
        let view = |i: &aw::ResourceInputs| {
            aw::ResourceView::from_observation(
                stamp,
                &s,
                i.owner_free.clone(),
                &i.owned_claims,
                &i.baseline,
                &i.current,
                &Default::default(),
            )
            .unwrap()
            .summary()
        };
        assert_eq!(view(&all), view(&small));
        assert_eq!(all.external, small.external);
        prior = all.newly_reflected;
        prior.extend(all.retained_reflected);
        prep.proofs.bind(std::sync::Arc::new(s.clone()), stamp, c);
        archive = prep.proofs;
    }
}

#[test]
fn v06_incremental_order_edits_and_restore() {
    use crate::account_watch::{self as aw, archive};
    let mut sim = v06_fixture();
    let mut index = archive::Index::default();
    let mut sender = archive::Sender::default();
    let mut cursor = sim.rt.core().resource_cursor();
    let mut sync = |sim: &Sim, count: Option<usize>| {
        let core = sim.rt.core();
        assert_eq!(core.resource_edits(&cursor).map(|it| it.count()), count);
        let mut input = aw::WatchInput::default();
        let mut delta = sender.prepare(core);
        sender.sent(core);
        index.update(&mut delta, &mut input);
        assert_eq!(input, aw::watch_input(core, Default::default()));
        cursor = core.resource_cursor();
    };
    sync(&sim, Some(0));
    for slot in 0..3 {
        let (_, accepted) = v06_admit(&mut sim, slot, &format!("v06-hist-{slot}"));
        sync(&sim, Some(1));
        v06_finish(&mut sim, slot, &accepted);
        sync(&sim, Some(1));
        sync(&sim, Some(0));
    }
    let restored = EconomicCore::from_state_json(&sim.rt.core().to_state_json()).unwrap();
    *sim.rt.core_mut() = restored;
    sync(&sim, None);
}

#[test]
fn personal_cash_delta_replays_once_without_touching_holds() {
    let mut sim=v06_fixture();
    v06_admit(&mut sim,0,"v06-active-0");
    let rt=&mut sim.rt;
    let asset=rt.core().config().quote.clone();
    let reserved=rt.core().ledger().allocated_reserved(&asset).unwrap();
    assert!(reserved.is_positive());
    rt.core_mut().drain_events();
    let mut restored=EconomicCore::from_state_json(&rt.core().to_state_json()).unwrap();
    for (block,amount) in [(300,"31000"),(301,"29000")] {
        let mono=rt.authority.now();
        let logical=rt.visible_time(&mono,None);
        let value=Cash::parse(amount).unwrap();
        let hash=format!("0x{block:064x}");
        assert!(rt.core_mut().observe_personal_cash(value,"synthetic",137,block,&hash,&logical,&mono).unwrap());
        assert!(!rt.core_mut().observe_personal_cash(value,"synthetic",137,block,&hash,&logical,&mono).unwrap());
        let events=rt.core_mut().drain_events();
        assert_eq!(events.len(),1);
        restored.replay_event(&events[0]).unwrap();
        assert_eq!(restored.ledger().total(&asset).unwrap(),value);
        assert_eq!(restored.ledger().allocated_reserved(&asset).unwrap(),reserved);
        assert_eq!(restored.to_state_json(),rt.core().to_state_json());
        restored=EconomicCore::from_state_json(&restored.to_state_json()).unwrap();
    }
    assert_eq!(restored.external_transfers(&asset), Cash::parse("-1000").unwrap());
}
#[test]
fn personal_cash_follows_verified_cuts_only_with_wallet_authority(){
    for follow in [true,false] {
        let mut sim=v06_fixture();
        sim.rt.config.personal_wallet_cash=follow;
        let held=v06_total(&sim,&sim.rt.config.base);
        let amount=Cash::parse("30100").unwrap();
        let read=CutRead::new(cut_snapshot(&sim.rt,amount,held));
        read.install(&mut sim.rt);
        let stop=Instant::now()+Duration::from_secs(13);
        // The observer advances height before the writer consumes the result.
        // Count two distinct committed samples, not two dispatched reads.
        let mut first=None;
        loop {
            protection::tick(&mut sim.rt);
            v06_ack_all(&mut sim);
            let sample=v06_inventory_sample(&sim.rt);
            if sample>0 {
                if sample>*first.get_or_insert(sample) { break; }
                assert_eq!(v06_total(&sim,&sim.rt.config.quote),Cash::parse("30000").unwrap());
            }
            assert!(Instant::now()<stop,"two observations required");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(v06_total(&sim,&sim.rt.config.quote), if follow {amount} else {Cash::parse("30000").unwrap()});
    }
}

#[test]
fn t08_missing_evidence_needs_explicit_consent_and_submit_rechecks() {
    let mut sim = v06_fixture();
    let message = v06_preview_message(&sim.rt);
    let req = message.get("request").unwrap();
    let terms = req.get("terms").unwrap().clone()
        .set("schema", Json::str("myrmeon-order-request/2"))
        .set("deadline_ns", Json::str(i64::MAX.to_string()));
    let call = |terms: Json, op: &str| {
        message.clone().set("request", req.clone()
            .set("operation", Json::str(op))
            .set("review_sha256", Json::str(Digest::of_json(&terms).hex()))
            .set("terms", terms))
    };
    let before = sim.rt.core().ledger().to_state_json();
    let no = terms.clone().set("wait_policy", Json::str("NO_WAIT"));
    let blocked = personal::dispatch(&mut sim.rt, &call(no.clone(), "PREVIEW")).unwrap();
    assert_eq!(blocked.str_field("verdict"), Ok("BLOCKED"), "{blocked:?}");
    assert!(personal::dispatch(&mut sim.rt, &call(no, "SUBMIT")).is_err());
    let disabled = personal::dispatch(&mut sim.rt, &call(terms.clone(), "PREVIEW")).unwrap();
    assert_eq!(disabled.str_field("reason"), Ok("ACCOUNT_WATCH_DISABLED"));
    assert_eq!(disabled.str_field("verdict"), Ok("BLOCKED"));
    v06_install_clean(&mut sim, &[], 0);
    for order in [
        terms.get("order").unwrap().clone(),
        terms.get("order").unwrap().clone().set("order_type", Json::str("FAK"))
            .set("quantity_kind", Json::str("TOTAL_PUSD")),
    ] {
        let immediate = terms.clone().set("order", order).set("wait_policy", Json::str("NO_WAIT"));
        let preview = personal::dispatch(&mut sim.rt, &call(immediate.clone(), "PREVIEW")).unwrap();
        assert_eq!(preview.str_field("verdict"), Ok("BLOCKED"));
        assert_eq!(preview.str_field("reason"), Ok("AWAITING_ACCOUNT_READY"));
        assert!(matches!(personal::dispatch(&mut sim.rt, &call(immediate, "SUBMIT")),
            Err(EconError::Unsupported("AWAITING_ACCOUNT_READY"))));
    }
    let waitable = personal::dispatch(&mut sim.rt, &call(terms.clone(), "PREVIEW")).unwrap();
    assert_eq!(waitable.str_field("verdict"), Ok("WAITABLE"), "{waitable:?}");
    assert_eq!(waitable.bool_field("allowed"), Ok(false));
    sim.rt.stopped = true;
    assert!(matches!(personal::dispatch(&mut sim.rt, &call(terms.clone(), "SUBMIT")),
        Err(EconError::Unsupported("STOP_EFFECTIVE"))));
    sim.rt.stopped = false;
    let expired = terms.clone().set("deadline_ns", Json::str("1"));
    let stale = personal::dispatch(&mut sim.rt, &call(expired, "PREVIEW")).unwrap();
    assert_eq!(stale.str_field("reason"), Ok("REQUEST_EXPIRED"));
    assert!(sim.rt.core().personal_waiting().is_empty());
    personal::dispatch(&mut sim.rt, &call(terms.clone(), "SUBMIT")).unwrap();
    personal::advance(&mut sim.rt);
    v06_ack_all(&mut sim);
    personal::advance(&mut sim.rt);
    assert_eq!(sim.rt.core().personal_waiting(), vec!["v06-preview"]);
    assert_eq!(sim.rt.core().ledger().to_state_json(), before);
    assert_eq!(sim.rt.core().orders().count(), 0);
}

#[test]
fn account_activity_pages_include_strategy_orders_and_requests() {
    let (mut sim, owner, venue) = desk_resting_order(Product::PredictionClaim, false);
    let base = v06_preview_message(&sim.rt);
    let req = base.get("request").unwrap();
    for i in 0..25 {
        let id = format!("mixed-{i}");
        let terms = req.get("terms").unwrap().clone().set("request_id", Json::str(&id));
        let proof = Json::object().set("request_id", Json::str(&id))
            .set("terms_sha256", Json::str(Digest::of_json(&terms).hex()));
        let mono = sim.rt.authority.now();
        let logical = sim.rt.visible_time(&mono, None);
        sim.rt.core_mut().submit_personal_request(&terms, &proof, &logical, &mono).unwrap();
    }
    let query = Json::object().set("operation", Json::str("ACCOUNT_ACTIVITY"))
        .set("account_id", Json::str(&sim.rt.config.account)).set("request_id", Json::str("read"))
        .set("limit", Json::int(25));
    let first = personal::dispatch(&mut sim.rt, &base.clone().set("request", query.clone())).unwrap();
    assert_eq!(first.get("requests").unwrap().as_array().unwrap().len(), 25);
    assert!(first.get("orders").unwrap().as_array().unwrap().is_empty());
    let second = personal::dispatch(&mut sim.rt, &base.set("request",
        query.set("cursor", first.get("next_cursor").unwrap().clone()))).unwrap();
    let rest = second.get("orders").unwrap().as_array().unwrap();
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].str_field("_strategy_id"), Ok(owner.as_str()));
    assert_eq!(rest[0].str_field("venue_order_id"), Ok(venue.as_str()));
    assert_eq!(rest[0].int_field("_activity_rank"), Ok(0));
    assert_eq!(rest[0].bool_field("cancelable"), Ok(false));
    assert!(rest[0].get("_request_id").is_none());
    let key = sim.rt.core().active_orders().next().unwrap().id;
    let bound = sim.rt.core().capital().order_owner(&key).unwrap();
    assert_eq!(bound.contract_id, "reviewed");
    assert_eq!(rest[0].get("_capital_owner"), Some(&bound.to_json()));
    let recovered = myrmeon_core::core::EconomicCore::from_state_json(&sim.rt.core().to_state_json()).unwrap();
    assert_eq!(recovered.capital().order_owner(&key).unwrap().to_json(), bound.to_json());
    assert_eq!(sim.rt.core().account_activity_page(None, 30).unwrap(),
        recovered.account_activity_page(None, 30).unwrap());
}

#[test]
fn t15_activity_and_single_status_share_ack_gate_reasons_and_page_identity() {
    let mut sim = v06_fixture();
    v06_install_clean(&mut sim, &[], 0);
    let base = v06_preview_message(&sim.rt);
    let req = base.get("request").unwrap();
    let account = sim.rt.config.account.clone();
    let activity = |cursor: Option<&str>| {
        let mut request = Json::object().set("operation", Json::str("ACCOUNT_ACTIVITY"))
            .set("account_id", Json::str(&account)).set("request_id", Json::str("read"))
            .set("limit", Json::int(2));
        if let Some(key) = cursor { request = request.set("cursor", Json::str(key)); }
        base.clone().set("request", request)
    };
    for id in ["z", "x", "a", "y", "b"] {
        let terms = req.get("terms").unwrap().clone().set("request_id", Json::str(id))
            .set("schema", Json::str("myrmeon-order-request/2"))
            .set("deadline_ns", Json::str(i64::MAX.to_string()));
        let submit = base.clone().set("request", req.clone().set("request_id", Json::str(id))
            .set("operation", Json::str("SUBMIT"))
            .set("review_sha256", Json::str(Digest::of_json(&terms).hex())).set("terms", terms));
        personal::dispatch(&mut sim.rt, &submit).unwrap();
    }
    let single = base.clone().set("request", Json::object().set("operation", Json::str("STATUS"))
        .set("request_id", Json::str("b")));
    let pending = personal::dispatch(&mut sim.rt, &activity(None)).unwrap();
    let row = &pending.get("requests").unwrap().as_array().unwrap()[0];
    assert_eq!(row.str_field("state"), Ok("AWAITING_JOURNAL"));
    let original = sim.rt.core().personal_terms("b").unwrap().clone();
    let digest = Digest::of_json(&original).hex();
    assert_eq!(row.str_field("review_sha256"), Ok(digest.as_str()));
    let submitted = row.str_field("_activity_ns").unwrap();
    assert_eq!(row, &personal::dispatch(&mut sim.rt, &single).unwrap()
        .set("_activity_ns", Json::str(submitted))
        .set("available_actions", Json::array(vec![])));
    let seq = sim.rt.core().seq();
    // A different review must never take over an ID, even before the first ACK.
    let changed_terms = original.set("deadline_ns", Json::str((i64::MAX - 1).to_string()));
    for operation in ["PREVIEW", "PREPARE_MARKET", "SUBMIT"] {
        let conflict = base.clone().set("request", req.clone().set("request_id", Json::str("b"))
            .set("operation", Json::str(operation))
            .set("review_sha256", Json::str(Digest::of_json(&changed_terms).hex()))
            .set("terms", changed_terms.clone()));
        assert!(matches!(personal::dispatch(&mut sim.rt, &conflict),
            Err(EconError::DuplicateConflict { .. })));
    }
    v06_ack_all(&mut sim);
    assert_eq!(sim.rt.core().seq(), seq);
    let old = activity(Some(pending.str_field("next_cursor").unwrap()));
    let changed = personal::dispatch(&mut sim.rt, &old).unwrap();
    assert_eq!(changed.str_field("reason"), Ok("REVISION_CHANGED"));
    assert!(changed.get("requests").unwrap().as_array().unwrap().is_empty());
    personal::advance(&mut sim.rt);
    let actual = personal::dispatch(&mut sim.rt, &single).unwrap();
    assert_eq!(actual.str_field("review_sha256"), Ok(digest.as_str()));
    let mut ids = Vec::new();
    let mut page = personal::dispatch(&mut sim.rt, &activity(None)).unwrap();
    assert_eq!(page.get("requests").unwrap().as_array().unwrap()[0],
        actual.clone().set("_activity_ns", Json::str(submitted))
            .set("available_actions", actual.get("actions").unwrap().clone()));
    loop {
        for row in page.get("requests").unwrap().as_array().unwrap() {
            ids.push(row.str_field("request_id").unwrap().to_owned());
        }
        let Ok(cursor) = page.str_field("next_cursor") else { break; };
        page = personal::dispatch(&mut sim.rt, &activity(Some(cursor))).unwrap();
    }
    assert_eq!(ids, ["b", "y", "a", "x", "z"]);
    assert_eq!(page.bool_field("complete"), Ok(true));
    assert!(personal::dispatch(&mut sim.rt, &activity(None)
        .set("principal", Json::str("scoped-task"))).is_err());
    assert_eq!(sim.rt.core().seq(), seq);
}


fn binance_personal_fixture(product: Product) -> Sim {
    let mut sim = Sim::product_fixture(product, false, None, false);
    let rt = &mut sim.rt;
    rt.config.allocations[0].0 = "desk-tickets".into();
    rt.config.execution_authorizations.clear();
    rt.config.execution_risk = Some(Json::object()
        .set("manual_operator", Json::str("private-operator"))
        .set("account_watch", Json::Bool(true))
        .set("refresh_ms", Json::int(5000)).set("valid_ms", Json::int(20000)));
    rt.config.recovery = Some(Json::object());
    rt.config.capital_fixture = Some((Digest::of(b"t16"), sim._scratch.0.clone()));
    rt.config.opening_book = rt.config.desktop_opening();
    rt.config.market_sources = vec![MarketSource {
        venue: "binance".into(), product, instrument: "BTCUSDT".into(),
        authorized_scope: "data:controlled:read".into(), channels: vec![ChannelKind::BookDelta],
    }];
    let (domains, mut lanes, _) = install_lanes(std::slice::from_ref(&rt.config)).unwrap();
    rt.domains = domains;
    rt.risk_domain = lanes.pop().unwrap();
    rt.gateway.authorize_strategy("desk-tickets");
    rt.gateway.set_auth_generation(rt.core().auth_generation());
    rt.capital_owner = Some(capital::Owner::new(String::new(), mpsc::channel().0, true, None, None, None));
    observe(rt, "10000", Cash::ZERO);
    sim
}

#[path = "unsent_account_tests.rs"]
mod unsent_account_tests;

fn spot_personal_fixture() -> Sim {
    let mut sim = binance_personal_fixture(Product::Spot);
    await_match(&mut sim.rt);
    sim
}

fn t08_message(rt: &Runtime, deadline: i64, op: &str) -> Json {
    let msg = v06_preview_message(rt);
    let req = msg.get("request").unwrap();
    let mut order = Json::parse(r#"{"venue":"binance","instrument":"BTCUSDT","side":"BUY",
        "order_type":"LIMIT","time_in_force":"GTC","quantity_kind":"BASE","quantity":"1",
        "price":"100","max_order":"100","fee_upper_bps":10}"#).unwrap()
        .set("product", Json::str(rt.config.product.as_str()));
    if rt.config.product == Product::Perpetual {
        order = order.set("reduce_only", Json::Bool(true));
    }
    let terms = req.get("terms").unwrap().clone()
        .set("schema", Json::str("myrmeon-order-request/2"))
        .set("deadline_ns", Json::str(deadline.to_string())).set("order", order);
    let request = req.clone().set("operation", Json::str(op))
        .set("review_sha256", Json::str(Digest::of_json(&terms).hex())).set("terms", terms);
    msg.set("request", request)
}

#[test]
fn t08_unproven_reduction_cannot_wait_for_account_sync() {
    let mut sim = binance_personal_fixture(Product::Perpetual);
    let rt = &mut sim.rt;
    assert_eq!(rt.protection.account_sync_reason(rt), Some("AWAITING_ACCOUNT_SYNC"));
    let preview = t08_message(rt, i64::MAX, "PREVIEW");
    let submit = t08_message(rt, i64::MAX, "SUBMIT");
    let result = personal::dispatch(rt, &preview).unwrap();
    assert_eq!(result.str_field("verdict"), Ok("BLOCKED"), "{result:?}");
    assert_eq!(result.str_field("reason"), Ok("REDUCTION_NOT_PROVEN"));
    assert!(matches!(personal::dispatch(rt, &submit), Err(EconError::Unsupported("REDUCTION_NOT_PROVEN"))));
    assert!(rt.core().personal_request("v06-preview").is_none());
}

#[test]
fn t08_queued_request_rechecks_hard_restrictions_before_waiting() {
    let mut sim = spot_personal_fixture();
    let submit = t08_message(&sim.rt, i64::MAX, "SUBMIT");
    personal::dispatch(&mut sim.rt, &submit).unwrap();
    v06_ack_all(&mut sim);
    sim.rt.send_control = "DISABLED";
    let preview = t08_message(&sim.rt, i64::MAX, "PREVIEW");
    let result = personal::dispatch(&mut sim.rt, &preview).unwrap();
    assert_eq!(result.str_field("reason"), Ok("AUTHORITY_INVALIDATED"));
    personal::advance(&mut sim.rt);
    let row = sim.rt.core().personal_request("v06-preview").unwrap();
    assert_eq!(row.str_field("request"), Ok("REJECTED"), "{row:?}");
    assert_eq!(row.str_field("reason"), result.str_field("reason"));
    assert_eq!(sim.rt.core().orders().count(), 0);
}

#[test]
fn t08_deadline_after_preview_and_while_queued_is_final() {
    for queued in [false, true] {
        let mut sim = binance_personal_fixture(Product::Spot);
        let rt = &mut sim.rt;
        let deadline = rt.visible_time(&rt.authority.now(), None).ticks_ns + 60_000_000_000;
        let preview = t08_message(rt, deadline, "PREVIEW");
        let submit = t08_message(rt, deadline, "SUBMIT");
        assert_eq!(personal::dispatch(rt, &preview).unwrap().str_field("verdict"), Ok("WAITABLE"));
        if queued {
            personal::dispatch(rt, &submit).unwrap();
            v06_ack_all(&mut sim);
            personal::advance(&mut sim.rt);
            assert_eq!(sim.rt.core().personal_waiting(), vec!["v06-preview"]);
        }
        sim.rt.logical_horizon = deadline;
        await_match(&mut sim.rt);
        assert!(sim.rt.protection.account_sync_reason(&sim.rt).is_none());
        personal::advance(&mut sim.rt);
        if queued {
            v06_ack_all(&mut sim);
            personal::dispatch(&mut sim.rt, &submit).unwrap();
            personal::advance(&mut sim.rt);
            let row = sim.rt.core().personal_request("v06-preview").unwrap();
            assert_eq!(row.str_field("request"), Ok("EXPIRED"));
            assert_eq!(row.str_field("write"), Ok("PROVEN_NOT_SENT"));
        } else {
            assert!(matches!(personal::dispatch(&mut sim.rt, &submit),
                Err(EconError::Unsupported("REQUEST_EXPIRED"))));
            assert!(sim.rt.core().personal_request("v06-preview").is_none());
        }
        assert!(sim.rt.core().personal_waiting().is_empty());
        assert_eq!(sim.rt.core().orders().count(), 0);
    }
}

#[test]
fn t08_spot_limit_preview_and_submit_reject_known_shortfalls_even_when_waiting() {
    let mut sim = spot_personal_fixture();
    let rt = &mut sim.rt;
    let before = rt.core().semantic_digest();
    let order = Json::parse(r#"{"venue":"binance","product":"SPOT","instrument":"BTCUSDT","side":"BUY",
        "order_type":"LIMIT","time_in_force":"GTC","quantity_kind":"BASE","quantity":"100",
        "price":"100","max_order":"10000","fee_upper_bps":10}"#).unwrap();
    let msg = v06_preview_message(rt);
    let req = msg.get("request").unwrap();
    for (side, quantity, reason) in [
        // The account holds 10000, but only 5000 belongs to desk-tickets.
        ("BUY", "50", "INSUFFICIENT_FUNDS"),
        ("SELL", "1", "INSUFFICIENT_INVENTORY"),
    ] {
        let terms = req.get("terms").unwrap().clone().set("schema", Json::str("myrmeon-order-request/2"))
            .set("deadline_ns", Json::str(i64::MAX.to_string()))
            .set("order", order.clone().set("quantity", Json::str(quantity)).set("side", Json::str(side)));
        let call = |op: &str| msg.clone().set("request", req.clone()
            .set("terms", terms.clone()).set("operation", Json::str(op))
            .set("review_sha256", Json::str(Digest::of_json(&terms).hex())));
        let preview = personal::dispatch(rt, &call("PREVIEW")).unwrap();
        assert_eq!(preview.str_field("reason"), Ok(reason), "{preview:?}");
        assert_eq!(preview.str_field("verdict"), Ok("BLOCKED"));
        if side == "BUY" {
            assert_eq!(preview.str_field("reserve"), Ok("5005"));
            assert_eq!(preview.str_field("available"), Ok("5000"));
        }
        assert!(matches!(personal::dispatch(rt, &call("SUBMIT")), Err(EconError::Unsupported(code)) if code == reason));
    }
    assert_eq!(rt.core().semantic_digest(), before);
    assert_eq!(rt.gateway.attempted_count(), 0);
}

#[test]
fn t16_prepare_market_is_separate_from_order_authority() {
    let mut sim = spot_personal_fixture();
    let rt = &mut sim.rt;
    let spec = Json::object().set("base", Json::str("ETH")).set("quote", Json::str("USDT"))
        .set("fee_upper_bps", Json::int(10));
    let terms = Json::parse(r#"{"schema":"myrmeon-order-request/2","request_id":"spot-market","account_scope":"synthetic","book":"personal","origin":"PERSONAL","authorization_generation":1,"policy_version":1,"wait_policy":"NO_WAIT","deadline_ns":"9223372036854775807","order":{"venue":"binance","product":"SPOT","instrument":"ETHUSDT","side":"BUY","order_type":"MARKET","quantity_kind":"BASE","quantity":"0.02","max_order":"50","fee_upper_bps":10}}"#).unwrap();
    let order = terms.get("order").unwrap().clone().set("market_spec", spec.clone());
    let terms = terms.set("order", order);
    let call = |op: &str, digest: &str| command(0, Json::object()
        .set("request_id", Json::str("spot-market")).set("operation", Json::str(op))
        .set("review_sha256", Json::str(digest)).set("terms", terms.clone()));
    let before = rt.core().semantic_digest();
    let preview = personal::dispatch(rt, &call("PREVIEW", "")).unwrap();
    assert_eq!(preview.str_field("reason"), Ok("EXECUTION_BOOK_SOURCE_PENDING"), "{preview:?}");
    let key = preview.str_field("market_review_sha256").unwrap();
    let order_key = preview.str_field("review_sha256").unwrap();
    assert_ne!(key, order_key);
    assert!(personal::dispatch(rt, &call("SUBMIT", key)).is_err());
    assert!(personal::dispatch(rt, &call("PREPARE_MARKET", order_key)).is_err());
    assert_eq!(rt.core().semantic_digest(), before);
    let (adapter, peer) = crate::binance::t16_spot_peer();
    capital::restore_symbols(rt, adapter.clone()).unwrap();
    let symbol = InstrumentId::new("ETHUSDT").unwrap();
    let limits = rt.core().config().limits.clone();
    let sources = rt.authorized_sources.len();
    let prepare = || call("PREPARE_MARKET", key);
    let poll = |rt: &mut Runtime| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let reply = personal::dispatch(rt, &prepare());
            if !matches!(&reply, Ok(r) if r.str_field("status") == Ok("MARKET_CHECKING")) {
                return reply;
            }
            assert!(Instant::now() < deadline, "market probe timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    // BTC evidence cannot publish ETH or alter the ledger, even transiently.
    assert!(matches!(poll(rt), Err(EconError::InvalidInput(reason))
        if reason == "capital Spot commission symbol mismatch"));
    assert_eq!(rt.core().semantic_digest(), before);
    assert!(!rt.config.spot_instruments.contains_key(symbol.as_str()));
    assert_eq!(rt.authorized_sources.len(), sources);
    assert!(adapter.publish_symbol(&symbol).is_err());

    assert_eq!(poll(rt).unwrap().str_field("status"), Ok("MARKET_JOURNAL"));
    peer.join().unwrap();
    assert_eq!(rt.core().config().limits, limits);
    assert_eq!(rt.config.spot_instruments["ETHUSDT"].0, "ETH");
    assert_eq!(rt.authorized_sources.len(), sources + 1);
    assert_eq!(rt.authorized_sources.last().unwrap().instrument, "ETHUSDT");
    assert_eq!(personal::dispatch(rt, &prepare()).unwrap().str_field("status"), Ok("MARKET_JOURNAL"));
    assert_eq!(rt.gateway.attempted_count(), 0);
    v06_ack_all(&mut sim);

    // Rebuild routes from the restored core into a clean service projection.
    let mut restart = spot_personal_fixture();
    *restart.rt.core_mut() = EconomicCore::from_state_json(&sim.rt.core().to_state_json()).unwrap();
    capital::restore_symbols(&mut restart.rt, adapter).unwrap();
    assert_eq!(restart.rt.config.spot_instruments, sim.rt.config.spot_instruments);
    assert_eq!(restart.rt.core().config().limits, limits);
    assert!(capital::personal_market::quote(&restart.rt, &symbol).is_err());
    assert_eq!(restart.rt.gateway.attempted_count(), 0);
    // Journal durability alone cannot reuse the pre-registration account cut.
    assert!(matches!(personal::dispatch(&mut sim.rt, &prepare()),
        Err(EconError::Unsupported("AWAITING_ACCOUNT_SYNC"))));
    await_match(&mut sim.rt);
    let ready = personal::dispatch(&mut sim.rt, &prepare()).unwrap();
    assert_eq!(ready.str_field("status"), Ok("MARKET_SUBSCRIBED"));
    assert!(personal::dispatch(&mut sim.rt, &call("SUBMIT", order_key)).is_err());
    personal::advance(&mut sim.rt);
    assert!(sim.rt.core().personal_request("spot-market").is_none());
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
}

#[test]
fn t16_inventory_guard_allows_only_a_new_market_review_before_outcome_registration() {
    let mut sim = v06_fixture();
    sim.rt.config.fee_bps = myrmeon_core::Bps(100);
    sim.rt.config.market_sources = vec![MarketSource {
        venue: "polymarket".into(), product: Product::PredictionClaim, instrument: CLAIM.into(),
        authorized_scope: "data:public:polymarket".into(), channels: vec![ChannelKind::BookDelta],
    }];
    v06_install_clean(&mut sim, &[], 0);
    let rt = &mut sim.rt;
    rt.capital_owner = Some(capital::Owner::new(String::new(), mpsc::channel().0, true, None, None, None));
    let market = Json::object().set("version", Json::str("v2")).set("id", Json::str("101"))
        .set("conditionId", Json::str(format!("0x{:064x}", 512)))
        .set("positionIds", Json::array(vec![Json::str("512"), Json::str("513")]))
        .set("outcomes", Json::array(vec![Json::str("Yes"), Json::str("No")]))
        .set("negRisk", Json::Bool(false));
    let outcome = crate::polymarket::market_outcomes(&market).unwrap().remove(0);
    let spec = Json::object().set("market", market).set("asset_id", Json::str(outcome.asset_id))
        .set("tick_size", Json::str("0.01")).set("fee_upper_bps", Json::int(500));
    let message = v06_preview_message(rt);
    let req = message.get("request").unwrap();
    let base = req.get("terms").unwrap();
    let order = base.get("order").unwrap().clone().set("instrument", Json::str(outcome.instrument.as_str()))
        .set("market_spec", spec).set("fee_upper_bps", Json::int(500)).set("order_type", Json::str("FAK")).set("quantity_kind", Json::str("TOTAL_PUSD"));
    let terms = base.clone().set("order", order).set("schema", Json::str("myrmeon-order-request/2"))
        .set("wait_policy", Json::str("NO_WAIT")).set("deadline_ns", Json::str(i64::MAX.to_string()));
    let call = |operation: &str, digest: &str| message.clone().set("request", req.clone()
        .set("operation", Json::str(operation)).set("terms", terms.clone()).set("review_sha256", Json::str(digest)));
    let before = rt.core().semantic_digest();
    let p = personal::dispatch(rt, &call("PREVIEW", "")).unwrap();
    assert_eq!(p.str_field("reason"), Ok("ACCOUNT_INVENTORY_DEPENDENCIES_UNKNOWN"), "{p:?}");
    assert_eq!(p.bool_field("allowed"), Ok(false));
    assert!(personal::dispatch(rt, &call("SUBMIT", p.str_field("review_sha256").unwrap())).is_err());
    let key = p.str_field("market_review_sha256").unwrap();
    assert_eq!(personal::dispatch(rt, &call("PREPARE_MARKET", key)).unwrap().str_field("status"), Ok("MARKET_CHECKING"));
    assert!(rt.core().personal_request("v06-preview").is_none());
    assert_eq!(rt.core().semantic_digest(), before);
    assert_eq!(rt.gateway.attempted_count(), 0);
}
