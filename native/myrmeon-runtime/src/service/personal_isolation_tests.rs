//! Synthetic full-authority desk. No feature-only writer, network or real account.
//! The Service and Gateway paths exercised below are also built without fixture features.
use super::*;
use crate::gateway::{GatewayEvent, NotSentReason};
use std::sync::atomic::{AtomicBool, Ordering};

const WAIT: Duration = Duration::from_secs(5);

#[test]
fn personal_isolation_replays_inventory_before_requiring_a_matched_watch() {
    let six = Cash::parse("6").unwrap();
    let mut sim = Sim::fixture(false, Some((six, six)), true);
    let rt = &mut sim.rt;
    rt.config.allocations[0].0 = "desk-tickets".into();
    rt.config.inventory[0].0 = "desk-tickets".into();
    rt.config.execution_authorizations.clear();
    rt.config.execution_risk = Some(Json::object()
        .set("manual_operator", Json::str("private-operator"))
        .set("account_watch", Json::Bool(true)));
    rt.config.recovery = Some(Json::object());
    rt.config.opening_book = Some(OpeningBook::DeskTickets);
    let (domains, mut lanes, _) = install_lanes(std::slice::from_ref(&rt.config)).unwrap();
    rt.domains = domains;
    rt.risk_domain = lanes.pop().unwrap();
    rt.economic_restore_complete = false;
    rt.restore.restore_complete = false;
    rt.restore.personal_review_ready = false;
    rt.restore.epoch = 2;
    rt.restore.reason = "VENUE_RECONCILIATION_INCOMPLETE".into();
    rt.restore.durable_digest = Some(Digest::of(b"verified-prefix").hex());
    rt.restore.diagnostics = Some(Json::object().set("order_scoped_recheck", Json::Bool(true)));
    assert!(order_isolation::candidate(&rt.config, &rt.restore));
    observe_with_cut(rt, "10000", Cash::parse("4").unwrap());
    await_match(rt);
    assert!(!rt.restore.personal_review_ready && !rt.economic_restore_complete);
    let status = rt.protection.status(rt);
    let pending = status.get("inventory").unwrap().get("rechecking").unwrap().as_array().unwrap();
    assert_eq!(pending, &[Json::str(rt.config.base.clone())]);
    assert!(sim.cancels.try_recv().is_err());
    sim.rt.gateway.shutdown();
}

struct Peer {
    first_order: AtomicBool,
    ready: mpsc::Sender<()>,
    resume: Mutex<mpsc::Receiver<()>>,
    written: mpsc::Sender<String>,
}

impl VenueTransport for Peer {
    fn endpoint(&self) -> String {
        "memory".into()
    }

    fn send_order(&self, message: &Json, first: &mut FirstWrite<'_>) -> std::io::Result<()> {
        let old = self.first_order.swap(false, Ordering::AcqRel);
        if !old {
            self.ready.send(()).unwrap();
            self.resume.lock().unwrap().recv_timeout(WAIT).unwrap();
        }
        first(&mut || {
            self.written
                .send(message.str_field("logical_order_id").unwrap().into())
                .unwrap();
            Ok(1)
        })?;
        if old {
            return Err(std::io::ErrorKind::ConnectionReset.into());
        }
        // Model native HTTP separating the first positive byte from the remainder.
        self.ready.send(()).unwrap();
        self.resume.lock().unwrap().recv_timeout(WAIT).unwrap();
        first(&mut || Ok(1))?;
        Ok(())
    }
}

fn request(rt: &mut Runtime, id: &str) -> Json {
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let terms = Json::parse(
        r#"{
        "schema":"myrmeon-order-request/2","account_scope":"synthetic",
        "book":"personal","origin":"PERSONAL","authorization_generation":1,
        "policy_version":1,"wait_policy":"NO_WAIT",
        "order":{"venue":"polymarket","product":"PREDICTION_CLAIM",
        "instrument":"synthetic-outcome","side":"BUY","order_type":"GTC",
        "quantity_kind":"SHARES","quantity":"2","price":"0.5","fee_upper_bps":1000}
    }"#,
    )
    .unwrap()
    .set("request_id", Json::str(id))
    .set(
        "deadline_ns",
        Json::str((logical.ticks_ns + 1_000_000_000).to_string()),
    );
    let message = |op: &str| {
        Json::object()
            .set("principal", Json::str("private-operator"))
            .set(
                "request",
                Json::object()
                    .set("operation", Json::str(op))
                    .set("request_id", Json::str(id))
                    .set("terms", terms.clone())
                    .set("review_sha256", Json::str(Digest::of_json(&terms).hex())),
            )
    };
    let review = personal::dispatch(rt, &message("PREVIEW")).unwrap();
    assert_eq!(review.str_field("verdict"), Ok("READY"), "{review:?}");
    message("SUBMIT")
}

fn issue(sim: &mut Sim, msg: &Json, id: &str, case: &str) -> ApprovedOrderRef {
    personal::dispatch(&mut sim.rt, msg).unwrap();
    sim.ack();
    personal::advance(&mut sim.rt);
    let order = sim.rt.core().personal_order_ref(id).unwrap().clone();
    assert!(personal_gateway::drain_pending(&sim.rt));
    if case == "generation_before_ack" {
        sim.rt.gateway.set_auth_generation(order.auth_generation + 1);
    } else if case == "stop_and_resume_before_ack" {
        sim.rt.gateway.stop();
        sim.rt.gateway.resume();
    }
    sim.ack();
    assert!(!personal_gateway::drain_pending(&sim.rt));
    order
}

#[cfg(feature = "polymarket-native")]
#[test]
fn order_isolation_funding_retry_requires_same_replay_and_never_resumes() {
    let mut sim = Sim::fixture(false, None, true);
    let rt = &mut sim.rt;
    rt.config.opening_book = Some(OpeningBook::DeskTickets);
    rt.config.recovery = Some(Json::object());
    rt.capital_owner = Some(capital::Owner::new(
        String::new(),
        mpsc::channel().0,
        false,
        None,
        None,
        None,
    ));
    rt.economic_restore_complete = true;
    rt.restore.epoch = 3;
    rt.stopped = true;
    assert!(capital::needs_funding_check(rt));
    let authority = rt.core().auth_generation();
    let before = rt.gateway.is_stopped();
    for (epoch, success, outstanding) in [(3, false, true), (2, true, true), (3, true, false)] {
        let cut = recovery_review::Cut::capture(rt.core(), epoch);
        rt.recovery_review.completed_funding(cut, success);
        recovery_review::poll(rt);
        assert_eq!(capital::needs_funding_check(rt), outstanding);
        assert!(rt.stopped);
        assert_eq!(rt.gateway.is_stopped(), before);
        assert_eq!(rt.core().auth_generation(), authority);
    }
}

#[test]
fn personal_isolation_rechecks_unknown_and_preserves_the_old_hold() {
    for case in [
        "active",
        "retained",
        "mutation",
        "pending_report",
        "stop",
        "stop_after_prefix",
        "stop_and_resume_before_ack",
        "generation_before_ack",
        "expired_proof",
    ] {
        let mut sim = Sim::fixture(false, None, true);
        let rt = &mut sim.rt;
        rt.config.allocations[0].0 = "desk-tickets".into();
        rt.config.limits.price_band_bps = None;
        rt.config.execution_authorizations.clear();
        rt.config.execution_risk = Some(
            Json::object()
                .set("manual_operator", Json::str("private-operator"))
                .set("account_watch", Json::Bool(true)),
        );
        rt.config.recovery = Some(Json::object());
        // Start at the already authorized desk, without running an installer or
        // asserting that this fixture proves venue credentials or native recovery.
        rt.config.opening_book = Some(OpeningBook::DeskTickets);
        let (domains, mut lanes, _) = install_lanes(std::slice::from_ref(&rt.config)).unwrap();
        rt.domains = domains;
        rt.risk_domain = lanes.pop().unwrap();
        rt.capital_owner = Some(capital::Owner::new(
            String::new(),
            mpsc::channel().0,
            true,
            None,
            None,
            None,
        ));
        rt.gateway.shutdown();
        let (ready, parked) = mpsc::channel();
        let (resume, release) = mpsc::channel();
        let (written, writes) = mpsc::channel();
        let (tx, events) = mpsc::channel();
        rt.gateway = GatewayWriter::spawn(
            GatewayWriterConfig::new("sim", rt.config.mode, rt.config.account.clone(), "memory")
                .with_risk_domain(rt.risk_domain.clone())
                .with_authorized_strategies(["desk-tickets".to_owned()]),
            Arc::new(Peer {
                first_order: AtomicBool::new(true),
                ready,
                resume: Mutex::new(release),
                written,
            }),
            rt.authority.clone(),
            Box::new(move |event| {
                let _ = tx.send(event);
            }),
        );
        observe_with_cut(rt, "10000", Cash::ZERO);
        await_match(rt);
        let prior = request(rt, "ambiguous");
        let old = issue(&mut sim, &prior, "ambiguous", "initial");
        assert_eq!(
            writes.recv_timeout(WAIT).unwrap(),
            old.logical_order_id.hex()
        );
        loop {
            let GatewayEvent::Fact(fact) = events.recv_timeout(WAIT).unwrap() else {
                continue;
            };
            let rt = &mut sim.rt;
            let mono = rt.authority.now();
            let logical = rt.visible_time(&mono, None);
            rt.domains
                .route_transport_fact(&fact, &logical, &mono)
                .unwrap();
            flush_core_events(rt);
            capital::refresh_risk_fence(rt);
            if fact.kind == TransportKind::PossiblySent {
                rt.gateway.record_capital_attempt_observed(fact.attempt_id);
            }
            while sim.rt.journal_awaiting_ack.is_some() {
                sim.ack();
            }
            if fact.kind == TransportKind::PossiblySent {
                break;
            }
        }
        let rt = &mut sim.rt;
        assert!(rt.core().capital_domain_uncertain());
        let before = rt
            .core()
            .order(&old.logical_order_id)
            .unwrap()
            .reserved_cash;
        assert!(before.is_positive());
        if case == "retained" {
            rt.economic_restore_complete = false;
            rt.restore.personal_review_ready = true;
            rt.restore
                .held_orders
                .insert(old.client_order_id.as_str().to_owned());
        }
        let next = request(rt, "independent");
        if matches!(case, "retained" | "active") {
            let terms = next.get("request").unwrap().get("terms").unwrap();
            for (price, expected) in [
                ("0.5", "POTENTIAL_SELF_MATCH"),
                ("0.6", "CLAIM_FIFO_PREDECESSOR_UNRESOLVED"),
            ] {
                let sale = terms.get("order").unwrap().clone()
                    .set("side", Json::str("SELL")).set("price", Json::str(price));
                let request = Json::object().set("operation", Json::str("PREVIEW"))
                    .set("request_id", Json::str("independent"))
                    .set("terms", terms.clone().set("order", sale));
                let review = personal::dispatch(rt, &command(2, request)).unwrap();
                assert_eq!(review.str_field("reason"), Ok(expected), "{review:?}");
                assert_eq!(review.bool_field("allowed"), Ok(false));
                assert!(!personal_gateway::drain_pending(rt));
                assert!(writes.try_recv().is_err());
            }
        }
        let order = issue(&mut sim, &next, "independent", case);
        let rt = &mut sim.rt;
        if matches!(case, "stop_and_resume_before_ack" | "generation_before_ack") {
            let state = personal_gateway::status(rt, "independent").unwrap();
            assert_eq!(state.str_field("state"), Ok("PROVEN_NOT_SENT"));
            assert_eq!(rt.gateway.attempted_count(), 1);
            assert!(writes.try_recv().is_err());
            assert_eq!(
                rt.core()
                    .order(&old.logical_order_id)
                    .unwrap()
                    .reserved_cash,
                before
            );
            continue;
        }
        assert!(
            parked.recv_timeout(WAIT).is_ok(),
            "{case}: {:?}",
            personal_gateway::status(rt, "independent")
        );
        match case {
            "active" => {
                // A double click must neither duplicate nor retire the approved placement.
                personal::dispatch(rt, &prior).unwrap();
                personal::dispatch(rt, &next).unwrap();
                assert!(!personal_gateway::drain_pending(rt));
            }
            "mutation" => rt.gateway.invalidate_independent_spot(),
            "pending_report" => assert!(rt.shutdown.delivery.reports(vec![()], |_| true)),
            "stop" => {
                rt.gateway.stop();
            }
            "expired_proof" => rt.gateway.set_risk_fence(Default::default()),
            _ => {}
        }
        resume.send(()).unwrap();
        let GatewayEvent::Fact(fact) = events.recv_timeout(WAIT).unwrap() else {
            panic!("missing writer result")
        };
        assert_eq!(fact.logical_order_id, order.logical_order_id);
        if matches!(case, "active" | "retained" | "stop_after_prefix") {
            assert_eq!(fact.kind, TransportKind::WriterStarted, "{case}");
            assert_eq!(
                writes.recv_timeout(WAIT).unwrap(),
                order.logical_order_id.hex()
            );
            parked.recv_timeout(WAIT).unwrap();
            rt.gateway.invalidate_independent_spot();
            let mono = rt.authority.now();
            let logical = rt.visible_time(&mono, None);
            rt.domains
                .route_transport_fact(&fact, &logical, &mono)
                .unwrap();
            flush_core_events(rt);
            if case == "stop_after_prefix" {
                rt.gateway.stop();
            }
            resume.send(()).unwrap();
            let GatewayEvent::Fact(end) = events.recv_timeout(WAIT).unwrap() else {
                panic!("missing outcome")
            };
            let outcome = if case == "stop_after_prefix" {
                TransportKind::PossiblySent
            } else {
                TransportKind::HandedOff
            };
            assert_eq!(end.kind, outcome, "{case}");
            personal::dispatch(rt, &prior).unwrap();
            personal::dispatch(rt, &next).unwrap();
            personal::advance(rt);
            assert!(!personal_gateway::drain_pending(rt));
            assert_eq!(rt.gateway.attempted_count(), 2);
        } else {
            assert_eq!(fact.kind, TransportKind::ProvenNotSent, "{case}");
            let reason = if case == "stop" {
                NotSentReason::StopClosed
            } else {
                NotSentReason::RiskRestricted
            };
            assert_eq!(fact.wire_digest, reason.wire_digest(), "{case}");
        }
        assert!(writes.try_recv().is_err());
        assert_eq!(
            rt.core()
                .order(&old.logical_order_id)
                .unwrap()
                .reserved_cash,
            before
        );
        assert_eq!(
            personal_gateway::status(rt, "ambiguous")
                .unwrap()
                .str_field("state"),
            Ok("UNKNOWN")
        );
        if case == "retained" {
            // An ACK in OMS history cannot clear an outstanding recovery hold.
            let mono = rt.authority.now();
            let logical = rt.visible_time(&mono, None);
            let report = VenueReport {
                claim_position: None,
                kind: VenueReportKind::Accepted,
                venue: old.venue.clone(),
                account: AccountId::new(&rt.config.account).unwrap(),
                instrument: old.instrument.clone(),
                venue_order_id: EXIT_CLAIM_HASH.into(),
                client_order_id: old.client_order_id.as_str().into(),
                native_trade_id: None,
                qty: Qty::ZERO,
                price: old.price,
                gross_quote: None,
                fee: Cash::ZERO,
                fee_asset: AssetId::new(&rt.config.quote).unwrap(),
                time: logical,
                provenance: "sim".into(),
            };
            apply_sale_report(rt, report);
            let entry = rt.core().order(&old.logical_order_id).unwrap();
            assert_eq!(entry.state.as_str(), "ACKED");
            let state = personal_gateway::status(rt, "ambiguous").unwrap();
            assert_eq!(state.str_field("state"), Ok("UNKNOWN"));
            assert!(state.get("actions").unwrap().as_array().unwrap().is_empty());
            let row = &state.get("orders").unwrap().as_array().unwrap()[0];
            assert_eq!(row.str_field("state"), Ok("UNKNOWN"));
            assert_eq!(row.bool_field("cancelable"), Ok(false));
            assert_eq!(row.str_field("venue_order_id"), Ok(EXIT_CLAIM_HASH));
            let cancel = command(
                1,
                Json::object()
                    .set("operation", Json::str("CANCEL"))
                    .set("request_id", Json::str("ambiguous"))
                    .set("order", row.get("id").unwrap().clone())
                    .set("order_revision", row.get("revision").unwrap().clone()),
            );
            assert!(personal_gateway::cancel(rt, &cancel).is_err());
            assert!(rt.operator_cancel.is_none());
        }
    }
}

#[test]
fn order_isolation_first_write_rechecks_new_missing_predecessor() {
    let mut sim = Sim::new(false);
    resting_order_with_id(&mut sim, EXIT_CLAIM_HASH);
    let rt = &mut sim.rt;
    let proposal = resting_claim(rt, 1, Side::Buy);
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let deadline = mono.ticks_ns + rt.config.order_deadline_ns;
    let receipt = rt.core_mut().admit_at_trigger_deadline(
        &proposal, &logical, &mono, Some(Price::parse("0.5").unwrap()), deadline,
    ).unwrap();
    let mut queued = receipt.order_refs[0].clone();
    let core = rt.core();
    let old = core.active_orders().find(|o| o.id != queued.logical_order_id).unwrap();
    let mut fence = crate::account_watch::Fence::default();
    queued.side = Side::Sell;
    queued.price = Price::parse("0.6").unwrap();
    assert!(!fence.order(&queued, mono.ticks_ns));
    let missing = BTreeSet::from([old.client_order_id.as_str().to_owned()]);
    fence.predecessors = core.placement_predecessors(&missing).collect();
    assert!(fence.order(&queued, mono.ticks_ns), "same book FIFO");
    queued.strategy_instance = StrategyId::new("other").unwrap();
    assert!(!fence.order(&queued, mono.ticks_ns), "independent noncrossing book");
    queued.price = old.price;
    assert!(fence.order(&queued, mono.ticks_ns), "crossing across owners");
    queued.instrument = InstrumentId::new("other-claim").unwrap();
    assert!(!fence.order(&queued, mono.ticks_ns), "other instrument");
    assert!(!fence.order(&receipt.order_refs[0], mono.ticks_ns), "same side");
    sim.rt.gateway.shutdown();
}

#[test]
fn order_isolation_full_hold_requires_current_identity_without_reflection() {
    use crate::account_watch as aw;

    let mut sim = Sim::new(false);
    resting_order_with_id(&mut sim, EXIT_CLAIM_HASH);
    let core = sim.rt.core();
    let order = core.active_orders().next().unwrap();
    let quote = &core.config().quote;
    let total = core.spendable_cash(&order.strategy).unwrap().checked_add(order.reserved_cash).unwrap();
    let key = (CLAIM.to_owned(), EXIT_CLAIM_HASH.to_owned());
    let stamp = aw::ResourceStamp {
        epoch: 1, generation: core.auth_generation(), start_sequence: 1,
        end_sequence: 1, observed_ns: 1, valid_until_ns: 100, observed_wall_ns: 1,
    };
    for case in ["retained", "missing_detail", "changed_cumulative", "previously_seen",
        "missing_binding", "changed_kind", "changed_price", "changed_token",
        "pending", "detail_ahead", "prior_detail", "pending_execution", "contradiction", "over_limit"] {
        let mut snap = Snapshot::default();
        snap.pm_orders_observed = true;
        snap.balance("pUSD", total, Cash::ZERO).unwrap();
        snap.balance(CLAIM, Cash::ZERO, Cash::ZERO).unwrap();
        snap.derive_spot_available().unwrap();
        snap.pm_cut = Some(aw::BalanceCut {
            wallet: "0x00000000000000000000000000000000000000aa".into(),
            chain_id: 137, block_number: 100, block_hash: format!("0x{:064x}", 100),
            claims: BTreeMap::from([(CLAIM.to_owned(), "123".to_owned())]),
        });
        let row = Json::object()
            .set("id", Json::str(&key.1)).set("side", Json::str("BUY"))
            .set("status", Json::str("LIVE")).set("original_size", Json::str("10"))
            .set("asset_id", Json::str(if case == "changed_token" { "321" } else { "123" }))
            .set("order_type", Json::str(if case == "changed_kind" { "GTD" } else { "GTC" }))
            .set("size_matched", Json::str(match case {
                "changed_cumulative" => "1", "over_limit" => "11", _ => "0",
            }))
            .set("price", Json::str(if case == "changed_price" { "0.6" } else { "0.5" }));
        snap.pm_open_order(CLAIM, &key.1, &row).unwrap();
        if case != "missing_binding" {
            snap.pm_full_hold.insert(key.clone());
        }
        if case == "pending_execution" { snap.pm_pending_execution.insert(key.clone()); }
        if case == "prior_detail" {
            snap.pm_prior_detail_qty.insert(key.clone(), Cash::parse("1").unwrap());
        }
        if matches!(case, "pending" | "previously_seen") {
            snap.pm_pending.insert(key.clone(), snap.pm_terms[&key].clone());
        }
        if case == "previously_seen" {
            snap.orders.remove(&key);
            snap.pm_terms.remove(&key);
            snap.pm_rows.remove(&key);
            snap.pm_filled.remove(&key);
        } else if case != "missing_detail" {
            snap.pm_own_verified.insert(key.clone(),
                match case {
                    "detail_ahead" => Some(Cash::parse("1").unwrap()),
                    "contradiction" => Some(Cash::parse("11").unwrap()),
                    _ => None,
                });
        }
        let inputs = aw::resource_inputs(None, &Default::default(), core, &snap,
            &stamp, &Default::default(), None).unwrap();
        assert!(inputs.baseline.is_empty() && inputs.newly_reflected.is_empty());
        assert!(!snap.pm_consistent(&key));
        let view = aw::ObservedShortages::default().observe(
            stamp.clone(), &snap, &inputs, 2, core.auth_generation()).unwrap();
        let bounded = matches!(case, "retained" | "missing_detail" | "changed_cumulative"
            | "detail_ahead" | "prior_detail" | "pending_execution" | "previously_seen");
        assert_eq!(view.ceiling_for_new(&order.strategy, quote),
            bounded.then(|| total.checked_sub(order.reserved_cash).unwrap()), "{case}");
        if bounded {
            let missing = &inputs.unconfirmed_clients;
            assert_eq!(core.placement_dependency(&order.strategy, &order.instrument,
                Side::Buy, order.price, order.native_order.as_ref(), missing), None);
            assert_eq!(core.placement_dependency(&order.strategy, &order.instrument,
                Side::Sell, Price::parse("0.6").unwrap(), order.native_order.as_ref(), missing),
                matches!(case, "changed_cumulative" | "detail_ahead" | "prior_detail" | "pending_execution" | "previously_seen")
                    .then_some("CLAIM_FIFO_PREDECESSOR_UNRESOLVED"));
        }
    }
}

#[test]
fn order_isolation_worker_keeps_original_contract_and_lease() {
    let (mut sim, _, grant) = desk_setup_product(Mode::LiveControlled, Product::PredictionClaim);
    let rt = &mut sim.rt;
    rt.config.limits.price_band_bps = None;
    rt.config.execution_risk = Some(
        Json::object()
            .set("manual_operator", Json::str("private-operator"))
            .set("account_watch", Json::Bool(true)),
    );
    rt.config.recovery = Some(Json::object());
    rt.config.opening_book = Some(OpeningBook::DeskTickets);
    rt.gateway.shutdown();
    let (ready, parked) = mpsc::channel();
    let (resume, release) = mpsc::channel();
    let (written, writes) = mpsc::channel();
    let (tx, events) = mpsc::channel();
    rt.gateway = GatewayWriter::spawn(
        GatewayWriterConfig::new("sim", rt.config.mode, rt.config.account.clone(), "memory")
            .with_risk_domain(rt.risk_domain.clone())
            .with_authorized_strategies([
                "desk-tickets".to_owned(),
                "A".to_owned(),
                "B".to_owned(),
            ]),
        Arc::new(Peer {
            first_order: AtomicBool::new(true),
            ready,
            resume: Mutex::new(release),
            written,
        }),
        rt.authority.clone(),
        Box::new(move |event| {
            let _ = tx.send(event);
        }),
    );
    observe_with_cut(rt, "10000", Cash::ZERO);
    await_match(rt);
    propose(rt, grant);
    sim.ack();
    for name in ["A", "B"] {
        let allocation = desk_allocation("40")
            .set("command_id", Json::str(format!("allocate-{name}")))
            .set("allocation_id", Json::str(name))
            .set("strategy_id", Json::str(name));
        propose(&mut sim.rt, allocation);
        sim.ack();
        let activate = desk_activation(name, &format!("contract-{name}"))
            .set("command_id", Json::str(format!("activate-{name}")));
        let spec = Json::object().set("instrument", Json::str(CLAIM));
        let contract = activate
            .get("contract")
            .unwrap()
            .clone()
            .set("config_digest", Json::str(Digest::of_json(&spec).hex()))
            .set("definition", spec);
        propose(&mut sim.rt, activate.set("contract", contract));
        sim.ack();
    }
    let a = StrategyId::new("A").unwrap();
    let b = StrategyId::new("B").unwrap();
    let lease_a = capital::simulate_attached_worker(&mut sim.rt, a.clone(), 10);
    let lease_b = capital::simulate_attached_worker(&mut sim.rt, b.clone(), 20);
    let place = |rt: &mut Runtime, owner: &StrategyId, slot: u32| {
        let mut p = resting_claim(rt, slot, Side::Buy);
        p.strategy_instance = owner.clone();
        p.decision_key.strategy_id = owner.clone();
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        let receipt = rt
            .core_mut()
            .admit_at_trigger_deadline(
                &p,
                &logical,
                &mono,
                Some(Price::parse("0.5").unwrap()),
                mono.ticks_ns + 5_000_000_000,
            )
            .unwrap();
        assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
        receipt.order_refs[0].clone()
    };
    let first = place(&mut sim.rt, &a, 21);
    flush_core_events(&mut sim.rt);
    sim.ack();
    let now = sim.rt.authority.now().ticks_ns;
    submit_placement_with_capital(&mut sim.rt, &first, None, now, Some(lease_a));
    assert_eq!(
        writes.recv_timeout(WAIT).unwrap(),
        first.logical_order_id.hex()
    );
    loop {
        let GatewayEvent::Fact(fact) = events.recv_timeout(WAIT).unwrap() else {
            continue;
        };
        let rt = &mut sim.rt;
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        rt.domains
            .route_transport_fact(&fact, &logical, &mono)
            .unwrap();
        flush_core_events(rt);
        capital::refresh_risk_fence(rt);
        if fact.kind == TransportKind::PossiblySent {
            rt.gateway.record_capital_attempt_observed(fact.attempt_id);
        }
        while sim.rt.journal_awaiting_ack.is_some() {
            sim.ack();
        }
        if fact.kind == TransportKind::PossiblySent {
            break;
        }
    }
    let rt = &mut sim.rt;
    let held = rt
        .core()
        .order(&first.logical_order_id)
        .unwrap()
        .reserved_cash;
    assert!(held.is_positive());
    assert!(rt.core().capital_domain_uncertain());
    // The original grant may place a distinct order. It still cannot use
    // another session, retry the earlier request or reclaim its reservation.
    assert_eq!(capital::placement_lease(rt, &a, 10), Some(lease_a));
    assert_eq!(capital::placement_lease(rt, &a, 20), None);
    assert_eq!(capital::placement_lease(rt, &b, 10), None);
    assert_eq!(capital::placement_lease(rt, &b, 20), Some(lease_b));
    let second = place(rt, &b, 22);
    order_isolation::queue(rt, 20, &second, None, lease_b);
    flush_core_events(rt);
    assert!(writes.try_recv().is_err());
    sim.ack();
    parked.recv_timeout(WAIT).unwrap();
    resume.send(()).unwrap();
    assert_eq!(
        writes.recv_timeout(WAIT).unwrap(),
        second.logical_order_id.hex()
    );
    parked.recv_timeout(WAIT).unwrap();
    resume.send(()).unwrap();
    assert_eq!(
        sim.rt
            .core()
            .order(&first.logical_order_id)
            .unwrap()
            .reserved_cash,
        held
    );
    assert!(writes.try_recv().is_err());
}

#[cfg(feature = "polymarket-native")]
#[test]
fn recovery_review_history_replays_only_proved_dependencies_and_waits_for_release_ack() {
    use recovery_review::{Cut, Failure};
    let mut sim = Sim::fixture(false, None, true);
    let rt = &mut sim.rt;
    rt.config.opening_book = Some(OpeningBook::DeskTickets);
    rt.config.recovery = Some(Json::object());
    rt.economic_restore_complete = false;
    rt.restore.personal_review_ready = true;
    rt.restore.epoch = 3;
    rt.stopped = true;
    let generation = rt.core().auth_generation();
    let mut replay = rt.core().clone();
    let consume = |rt: &mut Runtime, result| {
        let cut = Cut::capture(rt.core(), rt.restore.epoch);
        rt.recovery_review.completed_history(cut, result);
        recovery_review::poll(rt);
    };
    let pending = || Failure::read("CHAIN_RECEIPTS", "HISTORY_RECEIPT_MISSING", "receipts");
    consume(rt, Err(pending()));
    assert!(!recovery_review::shared_conflict(rt));
    assert_eq!(rt.core().seq(), replay.seq());
    let asset = InstrumentId::new(rt.config.instrument.as_str()).unwrap();
    let position = Failure::read("CHAIN_RECEIPTS", "HISTORY_POSITION_CONFLICT", "claim_position")
        .inventory(&asset);
    consume(rt, Err(position));
    assert!(recovery_review::position_conflict(rt, &asset));
    assert!(!recovery_review::position_conflict(rt, &InstrumentId::new("pm.other").unwrap()));
    assert!(!recovery_review::shared_conflict(rt));
    replay.replay_events(&sim.ack_events()).unwrap();
    consume(&mut sim.rt, Err(Failure::read("CHAIN_RECEIPTS", "HISTORY_AMOUNT_CONFLICT", "fee")));
    replay.replay_events(&sim.ack_events()).unwrap();
    assert_eq!(sim.rt.core().risk_record("polymarket-history"), replay.risk_record("polymarket-history"));
    assert_eq!(replay.risk_record("polymarket-history").unwrap().get("value").unwrap()
        .bool_field("shared_conflict"), Ok(true));
    sim.rt.recovery_review = Default::default();
    recovery_review::initialize(&mut sim.rt);
    recovery_review::refresh(&mut sim.rt);
    consume(&mut sim.rt, Err(pending()));
    assert!(recovery_review::shared_conflict(&sim.rt));
    assert!(recovery_review::position_conflict(&sim.rt, &asset));
    consume(&mut sim.rt, Ok(Json::object().set("status", Json::str("OBSERVED"))));
    assert!(recovery_review::shared_conflict(&sim.rt));
    replay.replay_events(&sim.ack_events()).unwrap();
    recovery_review::poll(&mut sim.rt);
    assert!(!recovery_review::shared_conflict(&sim.rt));
    assert!(!recovery_review::position_conflict(&sim.rt, &asset));
    assert_eq!(sim.rt.core().risk_record("polymarket-history"), replay.risk_record("polymarket-history"));
    assert!(sim.rt.stopped);
    assert_eq!(sim.rt.core().auth_generation(), generation);
    assert!(!sim.rt.economic_restore_complete);
}
