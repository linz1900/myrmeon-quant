use super::*;
use crate::polymarket::{clob::tests::{peer, request_head, respond}, market_outcomes, OutcomeAsset};
use crate::recovery::RecoveryOrderState;
use crate::service::prediction_startup::Startup;
use myrmeon_core::event::{TransportFact, TransportKind, VenueReport, VenueReportKind};
use myrmeon_core::ids::{AccountId, SendAttemptId};
use myrmeon_core::native_order::NativeOrder;
use std::net::TcpListener;
use std::time::Duration;

#[path = "prediction_capacity_tests.rs"]
mod capacity;

fn market(n: u64) -> Json {
    Json::object()
        .set("id", Json::str(n.to_string()))
        .set("version", Json::str("v2"))
        .set("conditionId", Json::str(format!("0x{n:064x}")))
        .set("outcomes", Json::str(r#"["Up","Down"]"#))
        .set("negRisk", Json::Bool(false))
        .set("positionIds", Json::array(vec![Json::str(n.to_string()), Json::str((n + 1).to_string())]))
}

fn row(n: u64) -> Json {
    Json::object()
        .set("market", market(n))
        .set("asset_id", Json::str(n.to_string()))
        .set("tick_size", Json::str("0.001"))
        .set("fee_upper_bps", Json::int(500))
}

fn fixture() -> ServiceConfig {
    let static_a = &market_outcomes(&market(256)).unwrap()[0];
    let mut c = service_config("a1", "synthetic", static_a.instrument.as_str());
    c.mode = Mode::LiveControlled;
    c.base = c.instrument.clone();
    c.product = Product::PredictionClaim;
    c.venue_name = "polymarket".into();
    c.quote = "pUSD".into();
    c.opening_book = Some(OpeningBook::DeskTickets);
    c.fee_bps = Bps(500);
    c.limits.min_order_notional = Cash::from_raw(1);
    c.balances = vec![("pUSD".into(), Cash::parse("100").unwrap())];
    c.allocations = vec![("desk-tickets".into(), "pUSD".into(), Cash::parse("100").unwrap())];
    c.polymarket = Some(Json::object().set("claims", Json::array(vec![row(256)])));
    c.status_file = std::env::temp_dir().join(format!("pm-a1-{}-{}", std::process::id(), jsonutil::now_ns())).join("status.json");
    c
}

fn opening(c: &ServiceConfig) -> EconomicCore {
    let mut core = configured_core(c, &TimelineId::new(&c.timeline).unwrap()).unwrap();
    install_opening_state(c, &mut core).unwrap();
    core
}

fn register(core: &mut EconomicCore, b: &OutcomeAsset, spec: Json) {
    let time = LogicalTime::new(TimelineId::new(TIMELINE).unwrap(), 1);
    core.register_personal_market(&b.instrument, &spec, &time, &MonoTime::new("a1", 1)).unwrap();
}

fn accept(core: &mut EconomicCore, claim: &OutcomeAsset, strategy: &str, n: u64, kind: &str) {
    accepted_hash(core, claim, strategy, n, kind, format!("0x{n:064x}"));
}

fn accepted_hash(core: &mut EconomicCore, claim: &OutcomeAsset, strategy: &str, n: u64, kind: &str, hash: String) {
    let timeline = TimelineId::new(TIMELINE).unwrap();
    let run = core.config().logical_run.clone();
    let owner = StrategyId::new(strategy).unwrap();
    let trigger = TriggerKey {
        mode: Mode::LiveControlled, logical_run: run.clone(),
        scope: ScopeId::new("pm-registry").unwrap(), schedule_digest: Digest::of(b"pm-registry"),
        channel: ChannelId::new("book").unwrap(), canonical_occurrence_key: n.to_string(),
    };
    let key = DecisionKey {
        strategy_id: owner.clone(), strategy_version: "1".into(), trigger_digest: trigger.digest(),
        predecessor_revision: 0, decision_slot: DecisionSlot(1),
    };
    let price = Price::parse(if kind == "GTC" {"0.001"} else {"0.50"}).unwrap();
    let qty = Qty::parse("5").unwrap();
    let venue = VenueId::new("polymarket").unwrap();
    let cut = cut_ref("pm-registry", n, &timeline).unwrap();
    let logical = cut.logical_time.clone();
    let mono = MonoTime::new("a1", 100 + n as i64);
    let action = Action::PlaceNative {
        venue: venue.clone(), instrument: claim.instrument.clone(), product: Product::PredictionClaim,
        side: Side::Buy, price, qty: if kind == "GTC" {qty} else {Qty::ZERO},
        total_pusd: (kind != "GTC").then(|| Cash::parse("5.25").unwrap()), reduce_only: false,
        native_order: NativeOrder {order_type:kind.into(), ..Default::default()},
    };
    let proposal = proposal_for(key, trigger, cut, owner, run, 1, 0, vec![action]);
    let order = if strategy == "desk-tickets" {
        let id = format!("ticket-{n}");
        let terms = Json::parse(r#"{
            "schema":"myrmeon-order-request/2","account_scope":"synthetic","book":"personal",
            "origin":"PERSONAL","authorization_generation":1,"policy_version":1,
            "wait_policy":"UNTIL_DEADLINE","deadline_ns":"60000000000"}"#).unwrap()
            .set("request_id", Json::str(&id))
            .set("order", Json::parse(r#"{"venue":"polymarket","product":"PREDICTION_CLAIM",
                "side":"BUY","order_type":"GTC","quantity_kind":"SHARES","quantity":"5",
                "price":"0.001","max_order":"5","fee_upper_bps":500}"#).unwrap()
                .set("instrument", Json::str(claim.instrument.as_str())));
        let proof = Json::object().set("request_id", Json::str(&id))
            .set("terms_sha256", Json::str(Digest::of_json(&terms).hex()));
        core.submit_personal_request(&terms, &proof, &logical, &mono).unwrap();
        core.admit_personal_request(&id, &StrategyId::new(strategy).unwrap(), 1, price,
            &Default::default(), &logical, &mono).unwrap().unwrap()
    } else {
        core.admit_at_trigger_deadline(&proposal, &logical, &mono, Some(price), 10_000)
            .unwrap().order_refs.remove(0)
    };
    let id = order.logical_order_id;
    let fact = TransportFact {
        writer_id: "a1-controlled".into(), writer_sequence:n,
        attempt_id: SendAttemptId::derive(id, 1, 0), logical_order_id:id,
        kind: TransportKind::WriterStarted, wire_digest:Digest::of(b"a1"), clock:mono.clone(), causal_ref:None,
    };
    core.install_transport_fact(&fact, &logical, &mono).unwrap();
    if hash.is_empty() { return; } // Writer started, response lost before durable binding.
    let report = VenueReport {
        claim_position: None,
        venue, account:AccountId::new("synthetic").unwrap(), instrument:claim.instrument.clone(),
        venue_order_id:hash, client_order_id:order.client_order_id.as_str().into(),
        native_trade_id:None, kind:VenueReportKind::Accepted, qty:Qty::ZERO, price,
        gross_quote:None, fee:Cash::ZERO, fee_asset:AssetId::new("pUSD").unwrap(),
        time:logical.clone(), provenance:"controlled".into(),
    };
    core.apply_report(&report, &logical, &mono).unwrap();
}

fn controlled(c: &ServiceConfig, listener: &TcpListener) -> Json {
    c.polymarket.clone().unwrap()
        .set("addr", Json::str(listener.local_addr().unwrap().to_string()))
        .set("polygon_rpc_addr", Json::str("127.0.0.1:1"))
        .set("ca_der", Json::str(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/binance_fixture/ca.der")))
        .set("reconciliation_poll_ms", Json::int(15000))
}

fn observe(listener: TcpListener, claim: OutcomeAsset, kind: &'static str, order: u64,
           cycles: usize) -> thread::JoinHandle<()> {
    observe_range(listener, claim, kind, order, 0..cycles)
}

fn observe_range(listener: TcpListener, claim: OutcomeAsset, kind: &'static str, order: u64,
                 cycles: std::ops::Range<usize>) -> thread::JoinHandle<()> {
    listener.set_nonblocking(true).unwrap();
    thread::spawn(move || {
        let wallet = crate::polymarket::signing::eoa_address(&k256::ecdsa::SigningKey::from_slice(
            Digest::of(b"Myrmeon public Polymarket EOA vector 2026").as_bytes()).unwrap());
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        for cycle in cycles {
            // The initial full recovery checks history. A normal zero-fill
            // monitor can stop at the original order GET until size changes.
            for trade in [false, true] {
                if cycle > 0 && trade {continue;}
                let tcp = loop {
                    match listener.accept() {
                        Ok((socket, _)) => break socket,
                        Err(e) if e.kind()==std::io::ErrorKind::WouldBlock && std::time::Instant::now()<deadline => {
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(e) => panic!("expected original CLOB lookup: {e}"),
                    }
                };
                tcp.set_nonblocking(false).unwrap();
                let mut tls = peer(tcp);
                let head = request_head(&mut tls);
                let path = head.lines().next().unwrap();
                assert!(path.starts_with("GET "), "{path}");
                if trade {
                    assert!(path.starts_with("GET /data/trades?"), "{path}");
                    assert!(path.contains(&format!("market={}", claim.condition)));
                    respond(&mut tls, "200 OK", r#"{"data":[],"next_cursor":"LTE="}"#);
                } else {
                    assert!(path.starts_with(&format!("GET /data/order/0x{order:064x} ")), "{path}");
                    let row = Json::object()
                        .set("id", Json::str(format!("0x{order:064x}")))
                        .set("owner", Json::str("00000000-0000-0000-0000-000000000000"))
                        .set("maker_address", Json::str(format!("{wallet:#x}")))
                        .set("market", Json::str(&claim.condition))
                        .set("asset_id", Json::str(&claim.asset_id))
                        .set("side", Json::str("BUY"))
                        .set("order_type", Json::str(kind))
                        .set("original_size", Json::str("5"))
                        .set("price", Json::str("0.001"))
                        .set("expiration", Json::str("0"))
                        .set("size_matched", Json::str("0"))
                        .set("status", Json::str(if kind=="GTC" {"LIVE"} else {"CANCELED"}));
                    respond(&mut tls, "200 OK", &row.canonical_string());
                }
            }
        }
    })
}

#[test]
fn replayed_ticket_is_verified_before_both_readers_and_keeps_original_reserve() {
    let c = fixture();
    let b = market_outcomes(&market(512)).unwrap().remove(0);
    let mut core = opening(&c);
    register(&mut core, &b, row(512));
    accept(&mut core, &b, "desk-tickets", 2, "GTC");
    let events = core.drain_events();
    for _ in 0..2 {
        let mut replay = opening(&c);
        replay.replay_events(&events).unwrap();
        let mut tape = Startup::default();
        tape.validate_tape(&c, c.polymarket.as_ref().unwrap(), &replay).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let native = controlled(&c, &listener);
        let wire = observe(listener, b.clone(), "GTC", 2, 2);
        let mut startup = Startup::default();
        let report = startup.collect(&c, &native, &replay).unwrap();
        assert_eq!(report.orders[0].state, RecoveryOrderState::Open, "{:?}", report.orders[0].issue);
        assert_eq!(startup.diagnostics(), tape.diagnostics());
        assert!(report.evidence.account.is_none() && report.evidence.trades.is_empty() && report.evidence.terminals.is_empty());
        let venue = startup.take_client(&c, &native, &replay).unwrap().activate(Arc::new(|_| true)).unwrap();
        assert!(venue.resume_observations(&replay, &Default::default()).unwrap().is_empty());
        wire.join().unwrap();
        assert_eq!(replay.orders().next().unwrap().1.reserved_cash, Cash::parse("0.00525").unwrap());
        assert!(replay.drain_events().is_empty());
    }
}

#[test]
fn conflicting_ticket_cannot_replace_a_valid_lookup_or_activate_on_tape() {
    let c = fixture();
    let a = market_outcomes(&market(256)).unwrap().remove(0);
    let b = market_outcomes(&market(512)).unwrap().remove(0);
    let mut core = opening(&c);
    register(&mut core, &b, row(768));
    accept(&mut core, &b, "desk-tickets", 2, "GTC");
    accept(&mut core, &a, "desk-tickets", 3, "GTC");
    let mut replay = opening(&c);
    replay.replay_events(&core.drain_events()).unwrap();
    let mut tape = Startup::default();
    assert!(tape.validate_tape(&c, c.polymarket.as_ref().unwrap(), &replay).is_err());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let native = controlled(&c, &listener);
    let wire = observe(listener, a, "GTC", 3, 1);
    let mut startup = Startup::default();
    let report = startup.collect(&c, &native, &replay).unwrap();
    assert_eq!(report.orders.len(),2);
    assert!(report.orders.iter().any(|order| order.state == RecoveryOrderState::Conflict));
    assert!(report.orders.iter().any(|order| order.state == RecoveryOrderState::Open));
    assert_eq!(report.issues.len(),1);
    assert!(startup.take_client(&c, &native, &replay).is_err());
    wire.join().unwrap();
}

#[test]
fn missing_ticket_map_and_changed_account_scope_block_offline_proof() {
    let mut c = fixture();
    let b = market_outcomes(&market(512)).unwrap().remove(0);
    let mut core = opening(&c);
    register(&mut core, &b, row(512));
    c.opening_book = None;
    let native = c.polymarket.as_ref().unwrap();
    let mut tape = Startup::default();
    assert!(tape.validate_tape(&c, native, &core).is_err());
    let mut missing = c.clone();
    missing.spot_instruments.insert(b.instrument.to_string(), (b.instrument.to_string(), Default::default()));
    let unbound = opening(&missing);
    assert!(tape.validate_tape(&c, native, &unbound).unwrap_err().to_string().contains("missing replayed CLOB market"));
    assert!(tape.take_client(&c, native, &unbound).is_err());
}

#[test]
fn two_lost_responses_with_one_prepared_hash_block_before_lookup_and_on_resume() {
    disputed_preparations("");
}

#[test]
fn a_conflicting_durable_binding_cannot_hide_the_second_prepared_claim() {
    disputed_preparations(&format!("0x{}", "22".repeat(32)));
}

fn disputed_preparations(first_recorded: &str) {
    let c = fixture();
    let a = market_outcomes(&market(256)).unwrap().remove(0);
    let mut core = opening(&c);
    accepted_hash(&mut core, &a, "desk-tickets", 2, "GTC", first_recorded.to_owned());
    accepted_hash(&mut core, &a, "desk-tickets", 3, "GTC", String::new());
    let mut replay = opening(&c);
    replay.replay_events(&core.drain_events()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let native = controlled(&c, &listener).set("timeout_ms", Json::int(1000));
    let setup = Startup::default().take_client(&c, &native, &replay).unwrap()
        .activate(Arc::new(|_| true)).unwrap();
    for (_, entry) in replay.orders() {
        setup.save_recovery_candidate_for_test(entry, [17; 32]).unwrap();
    }
    drop(setup);
    let mut startup = Startup::default();
    let report = startup.collect(&c, &native, &replay).unwrap();
    let expected = format!("0x{}", "11".repeat(32));
    assert_eq!(report.orders.len(), 2);
    assert!(report.orders.iter().all(|o| o.state == RecoveryOrderState::Conflict
        && o.issue.as_deref().unwrap().contains("multiple clients claim")));
    assert_eq!(report.orders.iter().filter(|o| o.venue_order_id.as_deref() == Some(expected.as_str())).count(),
        if first_recorded.is_empty() { 2 } else { 1 });
    if !first_recorded.is_empty() {
        assert!(report.orders.iter().any(|o| o.venue_order_id.as_deref() == Some(first_recorded)));
    }
    assert!(report.evidence.terminals.is_empty() && report.evidence.trades.is_empty());
    let venue = startup.take_client(&c, &native, &replay).unwrap()
        .activate(Arc::new(|_| true)).unwrap();
    // Independent protection even if the caller lost the startup quarantine.
    assert_eq!(venue.resume_observations(&replay, &Default::default()).unwrap().len(), 2);
    listener.set_nonblocking(true).unwrap();
    assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    assert!(replay.drain_events().is_empty());
}

#[test]
fn disputed_startup_order_never_enters_a_point_monitor_but_its_sibling_does() {
    let c = fixture();
    let a = market_outcomes(&market(256)).unwrap().remove(0);
    let b = market_outcomes(&market(512)).unwrap().remove(0);
    let mut core = opening(&c);
    register(&mut core, &b, row(512));
    accept(&mut core, &b, "desk-tickets", 2, "GTC");
    accept(&mut core, &a, "desk-tickets", 3, "GTC");
    let mut replay = opening(&c);
    replay.replay_events(&core.drain_events()).unwrap();
    let disputed = replay.orders().find(|(_, o)| o.instrument == b.instrument)
        .unwrap().1.client_order_id.as_str().to_owned();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let native = controlled(&c, &listener);
    let wire = observe_range(listener, a, "GTC", 3, 1..2);
    let mut startup = Startup::default();
    startup.validate_tape(&c, &native, &replay).unwrap();
    let (tx, rx) = mpsc::channel();
    let venue = startup.take_client(&c, &native, &replay).unwrap()
        .activate(Arc::new(move |e| tx.send(e).is_ok())).unwrap();
    let blocked = [disputed.clone()].into_iter().collect();
    let pending = venue.resume_observations(&replay, &blocked).unwrap();
    assert_eq!(pending, vec![disputed.clone()]);
    assert!(matches!(rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        adapter::VenueAdapterEvent::Error {code,detail}
        if code=="POLYMARKET_RECOVERY_PENDING" && detail==disputed));
    wire.join().unwrap();
    assert!(replay.drain_events().is_empty());
}

#[test]
fn bad_hash_is_not_absent_and_does_not_erase_another_monitor() {
    let c = fixture();
    let a = market_outcomes(&market(256)).unwrap().remove(0);
    let b = market_outcomes(&market(512)).unwrap().remove(0);
    let mut core = opening(&c);
    register(&mut core, &b, row(512));
    accepted_hash(&mut core, &b, "desk-tickets", 2, "GTC", "not-a-hash".into());
    accept(&mut core, &a, "desk-tickets", 3, "GTC");
    let mut replay = opening(&c);
    replay.replay_events(&core.drain_events()).unwrap();
    let bad = replay.orders().find(|(_, o)| o.instrument == b.instrument).unwrap().1.client_order_id.as_str();
    let mut tape = Startup::default();
    assert!(tape.validate_tape(&c, c.polymarket.as_ref().unwrap(), &replay).is_err());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let native = controlled(&c, &listener);
    let wire = observe(listener, a, "GTC", 3, 2);
    let mut startup = Startup::default();
    let report = startup.collect(&c, &native, &replay).unwrap();
    assert_eq!(report.orders.len(), 2);
    assert!(report.orders.iter().any(|o| o.client_order_id==bad && o.state==RecoveryOrderState::Conflict));
    assert!(report.orders.iter().any(|o| o.state==RecoveryOrderState::Open));
    let (tx, rx) = mpsc::channel();
    let venue = startup.take_client(&c, &native, &replay).unwrap().activate(Arc::new(move |e| tx.send(e).is_ok())).unwrap();
    let pending = venue.resume_observations(&replay, &Default::default()).unwrap();
    assert_eq!(pending, vec![bad]);
    assert!(matches!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), adapter::VenueAdapterEvent::Error {code,detail}
        if code=="POLYMARKET_RECOVERY_PENDING" && detail==bad));
    wire.join().unwrap();
    let mut state = RestoreState {
        epoch: 2, personal_review_ready:false, held_orders:Default::default(), personal_liability_only:true, pending_cut:None, restore_complete:true, reason:PERSONAL_RECOVERY_REASON.into(),
        durable_prefix: replay.seq(), durable_digest:None, correction_end:replay.seq(),
        reconciled_in_memory:true, diagnostics:None, previous_writer:None, current_writer:None,
    };
    state.block_prediction_monitors(&pending);
    assert_eq!(state.recovery_status(), "BLOCKED");
    assert!(state.personal_liability_only && !state.restore_complete && !state.reconciled_in_memory);
    assert_eq!(state.diagnostics.unwrap().get("polymarket_pending_monitors"), Some(&Json::array(vec![Json::str(bad)])));
}


#[cfg(feature = "interval")]
fn rolling_authority(count: i64) -> Json {
    use serde_json::{json, Value};
    let mut plan: Value = serde_json::from_str(include_str!("../../../../examples/interval/series-paper.json")).unwrap();
    let mut plan = plan["calendar"]["template"].take();
    plan["sources"]["y"]["binding"] = json!("$outcome");
    let slot = json!({"strategy":"paired","plan":plan,"bindings":[],"time_in_force":"FAK","fee_bps":500,
        "tick":"0.01","step":"0.000001","min_qty":"5","max_price":"0.90","order_deadline_ns":1000000000});
    Json::parse(&json!({
        "mode":"LIVE_CONTROLLED","logical_run":"paired-sim",
        "domain":{"account":"synthetic","product":"PREDICTION_CLAIM","venue":"polymarket"},
        "venue":{"adapter":"POLYMARKET_NATIVE_LOOPBACK"},"balances":{"pUSD":"50"},
        "quote":"pUSD","market_sources":[],"controlled_discovery":"unused-local-fixture",
        "allocations":[{"asset":"pUSD","amount":"50","strategy":"paired"}],
        "order_deadline_ns":1000000000,"fee_bps":500,
        "series_authority":{"schema":"interval-series-authority/3","first_ns":300000000000i64,
            "period_ns":300000000000i64,"expires_at_ns":300000000000i64 * (count+1),"count":count,
            "family":"sample-","series_slug":"sample","resolution_source":"oracle",
            "max_spend_pusd":"15","outcome":"Up","template":slot,"alternate":{"outcome":"Down","template":slot}}
    }).to_string()).unwrap()
}

#[cfg(feature = "interval")]
fn rolling_proof(n: u64, slug: &str, begin: &str, end: &str) -> String {
    use serde_json::json;
    let condition = format!("0x{n:064x}");
    let up = n.to_string();
    let down = (n+1).to_string();
    json!({"gamma":{"id":up,"version":"v2","conditionId":condition,"slug":slug,
        "eventStartTime":begin,"endDate":end,"negRisk":false,
        "events":[{"slug":slug,"seriesSlug":"sample"}],"resolutionSource":"oracle",
        "outcomes":["Up","Down"],"positionIds":[up,down],"clobTokenIds":[up,down],
        "feesEnabled":true,"feeSchedule":{"rate":0.05,"exponent":1},"active":true,"closed":false,
        "enableOrderBook":true,"acceptingOrders":true,"resolutionStatus":"active"},
        "clob":{"v":"v2","c":condition,"ao":true,"mos":5,"mts":0.01,"fd":{"e":1,"to":true,"r":0.05},
        "t":[{"t":up,"o":"Up"},{"t":down,"o":"Down"}]}}).to_string()
}

#[cfg(feature = "interval")]
fn rolling_config(src: Json, first: &str) -> ServiceConfig {
    let full = crate::interval_rollover::authority::derive_window(&src, 0, first).unwrap();
    let mut c = fixture();
    c.logical_run = "paired-sim".into();
    c.rolling_source = Some(src);
    c.interval_paper = full.get("interval_paper").cloned();
    c.polymarket = full.get("venue").cloned();
    c.opening_book = None;
    c.allocations = vec![("paired".into(), "pUSD".into(), Cash::parse("50").unwrap())];
    let alt = market_outcomes(&market(256)).unwrap()[1].instrument.to_string();
    c.spot_instruments.insert(alt.clone(),(alt,BTreeSet::from(["paired".to_owned()])));
    c
}

#[cfg(feature = "interval")]
#[test]
fn rollover_replays_the_original_proof_before_lookup_without_discovery() {
    use crate::{interval_paper::Pin, interval_rollover::authority};
    let src = rolling_authority(2);
    let first = rolling_proof(256, "sample-300", "1970-01-01T00:05:00Z", "1970-01-01T00:10:00Z");
    let second = rolling_proof(512, "sample-600", "1970-01-01T00:10:00Z", "1970-01-01T00:15:00Z");
    let next = authority::derive_window(&src, 1, &second).unwrap();
    let pair = Pin::compile(next.get("interval_paper").unwrap(), "paired-sim").unwrap().rolling_pair().unwrap();
    let c = rolling_config(src, &first);
    let mut core = opening(&c);
    core.queue_discovered_pair(pair.clone(), second).unwrap();
    let logical = LogicalTime::new(TimelineId::new(TIMELINE).unwrap(), pair.start_ns);
    core.stage_interval_pair(&logical, &MonoTime::new("a1",1)).unwrap();
    let mut events = core.drain_events();
    core.acknowledge_interval_pair(events.last().unwrap()).unwrap();
    let b = market_outcomes(&market(512)).unwrap().remove(0);
    accept(&mut core, &b, "paired", 2, "FAK");
    events.extend(core.drain_events());
    for _ in 0..2 {
        let mut replay = opening(&c);
        replay.replay_events(&events).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let native = controlled(&c, &listener);
        let wire = observe(listener, b.clone(), "FAK", 2, 2);
        let mut startup = Startup::default();
        let report = startup.collect(&c, &native, &replay).unwrap();
        assert_eq!(report.orders[0].state, RecoveryOrderState::Terminal, "{:?}", report.orders[0].issue);
        assert_eq!(startup.diagnostics().unwrap().int_field("rolling_claims").unwrap(), 2);
        let venue = startup.take_client(&c, &native, &replay).unwrap().activate(Arc::new(|_| true)).unwrap();
        assert!(venue.resume_observations(&replay, &Default::default()).unwrap().is_empty());
        wire.join().unwrap();
    }
    let mut unverified = opening(&c);
    unverified.queue_discovered_pair(pair, first).unwrap();
    unverified.stage_interval_pair(&logical, &MonoTime::new("a1",1)).unwrap();
    let event = unverified.drain_events().remove(0);
    unverified.acknowledge_interval_pair(&event).unwrap();
    let mut startup = Startup::default();
    assert!(startup.validate_tape(&c, c.polymarket.as_ref().unwrap(), &unverified).is_err());
}
