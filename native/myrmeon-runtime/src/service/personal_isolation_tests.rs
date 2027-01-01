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

fn counted_reports(rt: &mut Runtime, batch: Vec<VenueReport>) {
    let (tx, rx) = mpsc::channel();
    let (normal, _wake) = mpsc::channel();
    let urgent = UrgentIngress { tx, normal, armed: Arc::new(AtomicBool::new(false)) };
    let mut lane = order_archive::Lane::new(urgent, None, None).unwrap();
    let count = batch.len();
    assert!(rt.shutdown.delivery.reports(batch, |r|
        lane.sender.send(Event::VenueReport(r, rt.authority.now()))));
    for _ in 0..count {
        let Event::VenueReport(r, mono) = rx.recv_timeout(WAIT).unwrap() else { panic!() };
        handle_venue_report(rt, &mut lane, r, mono);
    }
    assert!(!rt.shutdown.rejected_input() && !rt.shutdown.reports_pending());
}

fn resolve_last(rt: &mut Runtime, old: &ApprovedOrderRef, fee: Option<&str>) {
    let fill = fee.is_some();
    assert!(rt.economic_restore_complete && !rt.restore.personal_review_ready);
    assert!(!rt.protection.reservations_only() && rt.core().capital_domain_uncertain());
    let prior = rt.core().order(&old.logical_order_id).unwrap();
    assert_eq!(prior.state.as_str(), "UNKNOWN");
    assert!(prior.reserved_cash.is_positive() && prior.fills.is_empty());
    let cancel = VenueReport {
        claim_position: None, kind: VenueReportKind::Canceled, venue: old.venue.clone(),
        account: AccountId::new(&rt.config.account).unwrap(), instrument: old.instrument.clone(),
        venue_order_id: format!("0x{:064x}", 855), client_order_id: old.client_order_id.as_str().into(),
        native_trade_id: None, qty: Qty::ZERO, price: old.price, gross_quote: None,
        fee: Cash::ZERO, fee_asset: AssetId::new(&rt.config.quote).unwrap(),
        time: rt.visible_time(&rt.authority.now(), None), provenance: "sim".into(),
    };
    if let Some(fee) = fee {
        let trade = VenueReport { kind: VenueReportKind::PartiallyFilled,
            native_trade_id: Some(format!("137:0x{:064x}:0", 187)), qty: Qty::parse("1").unwrap(),
            gross_quote: Some(Cash::parse("0.5").unwrap()), fee: Cash::parse(fee).unwrap(), ..cancel };
        counted_reports(rt, vec![trade.clone(), trade]);
    } else {
        counted_reports(rt, vec![cancel]);
    }
    assert!(!rt.core().capital_domain_uncertain());
    let prior = rt.core().order(&old.logical_order_id).unwrap();
    assert_eq!(prior.fills.len(), usize::from(fill));
    assert_eq!(prior.reserved_cash.is_positive(), fill);
}

// A completed handoff was not ambiguous at B's original reservation.
// Deliver the first uncertainty through the registered financial FIFO.
fn first_unknown(rt: &mut Runtime, order: &ApprovedOrderRef, case: &str) {
    let seq = rt.core().personal_order_sequence("independent").unwrap();
    let pending = case.ends_with("_before_ack");
    assert_eq!(personal_gateway::drain_pending(rt), pending);
    assert_eq!(seq > rt.journal.durable_prefix(), pending);
    let old = rt.core().personal_order_ref("ambiguous").unwrap().clone();
    unknown_after_handoff(rt, &old, order, case);
}

fn unknown_after_handoff(rt: &mut Runtime, old: &ApprovedOrderRef, order: &ApprovedOrderRef, case: &str) {
    assert!(rt.capital_owner.is_some() && !order_isolation::required(rt));
    assert!(order_isolation::installed(rt, order));
    assert_ne!(old.logical_order_id, order.logical_order_id);
    assert_eq!(old.instrument, order.instrument);
    assert_eq!((old.side, order.side), (Side::Buy, Side::Buy));
    let row = rt.core().order(&old.logical_order_id).unwrap();
    assert!(row.writer_started && row.handed_off && row.attempt_id.is_some());
    assert_eq!(row.state.as_str(), "SENT");
    let attempt = row.attempt_id;
    let held = rt.core().prediction_order_hold(&old.logical_order_id).unwrap();
    assert_eq!(held.amount, old.reserved_cash);
    assert!(held.fee_buffer.is_positive());
    let applied = rt.shutdown.applied_reports();
    let report = VenueReport {
        claim_position: None, kind: VenueReportKind::Unknown, venue: old.venue.clone(),
        account: AccountId::new(&rt.config.account).unwrap(), instrument: old.instrument.clone(),
        venue_order_id: String::new(), client_order_id: old.client_order_id.as_str().into(),
        native_trade_id: None, qty: Qty::ZERO, price: old.price, gross_quote: None,
        fee: Cash::ZERO, fee_asset: AssetId::new(&rt.config.quote).unwrap(),
        time: rt.visible_time(&rt.authority.now(), None), provenance: "sim".into(),
    };
    if case.contains("_risk_") { interrupt_coverage(rt, order); }
    counted_reports(rt, vec![report]);
    assert_eq!(rt.shutdown.applied_reports(), applied + 1);
    assert!(rt.core().capital_domain_uncertain() && !rt.core().capital_shared_uncertainty());
    let row = rt.core().order(&old.logical_order_id).unwrap();
    assert_eq!(row.state.as_str(), "UNKNOWN");
    assert_eq!(row.attempt_id, attempt);
    assert!(row.handed_off && row.fills.is_empty());
    assert_eq!(rt.core().prediction_order_hold(&old.logical_order_id), Some(held));
    assert!(order_isolation::installed(rt, order));
    assert!(rt.protection.holds_verified(rt, Some(order.client_order_id.as_str())));
    assert_eq!(order_isolation::installed_dependency(rt, order), None);
    if case.contains("_stop_") { rt.gateway.stop(); rt.gateway.resume(); }
}

fn issue(sim: &mut Sim, msg: &Json, id: &str, case: &str) -> ApprovedOrderRef {
    personal::dispatch(&mut sim.rt, msg).unwrap();
    sim.ack();
    personal::advance(&mut sim.rt);
    let order = sim.rt.core().personal_order_ref(id).unwrap().clone();
    assert!(personal_gateway::drain_pending(&sim.rt));
    if case.starts_with("first_unknown_") && case.ends_with("_before_ack") {
        first_unknown(&mut sim.rt, &order, case);
    } else if case == "last_before_ack" {
        let old = sim.rt.core().personal_order_ref("ambiguous").unwrap().clone();
        resolve_last(&mut sim.rt, &old, None);
    } else if case == "generation_before_ack" {
        sim.rt.gateway.set_auth_generation(order.auth_generation + 1);
    } else if case == "stop_and_resume_before_ack" {
        sim.rt.gateway.stop();
        sim.rt.gateway.resume();
    } else if case == "retained" {
        refresh_wallet(&mut sim.rt);
    } else if case == "withdraw_before_ack" {
        interrupt_coverage(&sim.rt, &order);
    } else if case == "integrity_before_ack" {
        sim.rt.gateway.invalidate_placement_proofs();
    }
    sim.ack();
    assert!(!personal_gateway::drain_pending(&sim.rt));
    order
}

// Trigger the real polling path without waiting for its periodic timer. The
// observer increments the block height even though all balances are unchanged.
fn refresh_wallet(rt: &mut Runtime) {
    let previous = rt.protection.observation_expiry().unwrap();
    let until = Instant::now() + WAIT;
    rt.protection.refresh_after_restart();
    while rt.protection.observation_expiry() == Some(previous) {
        assert!(Instant::now() < until, "wallet refresh failed");
        protection::tick(rt);
        thread::yield_now();
    }
    assert!(rt.protection.observation_expiry().unwrap() > previous);
    assert!(rt.protection.restart_matched(rt));
}

fn interrupt_coverage(rt: &Runtime, order: &ApprovedOrderRef) {
    let original = rt.protection.observed_fence();
    let mut stale = original.clone();
    let base = rt.core().instrument_base(&order.instrument).unwrap();
    stale.resources.as_mut().unwrap().stale.insert(base.clone());
    let now = rt.authority.now().ticks_ns;
    assert!(stale.order(order, now));
    assert!(!original.order(order, now));
    rt.gateway.set_risk_fence(stale);
    rt.gateway.set_risk_fence(original);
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
fn personal_isolation_first_unknown_preserves_independent_reservation() {
    personal_isolation_cases(&[
        "first_unknown_before_ack", "first_unknown_before_write",
        "first_unknown_stop_before_ack", "first_unknown_stop_before_write",
        "first_unknown_risk_before_ack", "first_unknown_risk_before_write",
    ]);
}

#[test]
fn personal_isolation_rechecks_unknown_and_preserves_the_old_hold() {
    personal_isolation_cases(&[
        "active",
        "other_fill",
        "last_before_ack",
        "last_fill",
        "last_over_fee",
        "last_cancel",
        "last_stop",
        "last_withdrawn",
        "last_superseded",
        #[cfg(feature = "capital-controlled-fixtures")]
        "other_fill_renewed",
        #[cfg(feature = "capital-controlled-fixtures")]
        "other_fill_short",
        "retained",
        "mutation",
        "withdraw_before_ack",
        "integrity_before_ack",
        "request_churn",
        "second_reservation",
        "withdraw_restore",
        "wallet_change",
        "unrelated_refresh",
        "pending_report",
        "stop",
        "stop_after_prefix",
        "stop_and_resume_before_ack",
        "generation_before_ack",
        "expired_proof",
    ]);
}

fn personal_isolation_cases(cases: &[&str]) {
    for &case in cases {
        let handed_off = case.starts_with("first_unknown_");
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
        let config = GatewayWriterConfig::new("sim", rt.config.mode, rt.config.account.clone(), "memory")
            .with_risk_domain(rt.risk_domain.clone())
            .with_authorized_strategies(["desk-tickets".to_owned()]);
        let gate = gateway::PreparedGate::new(&config, &rt.authority);
        rt.shutdown.delivery = Arc::new(shutdown::Delivery::bound(&gate));
        rt.gateway = GatewayWriter::spawn_on(gate, config,
            Arc::new(Peer {
                first_order: AtomicBool::new(!handed_off),
                ready,
                resume: Mutex::new(release),
                written,
            }),
            rt.authority.clone(),
            Box::new(move |event| {
                let _ = tx.send(event);
            }),
        );
        #[cfg(feature = "capital-controlled-fixtures")]
        let wallet = CutRead::new(cut_snapshot(rt, Cash::parse("10000").unwrap(), Cash::ZERO));
        #[cfg(feature = "capital-controlled-fixtures")]
        wallet.install(rt);
        #[cfg(not(feature = "capital-controlled-fixtures"))]
        observe_with_cut(rt, "10000", Cash::ZERO);
        await_match(rt);
        let prior = request(rt, "ambiguous");
        let old = issue(&mut sim, &prior, "ambiguous", "initial");
        if handed_off {
            // This peer completes both fragments before B is installed.
            for _ in 0..2 {
                parked.recv_timeout(WAIT).expect(case);
                resume.send(()).unwrap();
            }
        }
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
            if handed_off {
                assert_eq!(fact.logical_order_id, old.logical_order_id);
                assert!(matches!(fact.kind, TransportKind::WriterStarted | TransportKind::HandedOff));
                order_isolation::writer_fact(rt, &fact, &logical, &mono).unwrap();
                rt.observe_scoped_responsibility(fact.logical_order_id);
                capital::refresh_risk_fence(rt);
                flush_core_events(rt);
            } else {
                rt.domains.route_transport_fact(&fact, &logical, &mono).unwrap();
                flush_core_events(rt);
                capital::refresh_risk_fence(rt);
                if fact.kind == TransportKind::PossiblySent {
                    rt.gateway.record_capital_attempt_observed(fact.attempt_id);
                }
            }
            while sim.rt.journal_awaiting_ack.is_some() {
                sim.ack();
            }
            if matches!(fact.kind, TransportKind::PossiblySent | TransportKind::HandedOff) {
                break;
            }
        }
        let rt = &mut sim.rt;
        assert_eq!(rt.core().capital_domain_uncertain(), !handed_off, "{case}");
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
        let sibling = case.starts_with("other_fill").then(|| {
            let ack = VenueReport {
                claim_position: None, kind: VenueReportKind::Accepted, venue: old.venue.clone(),
                account: AccountId::new(&rt.config.account).unwrap(), instrument: old.instrument.clone(),
                venue_order_id: EXIT_CLAIM_HASH.into(), client_order_id: old.client_order_id.as_str().into(),
                native_trade_id: None, qty: Qty::ZERO, price: old.price, gross_quote: None,
                fee: Cash::ZERO, fee_asset: AssetId::new(&rt.config.quote).unwrap(),
                time: rt.visible_time(&rt.authority.now(), None), provenance: "sim".into(),
            };
            apply_sale_report(rt, ack.clone());
            capital::refresh_risk_fence(rt);
            flush_core_events(rt);
            ack
        });
        if sibling.is_some() { sim.ack(); }
        let rt = &mut sim.rt;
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
        if case == "request_churn" {
            let revision = sim.rt.core().financial_revision();
            let quote = sim.rt.core().config().quote.clone();
            let version = sim.rt.core().asset_version(&quote);
            let withdraw = |id: &str| command(3, Json::object()
                .set("operation", Json::str("WITHDRAW")).set("request_id", Json::str(id)));
            assert!(personal::dispatch(&mut sim.rt, &withdraw("absent")).is_err());
            for id in ["withdraw", "expire"] {
                let msg = request(&mut sim.rt, id);
                personal::dispatch(&mut sim.rt, &msg).unwrap();
                sim.ack();
                assert_eq!(sim.rt.core().personal_request(id).unwrap().str_field("request"), Ok("WAITING"));
                let expected = if id == "withdraw" {
                    personal::dispatch(&mut sim.rt, &withdraw(id)).unwrap();
                    "WITHDRAWN"
                } else {
                    let rt = &mut sim.rt;
                    let deadline = rt.core().validate_personal_terms(rt.core().personal_terms(id).unwrap()).unwrap();
                    let tick = rt.start_mono + (deadline - rt.start_wall);
                    rt.personal.fixed_clock = Some(myrmeon_core::time::FixedAuthorityClock::new(
                        MonoTime::new("operator-sim", tick)));
                    personal::advance(rt);
                    rt.personal.fixed_clock = None;
                    "EXPIRED"
                };
                sim.ack();
                assert_eq!(sim.rt.core().personal_request(id).unwrap().str_field("request"), Ok(expected));
                assert!(sim.rt.core().personal_order_ref(id).is_none());
            }
            assert_eq!(sim.rt.core().financial_revision(), revision);
            assert_eq!(sim.rt.core().asset_version(&quote), version);
        } else if case == "second_reservation" {
            // A second real same-asset hold is published before its release.
            // Revoking it while it awaits ACK must leave the first order valid.
            let third = request(&mut sim.rt, "third");
            personal::dispatch(&mut sim.rt, &third).unwrap();
            sim.ack();
            personal::advance(&mut sim.rt);
            let sibling = sim.rt.core().personal_order_ref("third").unwrap().clone();
            assert!(sibling.reserved_cash.is_positive());
            assert!(order_isolation::installed(&sim.rt, &order));
            assert!(order_isolation::installed(&sim.rt, &sibling));
            let mut wrong_fee = order.clone();
            wrong_fee.reserved_fee = Cash::parse("7").unwrap();
            assert!(!order_isolation::installed(&sim.rt, &wrong_fee));
            sim.rt.gateway.review_placements(|o, _| o.logical_order_id != sibling.logical_order_id);
            sim.ack();
            assert_eq!(sim.rt.core().order(&sibling.logical_order_id).unwrap().state.as_str(), "PROVEN_NOT_SENT");
        }
        let rt = &mut sim.rt;
        if matches!(case, "stop_and_resume_before_ack" | "generation_before_ack" | "withdraw_before_ack"
            | "integrity_before_ack" | "first_unknown_stop_before_ack" | "first_unknown_risk_before_ack") {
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
        if handed_off && case.ends_with("_before_write") {
            assert!(writes.try_recv().is_err());
            first_unknown(rt, &order, case);
        }
        if let Some(ack) = sibling.as_ref() {
            // Both orders buy the same outcome from previously reserved
            // cash. The later observation must account for the exact fee.
            let fill = VenueReport { kind: VenueReportKind::PartiallyFilled,
                native_trade_id: Some(format!("137:0x{:064x}:0", 187)), qty: Qty::parse("1").unwrap(),
                gross_quote: Some(Cash::parse("0.5").unwrap()), fee: Cash::parse("0.001").unwrap(), ..ack.clone() };
            counted_reports(rt, vec![fill.clone(), fill]);
            let prior = rt.core().order(&old.logical_order_id).unwrap();
            assert_eq!(prior.fills.len(), 1);
            assert!(prior.reserved_cash.is_positive() && prior.reserved_cash < before);
            assert!(protection::final_write_ready(rt, &order, rt.authority.now().ticks_ns));
            #[cfg(feature = "capital-controlled-fixtures")]
            if case != "other_fill" {
                let held = if case == "other_fill_short" { Cash::ZERO } else { Cash::parse("1").unwrap() };
                let mut page = cut_snapshot(rt, Cash::parse("9999.499").unwrap(), held);
                let venue = EXIT_CLAIM_HASH;
                page.pm_open_order(CLAIM, venue, &wallet_claim_row(venue, "BUY", "2", "1", "0.5")).unwrap();
                page.pm_own_verified.insert((CLAIM.into(), venue.into()), Some(Cash::parse("1").unwrap()));
                let receipt = &prior.fills[0];
                page.pm_fill_coverage.insert(receipt.native_trade_id.clone(), crate::account_watch::FillCoverage {
                    native_trade_id: receipt.native_trade_id.clone(), tx_hash: format!("0x{:064x}", 187), log_index: 0,
                    block_number: 101, block_hash: format!("0x{:064x}", 101),
                    wallet: "0x00000000000000000000000000000000000000aa".into(),
                    chain_id: 137, asset_id: "123".into(), order_hash: venue.into(), side: Side::Buy,
                    shares: receipt.qty, gross_quote: receipt.gross_quote.unwrap(), fee: receipt.fee,
                    fee_asset: receipt.fee_asset.as_str().to_owned(),
                });
                wallet.publish(page);
                refresh_wallet(rt);
                assert_eq!(protection::final_write_ready(rt, &order, rt.authority.now().ticks_ns),
                    case != "other_fill_short", "{case}");
            }
        }
        if case.starts_with("last_") && case != "last_before_ack" {
            if case == "last_withdrawn" { interrupt_coverage(rt, &order); }
            if case == "last_stop" { rt.gateway.stop(); rt.gateway.resume(); }
            if case == "last_superseded" {
                rt.gateway.set_capital_risk_blocked(false);
                rt.gateway.set_capital_risk_blocked(true);
            }
            let fee = match case {
                "last_fill" => Some("0.0005"),
                "last_over_fee" => Some("0.001"),
                _ => None,
            };
            resolve_last(rt, &old, fee);
            assert!(order_isolation::installed(rt, &order));
            assert_eq!(rt.protection.holds_verified(rt, Some(order.client_order_id.as_str())),
                case != "last_over_fee", "{case}");
        }
        match case {
            "active" => {
                // A double click must neither duplicate nor retire the approved placement.
                personal::dispatch(rt, &prior).unwrap();
                personal::dispatch(rt, &next).unwrap();
                assert!(!personal_gateway::drain_pending(rt));
            }
            "retained" => {
                refresh_wallet(rt);
                #[cfg(feature = "polymarket-native")]
                {
                    // Persist an inventory-only contradiction while a buy
                    // for that same instrument is already awaiting its byte.
                    let cut = recovery_review::Cut::capture(rt.core(), rt.restore.epoch);
                    let position = recovery_review::Failure::read(
                        "CHAIN_RECEIPTS", "HISTORY_POSITION_CONFLICT", "claim_position",
                    ).inventory(&order.instrument);
                    rt.recovery_review.completed_history(cut, Err(position));
                    recovery_review::poll(rt);
                    assert!(recovery_review::position_conflict(rt, &order.instrument));
                    assert!(!recovery_review::shared_conflict(rt));
                    assert!(rt.core().risk_record("polymarket-history").is_some());
                }
            }
            "mutation" => rt.gateway.invalidate_placement_proofs(),
            "withdraw_restore" => interrupt_coverage(rt, &order),
            "wallet_change" => {
                let original = rt.protection.observed_fence();
                let mut changed = original.clone();
                let view = changed.resources.as_mut().unwrap();
                let cash = view.assets.get_mut(&rt.core().config().quote).unwrap();
                cash.available = Cash::parse("9999").unwrap();
                cash.total = cash.available;
                rt.gateway.set_risk_fence(changed);
                rt.gateway.set_risk_fence(original);
            }
            "unrelated_refresh" => {
                let mut renewed = rt.protection.observed_fence();
                renewed.resources.as_mut().unwrap().stale.insert(AssetId::new("other-claim").unwrap());
                renewed.strategies.insert(StrategyId::new("other-book").unwrap());
                rt.gateway.set_risk_fence(renewed);
            }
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
        if matches!(case, "active" | "retained" | "stop_after_prefix" | "unrelated_refresh" | "other_fill" | "other_fill_renewed"
            | "request_churn" | "second_reservation" | "last_fill" | "last_cancel" | "last_before_ack"
            | "first_unknown_before_ack" | "first_unknown_before_write") {
            assert_eq!(fact.kind, TransportKind::WriterStarted, "{case}");
            assert_eq!(
                writes.recv_timeout(WAIT).unwrap(),
                order.logical_order_id.hex()
            );
            parked.recv_timeout(WAIT).unwrap();
            let mono = rt.authority.now();
            let logical = rt.visible_time(&mono, None);
            order_isolation::writer_fact(rt, &fact, &logical, &mono).unwrap();
            rt.gateway.invalidate_placement_proofs();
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
            let reason = if matches!(case, "stop" | "last_stop" | "first_unknown_stop_before_write") {
                NotSentReason::StopClosed
            } else {
                NotSentReason::RiskRestricted
            };
            assert_eq!(fact.wire_digest, reason.wire_digest(), "{case}");
        }
        assert!(writes.try_recv().is_err());
        if case.starts_with("last_") { continue; }
        if sibling.is_some() {
            assert_eq!(rt.core().order(&old.logical_order_id).unwrap().fills.len(), 1);
            continue;
        }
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
fn order_isolation_spot_mark_changes_only_dependent_position_limits() {
    for (account_limit, side) in [(false, Side::Buy), (true, Side::Buy), (true, Side::Sell)] {
        let inventory = (side == Side::Sell).then(|| (Cash::parse("2").unwrap(), Cash::parse("200").unwrap()));
        let mut sim = Sim::product_fixture(Product::Spot, false, inventory, true);
        let rt = &mut sim.rt;
        if account_limit {
            rt.config.limits.max_account_position_notional = rt.config.limits.max_position_notional;
            rt.config.limits.max_position_notional = Cash::ZERO;
            let (domains, _, _) = install_lanes(std::slice::from_ref(&rt.config)).unwrap();
            rt.domains = domains;
        }
        let proposal = binance_limit(rt, 1, side, "1", false);
        let order = admit_exit(rt, &proposal).submission_refs()[0].clone();
        let fence = rt.gateway.placement_fence(&order, Some((10, Digest::of(b"test-lease"))));
        let current = |rt: &Runtime| rt.gateway.personal_proof_epoch(&rt.config.account, &order, &fence).is_some();
        let price = Price::parse("100").unwrap();
        assert_eq!(rt.core().spot_position_mark(&order.instrument), Some(price));
        order_isolation::spot_mark(rt, &order.instrument, price);
        order_isolation::spot_mark(rt, &InstrumentId::new("ETHUSDT").unwrap(), price);
        assert!(current(rt));
        order_isolation::spot_mark(rt, &order.instrument, Price::parse("101").unwrap());
        order_isolation::spot_mark(rt, &order.instrument, price);
        assert!(current(rt), "a flat buy or a sale has no mark-dependent increase");
        let (_, mut gap) = execution_gaps::tests::sample("binance");
        gap.continuity.status = QualityStatus::Gap;
        invalidate_execution_gap(rt, 77, &gap);
        assert!(current(rt), "an ETH book gap does not revoke a BTC placement");
        gap.binding.instrument = order.instrument.clone();
        invalidate_execution_gap(rt, 77, &gap);
        assert!(!current(rt), "a gap on the execution book retires its placements");
        assert_eq!(rt.gateway.attempted_count(), 0);
    }
}

#[test]
fn r6_spot_mark_rechecks_held_and_pending_before_first_write() {
    for (account, other_owner) in [(false, false), (true, false), (true, true), (false, true)] {
        let inventory = Some((Cash::parse("1").unwrap(), Cash::parse("100").unwrap()));
        let mut sim = Sim::product_fixture(Product::Spot, false, inventory, true);
        let rt = &mut sim.rt;
        if other_owner {
            rt.config.inventory[0].0 = "other-owner".into();
        }
        let cap = Cash::parse("301").unwrap();
        rt.config.limits.max_open_orders = 2;
        rt.config.limits.max_position_notional = if account { Cash::ZERO } else { cap };
        rt.config.limits.max_account_position_notional = if account { cap } else { Cash::ZERO };
        let (domains, _, _) = install_lanes(std::slice::from_ref(&rt.config)).unwrap();
        rt.domains = domains;
        let first = binance_limit(rt, 1, Side::Buy, "1", false);
        let sibling = admit_exit(rt, &first).submission_refs()[0].clone();
        let second = binance_limit(rt, 2, Side::Buy, "1", false);
        let order = admit_exit(rt, &second).submission_refs()[0].clone();
        let fence = rt.gateway.placement_fence(&order, None);
        let current = |rt: &Runtime| rt.gateway.personal_proof_epoch(&rt.config.account, &order, &fence).is_some();
        // Dispatch actual Reader cuts with no new order or loss policy to
        // trigger another review. The initial reference came from admission.
        let source = MarketSource {
            venue: order.venue.as_str().into(), product: Product::Spot,
            instrument: order.instrument.as_str().into(), authorized_scope: "public".into(),
            channels: vec![ChannelKind::BookSnapshot],
        };
        let scope = source.scope();
        rt.config.market_sources = vec![source];
        let publish = |rt: &mut Runtime, seq: u64, price: Price, stale: bool| {
            let mut cut_ref = myrmeon_core::core::cut_ref(&scope, rt.start_wall as u64, &rt.timeline).unwrap();
            cut_ref.apply_sequence = seq;
            if stale {
                cut_ref.original_deadline_ns = rt.start_wall - 1;
            }
            let cut = MarketCut {
                instrument: order.instrument.clone(), venue: order.venue.clone(), cut_ref,
                bids: vec![myrmeon_core::event::Level { price, qty: Qty::parse("1").unwrap() }],
                asks: vec![], last_price: None,
            };
            assert!(handle_market_cut(rt, 77, &protocol::market_cut(&cut, None)));
            assert_eq!(rt.last_cut_seq, seq);
        };
        // The two pending buys contribute 100 each, irrespective of the mark.
        // One held unit at 101 exactly exhausts the applicable cap.
        let boundary = Price::parse("101").unwrap();
        publish(rt, 1, boundary, false);
        assert_eq!(rt.core().spot_position_mark(&order.instrument), Some(boundary));
        assert!(current(rt));
        let dependent = account || !other_owner;
        publish(rt, 2, Price::parse("102").unwrap(), false);
        assert_eq!(current(rt), !dependent);
        assert_eq!(rt.core().installed_position_block(&order.logical_order_id),
            dependent.then_some("POSITION_LIMIT"));
        publish(rt, 3, boundary, false);
        assert_eq!(current(rt), !dependent, "a favorable tick cannot restore a retired proof");
        publish(rt, 4, boundary, true);
        assert_eq!(rt.core().installed_position_block(&order.logical_order_id),
            Some("POSITION_LIMIT_PRICE_REQUIRED"));
        assert!(!current(rt), "an expired valuation cannot authorize a buy");
        publish(rt, 5, boundary, false);
        assert!(!current(rt));
        assert!(order_isolation::installed(rt, &sibling) && order_isolation::installed(rt, &order));
        assert_eq!(rt.gateway.attempted_count(), 0);
    }
}

#[test]
fn order_isolation_worker_keeps_original_contract_and_lease() {
    worker_scenario(false, None, false);
}

#[test]
fn order_isolation_worker_first_unknown_rechecks_normal_lease() {
    for case in ["first_unknown", "first_unknown_closed", "first_unknown_detached"] {
        worker_scenario(false, Some(case), false);
    }
}

#[test]
fn order_isolation_worker_last_unknown_rechecks_bound_lease() {
    worker_scenario(false, Some("last_before_ack"), false);
    worker_scenario(false, Some("last_cancel"), false);
    worker_scenario(false, Some("last_closed"), false);
    worker_scenario(false, Some("scope_end"), false);
    worker_scenario(true, Some("last_cancel"), false);
    worker_scenario(true, Some("last_fill"), false);
}

#[test]
fn order_isolation_worker_drain_uses_own_inventory_and_original_lease() {
    for interrupt in [None, Some("inventory"), Some("account-mark"), Some("strategy-mark")] {
        worker_scenario(true, interrupt, false);
    }
}

#[test]
fn order_isolation_two_drains_wait_for_their_own_prefix() {
    worker_scenario(true, None, true);
    worker_scenario(true, Some("expire"), true);
}

fn worker_scenario(drain: bool, interrupt: Option<&str>, pair: bool) {
    let handed_off = interrupt.is_some_and(|case| case.starts_with("first_unknown"));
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
    let config = GatewayWriterConfig::new("sim", rt.config.mode, rt.config.account.clone(), "memory")
        .with_risk_domain(rt.risk_domain.clone())
        .with_authorized_strategies(["desk-tickets".to_owned(), "A".to_owned(), "B".to_owned()]);
    let gate = gateway::PreparedGate::new(&config, &rt.authority);
    rt.shutdown.delivery = Arc::new(shutdown::Delivery::bound(&gate));
    rt.gateway = GatewayWriter::spawn_on(gate, config,
        Arc::new(Peer {
            first_order: AtomicBool::new(!pair && !handed_off),
            ready,
            resume: Mutex::new(release),
            written,
        }),
        rt.authority.clone(),
        Box::new(move |event| {
            let _ = tx.send(event);
        }),
    );
    if !drain {
        observe_with_cut(rt, "10000", Cash::ZERO);
        await_match(rt);
    }
    propose(rt, grant);
    sim.ack();
    if drain {
        // A transfer requires the original matched lot, including the fee.
        // Opening inventory alone is deliberately insufficient.
        let rt = &mut sim.rt;
        let quantity = if pair { "20" } else { "10" };
        let order = manual_fixture_order(rt, 1, CLAIM, Side::Buy, quantity);
        let report = accept_identified(rt, &order, EXIT_CLAIM_HASH);
        let receipt = crate::account_watch::FillCoverage {
            native_trade_id: format!("137:0x{:064x}:0", 188),
            tx_hash: format!("0x{:064x}", 188), log_index: 0, block_number: 100,
            block_hash: format!("0x{:064x}", 100),
            wallet: "0x00000000000000000000000000000000000000aa".into(),
            chain_id: 137, asset_id: "123".into(), order_hash: EXIT_CLAIM_HASH.into(),
            side: Side::Buy, shares: Cash::parse(quantity).unwrap(),
            gross_quote: Cash::parse(if pair { "10" } else { "5" }).unwrap(),
            fee: Cash::parse("0.01").unwrap(), fee_asset: rt.config.quote.clone(),
        };
        apply_sale_report(rt, VenueReport {
            kind: VenueReportKind::Filled, qty: Qty::parse(quantity).unwrap(),
            gross_quote: Some(receipt.gross_quote), native_trade_id: Some(receipt.native_trade_id.clone()),
            claim_position: Some(myrmeon_core::event::ClaimPosition {
                height: receipt.block_number, log_index: 0,
                block_hash: Digest::parse_hex(receipt.block_hash.strip_prefix("0x").unwrap()).unwrap(),
            }),
            fee: receipt.fee, ..report
        });
        flush_core_events(rt);
        sim.ack();
        observe_with_receipt(&mut sim.rt, if pair { "9989.99" } else { "9994.99" },
            receipt.shares, Some(receipt));
        await_match(&mut sim.rt);
    }
    for name in ["A", "B"] {
        let allocation = if drain && (pair || name == "B") {
            cmd("TRANSFER_POSITION")
                .set("task_id", Json::str("desktop")).set("instrument", Json::str(CLAIM))
                .set("asset", Json::str(CLAIM)).set("financial_revision", Json::int(sim.rt.core().financial_revision() as i64))
                .set("sources", Json::array(vec![Json::object().set("source_strategy", Json::str("desk-tickets"))
                    .set("quantity", Json::str("10"))]))
        } else { desk_allocation("40") }
            .set("command_id", Json::str(format!("allocate-{name}")))
            .set("allocation_id", Json::str(name))
            .set("strategy_id", Json::str(name));
        propose(&mut sim.rt, allocation);
        sim.ack();
        let activate = desk_activation(name, &format!("contract-{name}"))
            .set("command_id", Json::str(format!("activate-{name}")));
        let mut spec = Json::object().set("instrument", Json::str(CLAIM));
        if drain && (pair || name == "B") {
            spec = spec.set("manual_exit", Json::object()
                .set("max_attempts", Json::int(2)).set("interval_ms", Json::int(100))
                .set("timeout_ms", Json::int(60000)));
        }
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
    sim.rt.domains.install_strategy_authorization(&sim.rt.risk_domain, StrategyDomainAuthorization {
        strategy: a.clone(), products: BTreeSet::from([Product::PredictionClaim]),
        instruments: BTreeSet::from([InstrumentId::new(CLAIM).unwrap()]), can_trade: true,
    }).unwrap();
    if drain {
        sim.rt.domains.install_strategy_authorization(&sim.rt.risk_domain, StrategyDomainAuthorization {
            strategy: b.clone(), products: BTreeSet::from([Product::PredictionClaim]),
            instruments: BTreeSet::from([InstrumentId::new(CLAIM).unwrap()]), can_trade: true,
        }).unwrap();
    }
    let lease_a = capital::simulate_attached_worker(&mut sim.rt, a.clone(), 10);
    let lease_b = capital::simulate_attached_worker(&mut sim.rt, b.clone(), 20);
    if pair {
        let stale = interrupt.is_some();
        for (id, owner) in [(60, &a), (62, &b)] {
            let contract = format!("contract-{}", owner.as_str());
            let status = super::request("STATUS").set("contract", Json::str(&contract));
            let view = operator::dispatch(&mut sim.rt, &command(id, status)).unwrap();
            let close = revised("CLOSE_AND_STOP", &view).set("contract", Json::str(&contract));
            operator::dispatch(&mut sim.rt, &command(id + 1, close)).unwrap();
            sim.ack();
        }
        // Cold snapshots rebuild risk indexes from both scopes and their operator receipts.
        let restored = EconomicCore::from_state_json(&sim.rt.core().to_state_json()).unwrap();
        assert_eq!(restored.semantic_digest(), sim.rt.core().semantic_digest());
        *sim.rt.core_mut() = restored;
        let mut expected = Vec::new();
        for (owner, sid, lease) in [(&a, 10, lease_a), (&b, 20, lease_b)] {
            let rt = &mut sim.rt;
            let mut sell = resting_claim(rt, sid as u32, Side::Sell);
            sell.strategy_instance = owner.clone();
            sell.decision_key.strategy_id = owner.clone();
            let session = authenticated_session(&rt.config, sid, owner, rt.core().auth_generation()).unwrap();
            let mono = rt.authority.now();
            let logical = rt.visible_time(&mono, None);
            let prices = BTreeMap::from([(InstrumentId::new(CLAIM).unwrap(), Price::parse("0.5").unwrap())]);
            let span = if stale && owner == &b { 50_000_000 } else { 5_000_000_000 };
            let admission = rt.admit_scoped(&session, &sell, &logical, &mono, &prices, &BTreeMap::new(),
                Some(mono.ticks_ns + span)).unwrap().admission;
            assert_eq!(admission.receipt.disposition, Disposition::Accepted, "{:?}", admission.receipt);
            let [order] = admission.submission_refs() else { panic!("one approved exit") };
            expected.push(order.logical_order_id.hex());
            protection::refresh_resource(rt);
            for _ in 0..2 {
                assert!(operator::defer_authorized_exit(rt, order, &None,
                    admission.receipt.accepted_cursor, Some((sid, lease))));
            }
            flush_core_events(rt);
        }
        assert_eq!(sim.rt.protection.pending_exits.len(), 2);
        assert!(writes.try_recv().is_err());
        if stale {
            std::thread::sleep(Duration::from_millis(60));
            operator::expire_exits(&mut sim.rt);
            assert_eq!(sim.rt.protection.pending_exits.len(), 1);
            assert!(writes.try_recv().is_err());
            expected.pop();
        }
        for (i, key) in expected.iter().enumerate() {
            sim.ack();
            assert_eq!(sim.rt.protection.pending_exits.len(), expected.len() - i - 1);
            {
                parked.recv_timeout(WAIT).unwrap();
                resume.send(()).unwrap();
            }
            assert_eq!(&writes.recv_timeout(WAIT).unwrap(), key);
            {
                parked.recv_timeout(WAIT).unwrap();
                resume.send(()).unwrap();
            }
        }
        while sim.rt.journal_awaiting_ack.is_some() { sim.ack(); }
        operator::release_confirmed(&mut sim.rt);
        assert_eq!(sim.rt.gateway.attempted_count(), expected.len() as u64);
        assert!(writes.try_recv().is_err());
        return;
    }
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
    if handed_off {
        sim.rt.worker_by_strategy.insert(a.clone(), 10);
        sim.rt.worker_by_strategy.insert(b.clone(), 20);
    }
    let first = place(&mut sim.rt, &a, 21);
    flush_core_events(&mut sim.rt);
    sim.ack();
    let now = sim.rt.authority.now().ticks_ns;
    submit_placement_with_capital(&mut sim.rt, &first, None, now, Some(lease_a));
    if handed_off {
        for _ in 0..2 {
            parked.recv_timeout(WAIT).unwrap();
            resume.send(()).unwrap();
        }
    }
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
        if handed_off {
            assert_eq!(fact.logical_order_id, first.logical_order_id);
            assert!(matches!(fact.kind, TransportKind::WriterStarted | TransportKind::HandedOff));
            order_isolation::writer_fact(rt, &fact, &logical, &mono).unwrap();
            rt.observe_scoped_responsibility(fact.logical_order_id);
            capital::refresh_risk_fence(rt);
            flush_core_events(rt);
        } else {
            rt.domains.route_transport_fact(&fact, &logical, &mono).unwrap();
            flush_core_events(rt);
            capital::refresh_risk_fence(rt);
            if fact.kind == TransportKind::PossiblySent {
                rt.gateway.record_capital_attempt_observed(fact.attempt_id);
            }
        }
        while sim.rt.journal_awaiting_ack.is_some() {
            sim.ack();
        }
        if matches!(fact.kind, TransportKind::PossiblySent | TransportKind::HandedOff) {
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
    assert_eq!(rt.core().capital_domain_uncertain(), !handed_off);
    // The original grant may place a distinct order. It still cannot use
    // another session, retry the earlier request or reclaim its reservation.
    assert_eq!(capital::placement_lease(rt, &a, 10), Some(lease_a));
    assert_eq!(capital::placement_lease(rt, &a, 20), None);
    assert_eq!(capital::placement_lease(rt, &b, 10), None);
    assert_eq!(capital::placement_lease(rt, &b, 20), Some(lease_b));
    if drain {
        let status = super::request("STATUS").set("contract", Json::str("contract-B"));
        let view = operator::dispatch(rt, &command(60, status)).unwrap();
        let close = revised("CLOSE_AND_STOP", &view).set("contract", Json::str("contract-B"));
        operator::dispatch(rt, &command(61, close)).unwrap();
        assert_eq!(capital::placement_lease(rt, &b, 20), None, "drain is not durable");
        sim.ack();
        let rt = &mut sim.rt;
        assert!(operator::exit_requested(rt, &b));
        assert!(!rt.protection.independent_spot_ready(rt, &b));
        assert_eq!(capital::placement_lease(rt, &b, 10), None);
        assert_eq!(capital::placement_lease(rt, &b, 20), Some(lease_b));
        let mut sell = resting_claim(rt, 22, Side::Sell);
        sell.strategy_instance = b.clone();
        sell.decision_key.strategy_id = b.clone();
        let Action::PlaceNative { price, .. } = &mut sell.actions[0] else { unreachable!() };
        *price = Price::parse("0.6").unwrap(); // do not cross A's uncertain purchase
        assert_eq!(order_isolation::worker_dependency(rt, &sell), None);
        let session = authenticated_session(&rt.config, 20, &b, rt.core().auth_generation()).unwrap();
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        let prices = BTreeMap::from([(InstrumentId::new(CLAIM).unwrap(), Price::parse("0.6").unwrap())]);
        let result = rt.admit_scoped(&session, &sell, &logical, &mono, &prices, &BTreeMap::new(),
            Some(mono.ticks_ns + 5_000_000_000)).unwrap();
        let admission = result.admission;
        assert_eq!(admission.receipt.disposition, Disposition::Accepted, "{:?}", admission.receipt);
        let [order] = admission.submission_refs() else { panic!("one approved exit") };
        protection::refresh_resource(rt);
        assert!(operator::defer_authorized_exit(rt, order, &None, admission.receipt.accepted_cursor, Some((20, lease_b))));
        flush_core_events(rt);
        assert!(writes.try_recv().is_err());
        sim.ack();
        parked.recv_timeout(WAIT).unwrap();
        let resolving = matches!(interrupt, Some("last_cancel" | "last_fill"));
        if resolving {
            resolve_last(&mut sim.rt, &first, (interrupt == Some("last_fill")).then_some("0.0005"));
        } else if let Some(reason) = interrupt {
            if reason == "inventory" {
                interrupt_coverage(&sim.rt, order);
            } else {
                // Expire a previously valid mark without publishing another
                // fence. The account observation itself is still fresh.
                let mut proof = sim.rt.protection.observed_fence();
                let expiry = sim.rt.authority.now().ticks_ns + 30_000_000;
                assert!(proof.valid_until.unwrap() > expiry);
                if reason == "account-mark" {
                    proof.mark_until = Some(expiry);
                } else {
                    proof.strategy_expiry.insert(b.clone(), expiry);
                }
                sim.rt.gateway.set_risk_fence(proof.clone());
                assert!(sim.rt.authority.now().ticks_ns < expiry);
                thread::sleep(Duration::from_millis(40));
                let now = sim.rt.authority.now().ticks_ns;
                assert!(now >= expiry && !proof.stale(order.auth_generation, now));
                assert!(!proof.order(order, now));
            }
        }
        resume.send(()).unwrap();
        if interrupt.is_some() && !resolving {
            loop {
                if let GatewayEvent::Fact(fact) = events.recv_timeout(WAIT).unwrap() {
                    assert_eq!(fact.kind, TransportKind::ProvenNotSent);
                    assert_eq!(fact.wire_digest, NotSentReason::RiskRestricted.wire_digest());
                    break;
                }
            }
        } else {
            assert_eq!(writes.recv_timeout(WAIT).unwrap(), order.logical_order_id.hex());
            parked.recv_timeout(WAIT).unwrap();
            resume.send(()).unwrap();
        }
        assert!(writes.try_recv().is_err());
        let remaining = sim.rt.core().order(&first.logical_order_id).unwrap().reserved_cash;
        match interrupt {
            Some("last_cancel") => assert_eq!(remaining, Cash::ZERO),
            Some("last_fill") => assert!(remaining.is_positive() && remaining < held),
            _ => assert_eq!(remaining, held),
        }
        return;
    }
    let second = place(rt, &b, 22);
    protection::refresh_resource(rt);
    if handed_off {
        // The ordinary continuous Worker has no isolated queue when B
        // is installed. Bind its real session at the normal handoff.
        assert!(!order_isolation::required(rt));
        let now = rt.authority.now().ticks_ns;
        submit_placement_with_capital(rt, &second, None, now, Some(lease_b));
        flush_core_events(rt);
        parked.recv_timeout(WAIT).unwrap();
        assert!(writes.try_recv().is_err());
        if interrupt == Some("first_unknown_closed") { rt.gateway.close_capital_lease(&b); }
        if interrupt == Some("first_unknown_detached") {
            // Keep the writer lease unchanged, but the original Worker is no longer ready.
            capital::simulate_worker_row(rt, b.clone());
            assert_eq!(capital::placement_lease(rt, &b, 20), None);
            assert!(rt.gateway.capital_lease_active(&b));
        }
        unknown_after_handoff(rt, &first, &second, interrupt.unwrap());
        resume.send(()).unwrap();
        let GatewayEvent::Fact(fact) = events.recv_timeout(WAIT).unwrap() else { panic!() };
        assert_eq!(fact.logical_order_id, second.logical_order_id);
        if interrupt == Some("first_unknown") {
            assert_eq!(fact.kind, TransportKind::WriterStarted);
            assert_eq!(writes.recv_timeout(WAIT).unwrap(), second.logical_order_id.hex());
            parked.recv_timeout(WAIT).unwrap();
            resume.send(()).unwrap();
            let GatewayEvent::Fact(end) = events.recv_timeout(WAIT).unwrap() else { panic!() };
            assert_eq!(end.kind, TransportKind::HandedOff);
            assert_eq!(end.logical_order_id, second.logical_order_id);
        } else {
            assert_eq!(fact.kind, TransportKind::ProvenNotSent, "{interrupt:?}");
        }
        assert!(writes.try_recv().is_err());
        assert_eq!(rt.core().order(&first.logical_order_id).unwrap().reserved_cash, held);
        return;
    }
    order_isolation::queue(rt, 20, &second, None, lease_b);
    flush_core_events(rt);
    assert!(writes.try_recv().is_err());
    if interrupt == Some("last_before_ack") { resolve_last(rt, &first, None); }
    sim.ack();
    parked.recv_timeout(WAIT).unwrap();
    if let Some(case) = interrupt {
        if case == "last_closed" { sim.rt.gateway.close_capital_lease(&b); }
        if case == "scope_end" {
            // B has been claimed but the first write is parked. A stops
            // without resolving its own earlier UNKNOWN or releasing cash.
            assert_eq!(retry_scoped_stop(&mut sim.rt, "manual strategy stop").bool_field("durable_ack"), Ok(true));
            capital::maintenance(&mut sim.rt);
            assert!(sim.rt.core().capital().confirmed_contract(&a).is_none());
            assert!(sim.rt.core().capital().confirmed_contract(&b).is_some());
            assert_eq!(sim.rt.core().order(&first.logical_order_id).unwrap().reserved_cash, held);
            assert_eq!(capital::placement_lease(&sim.rt, &b, 20), Some(lease_b));
        } else if case != "last_before_ack" { resolve_last(&mut sim.rt, &first, None); }
        resume.send(()).unwrap();
        let GatewayEvent::Fact(fact) = events.recv_timeout(WAIT).unwrap() else { panic!() };
        assert_eq!(fact.logical_order_id, second.logical_order_id);
        if case == "last_closed" {
            assert_eq!(fact.kind, TransportKind::ProvenNotSent);
        } else {
            assert_eq!(fact.kind, TransportKind::WriterStarted, "{case}");
            assert_eq!(writes.recv_timeout(WAIT).unwrap(), second.logical_order_id.hex());
            parked.recv_timeout(WAIT).unwrap();
            resume.send(()).unwrap();
        }
        assert!(writes.try_recv().is_err());
        return;
    }
    // A real authenticated idle receipt and its durable ACK must not
    // consume the isolated writer's permission for B.
    let rt = &mut sim.rt;
    let mut idle = resting_claim(rt, 23, Side::Buy);
    idle.actions = vec![Action::NoOrder];
    idle.strategy_instance = a.clone();
    idle.decision_key.strategy_id = a.clone();
    let session = authenticated_session(&rt.config, 10, &a, rt.core().auth_generation()).unwrap();
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let result = rt.admit_scoped(&session, &idle, &logical, &mono, &BTreeMap::new(), &BTreeMap::new(), None).unwrap();
    assert_eq!(result.admission.receipt.disposition, Disposition::Accepted);
    assert!(result.admission.receipt.order_refs.is_empty());
    let after_idle = rt.core().financial_revision();
    let again = rt.admit_scoped(&session, &idle, &logical, &mono, &BTreeMap::new(), &BTreeMap::new(), None).unwrap();
    assert_eq!(again.admission.receipt.disposition, Disposition::Duplicate);
    assert!(again.admission.submission_refs().is_empty());
    let mut denied = resting_claim(rt, 24, Side::Buy);
    denied.strategy_instance = a.clone();
    denied.decision_key.strategy_id = a.clone();
    denied.predecessor_revision = after_idle + 1;
    denied.decision_key.predecessor_revision = after_idle + 1;
    let refused = rt.admit_scoped(&session, &denied, &logical, &mono,
        &BTreeMap::new(), &BTreeMap::new(), None).unwrap();
    assert!(matches!(refused.admission.receipt.disposition, Disposition::Rejected { .. }));
    assert!(refused.admission.submission_refs().is_empty());
    assert_eq!(rt.core().financial_revision(), after_idle);
    flush_core_events(rt);
    sim.ack();
    refresh_wallet(&mut sim.rt);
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
