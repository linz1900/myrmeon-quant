//! A new synthetic source row is released only after verified settlement.
//! This test uses isolated Core owners. It cannot activate a Service lease.
use super::*;
use crate::local_depth::IncrementalDepth;
use myrmeon_core::event::MarketCut;
use myrmeon_core::market::NormalizedMarketEvent;

pub(super) const STEP_PIN: &str = "MYRMEON_LOCAL_FRESH_PIN";
pub(super) fn enabled() -> bool {
    std::env::var("MYRMEON_LOCAL_FRESH").as_deref() == Ok("1")
}

pub(super) fn contract() -> Json {
    let (catalog, rows) = tape();
    let first = source(&catalog, &rows[..1], DepthRole::Simulation);
    Json::object()
        .set("schema", Json::str("local-cash-input-plan/1"))
        .set("program", Json::str(program().digest().hex()))
        .set("schedule", Json::str("limit,a,b/c/b"))
        .set("binding", first.simulation_binding().unwrap().to_json())
        .set("catalog", Json::str(catalog.digest().hex()))
        .set(
            "dataset",
            Json::str(Digest::of_json(&Json::array(rows)).hex()),
        )
}

struct Step {
    stage: &'static str,
    strategy: &'static str,
    count: usize,
    epoch: u64,
    before: u64,
    after: u64,
    side: Side,
}
const STEPS: [Step; 2] = [
    Step {
        stage: "next-c",
        strategy: "c",
        count: 2,
        epoch: 4,
        before: 15,
        after: 21,
        side: Side::Buy,
    },
    Step {
        stage: "next-b",
        strategy: "b",
        count: 3,
        epoch: 5,
        before: 21,
        after: 28,
        side: Side::Sell,
    },
];

fn release(step: &Step, core: &EconomicCore, visible: &[Json]) -> Json {
    assert_eq!(core.seq(), step.before);
    assert_eq!(core.stream_epoch() + 1, step.epoch);
    assert!(core.orders().all(|(_, o)| !core.order_obligation_open(o)));
    assert_eq!(visible.len(), step.count);
    Json::object()
        .set("contract", contract())
        .set("stage", Json::str(step.stage))
        .set("head", Json::str(core.last_event_id().unwrap().hex()))
        .set(
            "image",
            Json::str(Digest::of_json(&core.recovery_image().unwrap()).hex()),
        )
        .set("visible", Json::array(visible.to_vec()))
}

// The reader sees the published prefix only. Rechecking source continuity
// does not call the strategy for the old rows.
fn inputs(
    listings: &LocalListings,
    terms: &SpotTerms,
    visible: &[Json],
) -> Vec<(NormalizedMarketEvent, MarketCut)> {
    let first = source(listings, &visible[..1], DepthRole::Simulation);
    let binding = first.simulation_binding().unwrap().clone();
    let timeline = TimelineId::new("local").unwrap();
    let mut reader =
        IncrementalDepth::new(binding.clone(), DepthRole::Simulation, timeline.clone());
    visible
        .iter()
        .map(|raw| {
            let now = LogicalTime::new(timeline.clone(), raw.int_field("available_at_ns").unwrap());
            let event = reader.push(listings, raw, &now).unwrap();
            let cut = market(&event, terms, &binding, &now).unwrap();
            (event, cut)
        })
        .collect()
}

fn verified_b(core: &EconomicCore, first: &(NormalizedMarketEvent, MarketCut)) -> WorkerState {
    let (row, cut) = first;
    let pin = program().digest();
    assert!(frontier::restore_b(core, row, cut, Digest::ZERO).is_err());
    let mut other = cut.clone();
    other.cut_ref.apply_sequence += 1;
    assert!(frontier::restore_b(core, row, &other, pin).is_err());
    let state = frontier::restore_b(core, row, cut, pin).unwrap();
    assert_eq!(
        (
            state.samples,
            state.last_apply_sequence,
            state.accepted_cursor
        ),
        (1, 1, 10)
    );
    state
}

pub(super) fn child(lane: &Path, stage: &str, mut core: EconomicCore) {
    assert!(enabled());
    assert!(std::env::var_os(PLACEMENT).is_none());
    let step = STEPS.iter().find(|s| s.stage == stage).unwrap();
    let data = jsonutil::load(&lane.join(format!("input-{stage}"))).unwrap();
    let pin = Digest::parse_hex(&std::env::var(STEP_PIN).unwrap()).unwrap();
    assert_eq!(Digest::of_json(&data), pin);
    let (listings, rows) = tape();
    assert_eq!(data, release(step, &core, &rows[..step.count]));
    let visible = data.get("visible").unwrap().as_array().unwrap();
    let terms = listings
        .resolve(
            &core.config().descriptor.venue,
            Product::Spot,
            &InstrumentId::new("BTC-USD").unwrap(),
            10,
            12,
        )
        .unwrap();
    let stream = inputs(&listings, terms, visible);
    let prior_b = verified_b(&core, &stream[0]);
    let (row, cut) = stream.last().unwrap();
    assert_eq!(row.source_sequence, step.count as u64);
    let mut actor = native_actor(step.strategy, &row.binding, &program());
    if step.strategy == "b" {
        actor.2 = prior_b;
    } else {
        assert!(core
            .orders()
            .all(|(_, order)| order.strategy != actor.0.strategy_id));
    }
    let before = actor.2.clone();
    let clock = VirtualClock::new(core.timeline().clone(), 0);
    let now = clock.advance_to(row.available_at_ns).unwrap();
    let mono = MonoTime::new("local", now.ticks_ns);
    core.set_stream_epoch(step.epoch);
    let proposal = next_proposal(&core, &mut actor, row, cut, terms, &clock);
    assert_eq!(proposal.predecessor_revision, before.accepted_cursor);
    assert_eq!(proposal.state_before_ref, before.digest());
    assert_eq!(actor.2.samples, before.samples + 1);
    assert_eq!(actor.2.last_apply_sequence, row.source_sequence);
    let admission = core.admit_decision(&proposal, &now, &mono, None).unwrap();
    assert!(!admission.duplicate && admission.installed && admission.should_submit);
    let [order] = admission.submission_refs() else {
        panic!("expected exactly one fresh IOC")
    };
    actor
        .1
        .on_decision_receipt(&mut actor.2, &admission.receipt);
    assert_eq!(actor.2.accepted_cursor, step.before + 2);
    let mut transport = 2 * step.count as u64;
    handoff(&mut core, order, &mut transport, &now, &mono);
    let events = core.drain_events();
    assert_eq!(events.len(), 4);
    let duplicate = core.admit_decision(&proposal, &now, &mono, None).unwrap();
    assert!(duplicate.duplicate && !duplicate.should_submit && !duplicate.installed);
    assert!(core.drain_events().is_empty());
    publish(
        lane,
        &format!("request-{stage}"),
        Json::object()
            .set("pin", Json::str(pin.hex()))
            .set("order", order.to_json())
            .set("events", encoded(&events))
            .set("checkpoint", core.compact_recovery_image().unwrap())
            .set(
                "worker",
                Json::parse(&String::from_utf8(actor.2.to_bytes()).unwrap()).unwrap(),
            ),
    );
    let response = wait_for(lane, &format!("reply-{stage}"), || true);
    for report in reports(&response) {
        core.apply_report(&report, &now, &mono).unwrap();
    }
    let events = core.drain_events();
    assert_eq!(core.seq(), step.after);
    publish(
        lane,
        &format!("settled-{stage}"),
        Json::object()
            .set("events", encoded(&events))
            .set("image", core.recovery_image().unwrap()),
    );
    let ack = wait_for(lane, &format!("ack-{stage}"), || true);
    assert_eq!(ack, Json::str(core.last_event_id().unwrap().hex()));
}

// Recheck the new proposal on the verified opening before the only owner
// of simulated liquidity is allowed to call the venue.
pub(super) fn run(
    lane: &Path,
    cfg: &RecoveryConfig,
    mode: Mode,
    opening: &Json,
    checkpoint: &Json,
    venue: &mut SimVenueState,
) {
    let (listings, rows) = tape();
    let terms = listings
        .resolve(
            &venue.venue,
            Product::Spot,
            &InstrumentId::new("BTC-USD").unwrap(),
            10,
            12,
        )
        .unwrap();
    let mut retained = read_back(cfg);
    let first = inputs(&listings, terms, &rows[..1]).remove(0);
    for through in [12, 14] {
        let mut blocked = EconomicCore::from_recovery_image(checkpoint.clone()).unwrap();
        if through == 14 {
            replay_durable_epochs(&retained[..2], &mut blocked).unwrap();
        }
        assert_eq!(blocked.seq(), through);
        assert!(frontier::restore_b(&blocked, &first.0, &first.1, program().digest()).is_err());
    }
    let mut calls = 0;
    let mut worker_data = Vec::new();
    for step in &STEPS {
        let core = restored(cfg, opening, checkpoint);
        let b = verified_b(&core, &first);
        let visible = &rows[..step.count];
        let request = release(step, &core, visible);
        let pin = Digest::of_json(&request);
        publish(lane, &format!("input-{}", step.stage), request);
        let mut stream = inputs(&listings, terms, visible);
        let (current, cut) = stream.pop().unwrap();
        let clock = VirtualClock::new(core.timeline().clone(), 0);
        let now = clock.advance_to(current.available_at_ns).unwrap();
        venue
            .apply_market(cut.bids.clone(), cut.asks.clone(), None)
            .unwrap();
        if step.side == Side::Buy {
            assert_eq!(
                venue.markets[&cut.instrument].best_remaining_price(Side::Buy),
                None
            );
        }
        let mut child = owner(step.stage, mode, Some(pin));
        let doc = wait_for(lane, &format!("request-{}", step.stage), || {
            child.0.try_wait().unwrap().is_none()
        });
        assert_eq!(doc.str_field("pin").unwrap(), pin.hex());
        let mut audit = core;
        audit.set_stream_epoch(step.epoch);
        let mut actor = native_actor(step.strategy, &current.binding, &program());
        if step.side == Side::Sell {
            actor.2 = b;
        }
        let proposal = next_proposal(&audit, &mut actor, &current, &cut, terms, &clock);
        let mono = MonoTime::new("local", now.ticks_ns);
        let admitted = audit.admit_decision(&proposal, &now, &mono, None).unwrap();
        let [order] = admitted.submission_refs() else {
            panic!("expected one fresh placement")
        };
        actor.1.on_decision_receipt(&mut actor.2, &admitted.receipt);
        assert_eq!(&order.to_json(), doc.get("order").unwrap());
        assert_eq!(order.side, step.side);
        assert_eq!(
            order.price.to_canonical(),
            if step.side == Side::Buy { "100" } else { "101" }
        );
        assert_eq!(
            order.qty.to_canonical(),
            if step.side == Side::Buy { "0.8" } else { "0.2" }
        );
        let worker = doc.get("worker").unwrap();
        assert_eq!(worker.canonical_bytes(), actor.2.to_bytes());
        worker_data.push(worker.clone());
        let mut transport = 2 * step.count as u64;
        handoff(&mut audit, order, &mut transport, &now, &mono);
        assert_eq!(doc.get("events").unwrap(), &encoded(&audit.drain_events()));
        assert_eq!(
            &audit.compact_recovery_image().unwrap(),
            doc.get("checkpoint").unwrap()
        );
        std::fs::remove_file(lane.join("journal-ready.json")).unwrap();
        let (journal, mut socket) = connect(lane);
        let at = append(&mut socket, step.epoch, step.before, &doc);
        assert_eq!(at, step.before + 4);
        assert_eq!(
            restored(cfg, opening, checkpoint).recovery_image().unwrap(),
            audit.recovery_image().unwrap()
        );
        assert!(!venue
            .seen_client_orders
            .contains_key(order.client_order_id.as_str()));
        calls += 1;
        let out = venue
            .submit_ioc(
                &order.client_order_id,
                order.side,
                order.price,
                order.qty,
                now.clone(),
            )
            .unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].kind, VenueReportKind::Accepted);
        let result = &out[1];
        if step.side == Side::Buy {
            assert_eq!(result.kind, VenueReportKind::Canceled);
            assert!(result.qty.is_zero() && result.fee.is_zero());
        } else {
            assert_eq!(result.kind, VenueReportKind::Filled);
            assert_eq!(result.qty.to_canonical(), "0.2");
            assert_eq!(result.fee, cash("0.0202"));
        }
        for report in &out {
            audit.apply_report(report, &now, &mono).unwrap();
        }
        publish(
            lane,
            &format!("reply-{}", step.stage),
            Json::array(out.iter().map(VenueReport::to_json).collect()),
        );
        let settled = wait_for(lane, &format!("settled-{}", step.stage), || {
            child.0.try_wait().unwrap().is_none()
        });
        assert_eq!(
            &encoded(&audit.drain_events()),
            settled.get("events").unwrap()
        );
        assert_eq!(append(&mut socket, step.epoch, at, &settled), step.after);
        let after = restored(cfg, opening, checkpoint);
        assert_eq!(
            after.recovery_image().unwrap(),
            audit.recovery_image().unwrap()
        );
        assert_eq!(
            &after.recovery_image().unwrap(),
            settled.get("image").unwrap()
        );
        let epochs = read_back(cfg);
        assert_eq!(&epochs[..retained.len()], retained.as_slice());
        assert_eq!(epochs.len(), step.epoch as usize);
        retained = epochs;
        assert!(after.orders().all(|(_, o)| !after.order_obligation_open(o)));
        if step.side == Side::Buy {
            check_totals(&after, venue, "1", "1599.90", "0.10");
            kill_owner(child);
            assert!(!lane.join("ack-next-c").exists());
        } else {
            publish(
                lane,
                "ack-next-b",
                Json::str(after.last_event_id().unwrap().hex()),
            );
            assert!(child.0.wait().unwrap().success());
        }
        eprintln!("T4_STEP {} input={} before={} predecessor={} accepted={} samples={} end={} owner_ack={}",
            step.strategy,current.source_sequence,step.before,proposal.predecessor_revision,actor.2.accepted_cursor,
            actor.2.samples,after.seq(),step.side==Side::Sell);
        drop(socket);
        drop(journal);
    }
    assert_eq!(
        (calls, venue.seen_client_orders.len(), venue.trades.len()),
        (2, 4, 3)
    );
    for _ in 0..2 {
        let final_core = restored(cfg, opening, checkpoint);
        assert_eq!(final_core.seq(), 28);
        assert_eq!(read_back(cfg), retained);
        check_totals(&final_core, venue, "0.8", "1620.0798", "0.1202");
        for (name, cash_free, base_free, fees) in [
            ("a", "319.92", "0.8", "0.08"),
            ("b", "400.1598", "0", "0.0402"),
            ("c", "400", "0", "0"),
            ("limit", "500", "0", "0"),
        ] {
            let book = final_core
                .ledger()
                .strategy(&StrategyId::new(name).unwrap())
                .unwrap();
            assert_eq!(book.assets.balance(&venue.quote).free, cash(cash_free));
            assert_eq!(book.assets.balance(&venue.base).free, cash(base_free));
            assert_eq!(book.fees_paid, cash(fees));
        }
    }
    let all = retained
        .into_iter()
        .flat_map(|e| e.events)
        .collect::<Vec<_>>();
    let oracle_core = restored(cfg, opening, checkpoint);
    eprintln!(
        "T4_PATH {}",
        economic_path(&all, &worker_data, &oracle_core).hex()
    );
    let projection = Json::object()
        .set(
            "ledger",
            Json::str(archive::projection(cfg, opening, checkpoint).hex()),
        )
        .set("workers", Json::array(worker_data));
    eprintln!("T4_FRESH calls={calls} orders=4 fills=3 sale_qty=0.2 cash=1620.0798 inventory=0.8 fees=0.1202 end=28 digest={}",Digest::of_json(&projection).hex());
}
