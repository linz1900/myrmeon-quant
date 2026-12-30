use super::*;
use myrmeon_core::fixed::{Cash, Price, Qty};
use myrmeon_core::ids::{ClientOrderId, InstrumentId, Product, Side, VenueId};
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

#[path = "shared_paper_gateway_tests.rs"]
mod shared_paper_gateway;

struct CountWrites(AtomicUsize);

impl VenueTransport for CountWrites {
    fn send_order(&self, _message: &Json, first: &mut FirstWrite<'_>) -> std::io::Result<()> {
        first(&mut || {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(1)
        })?;
        Ok(())
    }

    fn endpoint(&self) -> String {
        "controlled-writer".into()
    }
}

struct PauseFirst {
    id: LogicalOrderId,
    paused: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl WriterBarrier for PauseFirst {
    fn reached(&self, point: WriterBarrierPoint, order: &ApprovedOrderRef) {
        if point == WriterBarrierPoint::BeforeFirstWrite && order.logical_order_id == self.id {
            self.paused.send(()).unwrap();
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
        }
    }
}

fn approved(strategy: &StrategyId, name: &str) -> ApprovedOrderRef {
    ApprovedOrderRef {
        buy_budget: None,
        native_order: None,
        perp_estimate: None,
        close_authority_ref: None,
        mode: Mode::LiveControlled,
        domain: RiskDomainId::new("capital-test").unwrap(),
        logical_order_id: LogicalOrderId(Digest::of(name.as_bytes())),
        client_order_id: ClientOrderId::from_encoded(name).unwrap(),
        logical_payload_digest: Digest::of(name.as_bytes()),
        economic_revision: 1,
        deadline_mono_ns: i64::MAX,
        auth_generation: 1,
        risk_contract_version: "risk/1".into(),
        strategy_instance: strategy.clone(),
        venue: VenueId::new("binance-spot").unwrap(),
        instrument: InstrumentId::new("BTCUSDT").unwrap(),
        product: Product::Spot,
        side: Side::Buy,
        price: Price::parse("101").unwrap(),
        qty: Qty::parse("1").unwrap(),
        reserved_cash: Cash::parse("101").unwrap(),
        reserved_qty: Qty::ZERO,
        perp_options: Default::default(),
        reserved_fee: Cash::ZERO,
    }
}

#[cfg(feature = "interval")]
#[test]
fn interval_book_gap_stops_before_first_byte() {
    interval_series_fence(false);
}

#[cfg(feature = "interval")]
#[test]
fn interval_old_window_uncertainty_invalidates_queued_and_waiting_orders() {
    interval_series_fence(true);
}

#[cfg(feature = "interval")]
fn interval_series_fence(uncertain: bool) {
    let strategy = StrategyId::new("pair").unwrap();
    let old = approved(&strategy, "old");
    let (paused_tx, paused) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let config = GatewayWriterConfig::new(
        "gw-capital-boundary",
        Mode::LiveControlled,
        "acct",
        "controlled-writer",
    )
    .with_test_barrier(Arc::new(PauseFirst {
        id: old.logical_order_id,
        paused: paused_tx,
        release: Mutex::new(release_rx),
    }));
    let venue = Arc::new(CountWrites(AtomicUsize::new(0)));
    let (events_tx, events) = mpsc::channel();
    let clock = AuthorityClockHandle::new("capital-boundary");
    let writer = GatewayWriter::spawn(
        config,
        venue.clone(),
        clock,
        Box::new(move |event| {
            let _ = events_tx.send(event);
        }),
    );
    assert_eq!(writer.submit_with_capital_lease(old.clone(), None, 0, None),
        SubmitAttemptOutcome::PendingHandoff);
    paused.recv_timeout(Duration::from_secs(5)).unwrap();
    let waiting = approved(&strategy, "next-window");
    if uncertain {
        writer.fence_series_risk(&strategy, std::iter::once(waiting.logical_order_id));
    } else {
        writer.invalidate_series_order(old.logical_order_id);
    }
    release.send(()).unwrap();
    let GatewayEvent::Fact(fact) = events.recv_timeout(Duration::from_secs(5)).unwrap() else {
        panic!("missing interval disposition");
    };
    assert_eq!(fact.kind, TransportKind::ProvenNotSent);
    let reason = if uncertain { NotSentReason::RiskRestricted } else { NotSentReason::IntervalBookInvalidated };
    assert_eq!(fact.wire_digest, reason.wire_digest());
    if uncertain {
        assert_eq!(writer.submit_with_capital_lease(waiting.clone(), None, 0, None),
            SubmitAttemptOutcome::PendingHandoff);
        let GatewayEvent::Fact(next) = events.recv_timeout(Duration::from_secs(5)).unwrap() else {
            panic!("missing decision after ACK");
        };
        assert_eq!(next.logical_order_id, waiting.logical_order_id);
        assert_eq!(next.kind, TransportKind::ProvenNotSent);
        assert_eq!(next.wire_digest, NotSentReason::RiskRestricted.wire_digest());
    }
    assert_eq!(venue.0.load(Ordering::Relaxed), 0);
    let gate = writer.lock_gate();
    assert_eq!(gate.authority_blocker(&old, &writer.lane(), 1, gate.grant_for(&strategy),
        None, None, true, &writer.clock.now()), None);
}

#[test]
fn restored_capital_risk_never_revives_a_queued_placement() {
    struct Peer(Mutex<Vec<String>>);
    impl VenueTransport for Peer {
        fn endpoint(&self) -> String {
            "controlled-writer".into()
        }
        fn send_order(&self, message: &Json, first: &mut FirstWrite<'_>) -> std::io::Result<()> {
            let id = message.str_field("logical_order_id").unwrap().to_owned();
            first(&mut || {
                self.0.lock().unwrap().push(id.clone());
                Ok(1)
            })?;
            if id == Digest::of(b"ambiguous").hex() {
                return Err(std::io::ErrorKind::ConnectionReset.into());
            }
            Ok(())
        }
    }
    for ambiguous in [false, true] {
        let owner = StrategyId::new("leased").unwrap();
        let old = approved(&owner, "queued");
        let fresh = approved(&owner, "fresh");
        let mut other = approved(&owner, "ambiguous");
        other.instrument = InstrumentId::new("ETHUSDT").unwrap();
        let (reached, paused) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let mut config = GatewayWriterConfig::new(
            "risk-revision",
            Mode::LiveControlled,
            "acct",
            "controlled-writer",
        );
        config.send_workers = 2;
        let config = config.with_test_barrier(Arc::new(PauseFirst {
            id: old.logical_order_id,
            paused: reached,
            release: Mutex::new(wait),
        }));
        let peer = Arc::new(Peer(Mutex::new(Vec::new())));
        let mut writer = GatewayWriter::spawn(
            config,
            peer.clone(),
            AuthorityClockHandle::new("risk-revision"),
            Box::new(move |e| tx.send(e).unwrap()),
        );
        let lease = Digest::of(b"same-lease");
        writer.bind_capital_lease(
            &owner,
            lease,
            crate::jsonutil::now_ns() + 10_000_000_000,
            None,
        );
        let submit = |order| {
            assert_eq!(
                writer.submit_with_capital_lease(order, None, 0, Some(lease)),
                SubmitAttemptOutcome::PendingHandoff
            )
        };
        let fact = |order: &ApprovedOrderRef, kind| {
            let GatewayEvent::Fact(f) = rx.recv_timeout(Duration::from_secs(3)).unwrap() else {
                panic!()
            };
            assert_eq!((f.logical_order_id, f.kind), (order.logical_order_id, kind));
            f
        };
        submit(old.clone());
        paused.recv_timeout(Duration::from_secs(3)).unwrap();
        let mut expected = Vec::new();
        if ambiguous {
            submit(other.clone());
            fact(&other, TransportKind::WriterStarted);
            let pending = fact(&other, TransportKind::PossiblySent);
            assert!(writer
                .lock_gate()
                .capital_unobserved_attempts
                .contains(&pending.attempt_id));
            writer.record_capital_attempt_observed(pending.attempt_id);
            assert!(writer.lock_gate().capital_unobserved_attempts.is_empty());
            expected.push(other.logical_order_id.hex());
        } else {
            writer.set_capital_risk_blocked(true);
            writer.set_capital_risk_blocked(false);
        }
        assert!(writer.capital_lease_active(&owner));
        release.send(()).unwrap();
        let refused = fact(&old, TransportKind::ProvenNotSent);
        assert_eq!(
            refused.wire_digest,
            NotSentReason::RiskRestricted.wire_digest()
        );
        assert_eq!(
            diagnostic_not_sent(refused.kind, refused.wire_digest),
            Some("RISK_RESTRICTED")
        );
        submit(fresh.clone());
        fact(&fresh, TransportKind::WriterStarted);
        fact(&fresh, TransportKind::HandedOff);
        expected.push(fresh.logical_order_id.hex());
        writer.shutdown();
        assert_eq!(*peer.0.lock().unwrap(), expected);
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn replaced_capital_lease_is_fenced_inside_first_write() {
    let strategy = StrategyId::new("stable-book").unwrap();
    let old = approved(&strategy, "old");
    let new = approved(&strategy, "new");
    let missing = approved(&strategy, "missing");
    let expired = approved(&strategy, "expired");
    let (paused_tx, paused) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let config = GatewayWriterConfig::new(
        "gw-capital-boundary",
        Mode::LiveControlled,
        "acct",
        "controlled-writer",
    )
    .with_test_barrier(Arc::new(PauseFirst {
        id: old.logical_order_id,
        paused: paused_tx,
        release: Mutex::new(release_rx),
    }));
    let venue = Arc::new(CountWrites(AtomicUsize::new(0)));
    let (events_tx, events) = mpsc::channel();
    let clock = AuthorityClockHandle::new("capital-boundary");
    let writer = GatewayWriter::spawn(
        config,
        venue.clone(),
        clock,
        Box::new(move |event| {
            let _ = events_tx.send(event);
        }),
    );
    let lease_one = Digest::of(b"lease-one");
    let lease_two = Digest::of(b"lease-two");
    let expiry = crate::jsonutil::now_ns() + 5_000_000_000;
    writer.bind_capital_lease(&strategy, lease_one, expiry, None);
    assert_eq!(
        writer.submit_with_capital_lease(old.clone(), None, 0, Some(lease_one)),
        SubmitAttemptOutcome::PendingHandoff
    );
    paused.recv_timeout(Duration::from_secs(5)).unwrap();
    writer.close_capital_lease(&strategy);
    writer.bind_capital_lease(&strategy, lease_two, expiry, None);
    release.send(()).unwrap();
    assert_eq!(
        writer.submit_with_capital_lease(missing.clone(), None, 0, None),
        SubmitAttemptOutcome::PendingHandoff
    );
    assert_eq!(
        writer.submit_with_capital_lease(new.clone(), None, 0, Some(lease_two)),
        SubmitAttemptOutcome::PendingHandoff
    );

    let mut dispositions = Vec::new();
    for _ in 0..4 {
        let GatewayEvent::Fact(fact) = events.recv_timeout(Duration::from_secs(5)).unwrap() else {
            panic!("expected actual writer transport fact");
        };
        if fact.kind == TransportKind::ProvenNotSent {
            assert_eq!(fact.wire_digest, NotSentReason::StrategyAuthorizationExpired.wire_digest());
        }
        dispositions.push((fact.logical_order_id, fact.kind));
    }
    assert_eq!(
        dispositions,
        vec![
            (old.logical_order_id, TransportKind::ProvenNotSent),
            (missing.logical_order_id, TransportKind::ProvenNotSent),
            (new.logical_order_id, TransportKind::WriterStarted),
            (new.logical_order_id, TransportKind::HandedOff),
        ]
    );
    assert_eq!(venue.0.load(Ordering::Relaxed), 1);

    let expired_lease = Digest::of(b"expired-lease");
    writer.bind_capital_lease(&strategy, expired_lease, crate::jsonutil::now_ns() - 1, None);
    assert_eq!(
        writer.submit_with_capital_lease(expired.clone(), None, 0, Some(expired_lease)),
        SubmitAttemptOutcome::PendingHandoff
    );
    let GatewayEvent::Fact(fact) = events.recv_timeout(Duration::from_secs(5)).unwrap() else {
        panic!("expected expired placement disposition");
    };
    assert_eq!(fact.wire_digest, NotSentReason::StrategyAuthorizationExpired.wire_digest());
    assert_eq!(
        (fact.logical_order_id, fact.kind),
        (expired.logical_order_id, TransportKind::ProvenNotSent)
    );
    {
        let gate = writer.lock_gate();
        let enqueue_grant = gate.grant_for(&strategy);
        let clock = writer.clock.now();
        assert_eq!(
            gate.authority_blocker(&new, &writer.lane(), 1, enqueue_grant, None, None, true, &clock),
            None
        );
    }
    assert_eq!(venue.0.load(Ordering::Relaxed), 1);
}

#[test]
fn parallel_instruments_keep_fifo_and_recheck_revoked_funds() {
    let a = StrategyId::new("held").unwrap();
    let b = StrategyId::new("fast").unwrap();
    let first = approved(&a, "slow");
    let next = approved(&a, "after");
    let mut other = approved(&b, "other");
    other.instrument = InstrumentId::new("ETHUSDT").unwrap();
    let (paused_tx, paused) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let mut config = GatewayWriterConfig::new("gw-parallel", Mode::LiveControlled, "acct", "controlled-writer")
        .with_test_barrier(Arc::new(PauseFirst {
            id: first.logical_order_id, paused: paused_tx, release: Mutex::new(release_rx),
        }));
    config.send_workers = 3;
    let venue = Arc::new(CountWrites(AtomicUsize::new(0)));
    let (tx, rx) = mpsc::channel();
    let mut writer = GatewayWriter::spawn(config, venue.clone(), AuthorityClockHandle::new("parallel"),
        Box::new(move |e| tx.send(e).unwrap()));
    let lease = Digest::of(b"current");
    for strategy in [&a, &b] {
        writer.bind_capital_lease(strategy, lease, crate::jsonutil::now_ns() + 10_000_000_000, None);
    }
    let submit = |order| assert_eq!(writer.submit_with_capital_lease(order, None, 0, Some(lease)), SubmitAttemptOutcome::PendingHandoff);
    submit(first.clone());
    paused.recv_timeout(Duration::from_secs(5)).unwrap();
    submit(next.clone());
    submit(first.clone());
    submit(other.clone());
    let expect = |seq, id, kind| {
        let GatewayEvent::Fact(fact) = rx.recv_timeout(Duration::from_secs(5)).unwrap() else { panic!() };
        assert_eq!((fact.writer_sequence, fact.logical_order_id, fact.kind), (seq, id, kind));
    };
    expect(1, other.logical_order_id, TransportKind::WriterStarted);
    expect(2, other.logical_order_id, TransportKind::HandedOff);
    writer.close_capital_lease(&a);
    release.send(()).unwrap();
    expect(3, first.logical_order_id, TransportKind::ProvenNotSent);
    expect(4, next.logical_order_id, TransportKind::ProvenNotSent);
    writer.shutdown();
    assert_eq!(venue.0.load(Ordering::Relaxed), 1);
    assert_eq!(writer.in_flight_count(), 0);
    assert!(rx.try_recv().is_err());
}

/// Synthetic writer soak, no adapter or exchange. Each product has an
/// independent stream, the fixture checks every start, handoff and sequence.
#[test]
#[ignore = "explicit offline stress run"]
fn execution_writer_soak() {
    let strategy = StrategyId::new("soak").unwrap();
    let mut cfg = GatewayWriterConfig::new("gw-soak", Mode::LiveControlled, "acct", "controlled-writer");
    cfg.send_workers = 4;
    cfg.rate_capacity = 500_000;
    cfg.rate_refill_per_second = 500_000;
    let venue = Arc::new(CountWrites(AtomicUsize::new(0)));
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let pending = Mutex::new(BTreeSet::new());
    let mut writer = GatewayWriter::spawn(cfg, venue.clone(), AuthorityClockHandle::new("soak"), Box::new(move |e| {
        let GatewayEvent::Fact(fact) = e else { panic!() };
        assert_eq!(fact.writer_sequence as usize, seen.fetch_add(1, Ordering::Relaxed)+1);
        let mut set = pending.lock().unwrap();
        match fact.kind {
            TransportKind::WriterStarted => assert!(set.insert(fact.logical_order_id)),
            TransportKind::HandedOff => assert!(set.remove(&fact.logical_order_id)),
            _ => panic!("unexpected transport outcome"),
        }
    }));
    let started = std::time::Instant::now();
    let seconds = std::env::var("MYRMEON_SOAK_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(0u64);
    for i in 0..100_000 {
        if seconds > 0 {
            std::thread::sleep((Duration::from_secs_f64(seconds as f64 * i as f64 / 100_000.0)).saturating_sub(started.elapsed()));
        }
        for (sym, product) in [("BTCUSDT", Product::Spot), ("ETHUSDT", Product::Perpetual), ("CLAIM", Product::PredictionClaim)] {
            let mut order = approved(&strategy, &format!("{sym}{i}"));
            order.instrument = InstrumentId::new(sym).unwrap();
            order.product = product;
            while !writer.submit(order.clone(), 0) {
                assert!(started.elapsed() < Duration::from_secs(seconds + 300));
                std::thread::sleep(Duration::from_micros(50));
            }
        }
    }
    writer.shutdown();
    assert_eq!(venue.0.load(Ordering::Relaxed), 300_000);
    assert_eq!(count.load(Ordering::Relaxed), 600_000);
    assert_eq!(writer.in_flight_count(), 0);
    println!("writer-only starts=300000 handoffs=300000 inflight=0 elapsed={:?}", started.elapsed());
}

#[test]
fn partial_error_fences_other_instrument_before_adapter_returns() {
    struct Broken(mpsc::Sender<()>, Mutex<mpsc::Receiver<()>>, AtomicUsize);
    impl VenueTransport for Broken {
        fn endpoint(&self) -> String { "controlled-writer".into() }
        fn send_order(&self, _: &Json, first: &mut FirstWrite<'_>) -> std::io::Result<()> {
            first(&mut || { self.2.fetch_add(1, Ordering::Relaxed); Ok(1) })?;
            let err = first(&mut || Err(std::io::ErrorKind::ConnectionReset.into())).unwrap_err();
            self.0.send(()).unwrap();
            self.1.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
            Err(err)
        }
    }
    let strategy = StrategyId::new("same-funds").unwrap();
    let a = approved(&strategy, "partial");
    let mut b = approved(&strategy, "blocked");
    b.instrument = InstrumentId::new("ETHUSDT").unwrap();
    let (notify, failed) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let venue = Arc::new(Broken(notify, Mutex::new(wait), AtomicUsize::new(0)));
    let mut cfg = GatewayWriterConfig::new("gw-prefix", Mode::LiveControlled, "acct", "controlled-writer");
    cfg.send_workers = 2;
    let (tx, rx) = mpsc::channel();
    let mut writer = GatewayWriter::spawn(cfg, venue.clone(), AuthorityClockHandle::new("prefix"),
        Box::new(move |e| tx.send(e).unwrap()));
    let lease = Digest::of(b"funds");
    writer.bind_capital_lease(&strategy, lease, crate::jsonutil::now_ns()+10_000_000_000, None);
    let submit = |o| assert_eq!(writer.submit_with_capital_lease(o, None, 0, Some(lease)), SubmitAttemptOutcome::PendingHandoff);
    submit(a.clone());
    failed.recv_timeout(Duration::from_secs(5)).unwrap();
    submit(b.clone());
    let event = || match rx.recv_timeout(Duration::from_secs(3)).unwrap() {
        GatewayEvent::Fact(f) => (f.logical_order_id, f.kind),
        _ => panic!(),
    };
    assert_eq!(event(), (a.logical_order_id, TransportKind::WriterStarted));
    let blocked = event();
    release.send(()).unwrap();
    assert_eq!(blocked, (b.logical_order_id, TransportKind::ProvenNotSent));
    assert_eq!(event(), (a.logical_order_id, TransportKind::PossiblySent));
    writer.shutdown();
    assert_eq!(venue.2.load(Ordering::Relaxed), 1);
}

#[test]
fn panic_after_prefix_closes_queue_and_keeps_the_possible_send() {
    struct Panics(AtomicUsize);
    impl VenueTransport for Panics {
        fn endpoint(&self) -> String { "controlled-writer".into() }
        fn send_order(&self, _: &Json, first: &mut FirstWrite<'_>) -> std::io::Result<()> {
            first(&mut || { self.0.fetch_add(1, Ordering::Relaxed); Ok(1) })?;
            panic!("scripted panic outside write callback");
        }
    }
    let s = StrategyId::new("panic").unwrap();
    let a = approved(&s, "prefix-panic");
    let b = approved(&s, "after-panic");
    let (tx, rx) = mpsc::channel();
    let venue = Arc::new(Panics(AtomicUsize::new(0)));
    let mut cfg = GatewayWriterConfig::new("gw-panic", Mode::LiveControlled, "acct", "controlled-writer");
    cfg.send_workers = 2;
    let mut writer = GatewayWriter::spawn(cfg, venue.clone(), AuthorityClockHandle::new("panic"),
        Box::new(move |e| tx.send(e).unwrap()));
    assert!(writer.submit(a.clone(), 0));
    let mut facts = Vec::new();
    let mut notified = false;
    for _ in 0..3 {
        match rx.recv_timeout(Duration::from_secs(3)).unwrap() {
            GatewayEvent::Fact(f) => facts.push(f.kind),
            GatewayEvent::RefusedCancelOpen(_) => panic!("unexpected cancellation proof"),
            GatewayEvent::TransportError(_) => notified = true,
        }
    }
    assert!(notified);
    assert_eq!(facts, [TransportKind::WriterStarted, TransportKind::PossiblySent]);
    assert!(!writer.submit(b, 0));
    writer.shutdown();
    assert_eq!(venue.0.load(Ordering::Relaxed), 1);
    assert_eq!(writer.in_flight_count(), 0);
}

#[test]
fn risk_change_and_recovery_do_not_revive_queued_authority() {
    blocked_after_queue(None)
}
#[test]
fn operator_reduce_only_blocks_queued_opens_but_allows_covered_sales() {
    blocked_after_queue_with_reduction(None, true)
}
#[cfg(feature="interval")]
#[test]
fn interval_opposite_reader_eof_precedes_priority_ack_and_first_write(){
    blocked_after_queue(Some(1))
}
#[cfg(feature="interval")]
#[test]
fn interval_worker_eof_precedes_priority_ack_and_first_write(){
    blocked_after_queue(Some(2))
}
fn blocked_after_queue(eof:Option<usize>){
    blocked_after_queue_with_reduction(eof, false)
}
fn blocked_after_queue_with_reduction(eof:Option<usize>,manual:bool){
    let strategy = StrategyId::new("stable-book").unwrap();
    let mut old = approved(&strategy, "old");
    let mut new = approved(&strategy, "new");
    if manual {
        old.product=Product::PredictionClaim;
        new.product=Product::PredictionClaim;
        new.side=Side::Sell;
    }


    let (paused_tx, paused) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let config = GatewayWriterConfig::new(
        "gw-capital-boundary",
        Mode::LiveControlled,
        "acct",
        "controlled-writer",
    )
    .with_test_barrier(Arc::new(PauseFirst {
        id: old.logical_order_id,
        paused: paused_tx,
        release: Mutex::new(release_rx),
    }));
    let venue = Arc::new(CountWrites(AtomicUsize::new(0)));
    let (events_tx, events) = mpsc::channel();
    let clock = AuthorityClockHandle::new("capital-boundary");
    let writer = GatewayWriter::spawn(
        config,
        venue.clone(),
        clock,
        Box::new(move |event| {
            let _ = events_tx.send(event);
        }),
    );

    let send = |o|assert_eq!(writer.submit_with_capital_lease(o,None,0,None),SubmitAttemptOutcome::PendingHandoff);
    let closed=Arc::new(std::sync::atomic::AtomicBool::new(false));
    #[cfg(feature="interval")]
    if let Some(index)=eof {
        let mut sessions=[Arc::default(),Arc::default(),Arc::default()];
        sessions[index]=closed.clone();
        writer.bind_series_sessions(old.logical_order_id,sessions);
    }
    send(old.clone());
    paused.recv_timeout(Duration::from_secs(5)).unwrap();
    if eof.is_some() {
        closed.store(true,Ordering::Release);
        #[cfg(feature="interval")]
        writer.bind_series_sessions(old.logical_order_id,[Arc::default(),Arc::default(),Arc::default()]);
    }else if manual{
        let mut fence=crate::account_watch::Fence::default();
        fence.manual_reducing=Some(strategy.clone());
        assert!(fence.order(&old,0));
        assert!(!fence.order(&new,0));
        assert!(!fence.order(&approved(&StrategyId::new("other").unwrap(),"other"),0));
        writer.set_risk_fence(fence);
    }else{
    let mut fence=crate::account_watch::Fence::default();
    fence.strategies.insert(strategy.clone());
    writer.set_risk_fence(fence);
    writer.set_risk_fence(Default::default());
    }
    release.send(()).unwrap();
    send(new.clone());
    for (order,expected) in [(&old,TransportKind::ProvenNotSent),(&new,TransportKind::WriterStarted),(&new,TransportKind::HandedOff)] {
        let GatewayEvent::Fact(fact)=events.recv_timeout(Duration::from_secs(5)).unwrap() else { panic!("expected writer fact") };
        assert_eq!((fact.logical_order_id,fact.kind),(order.logical_order_id,expected));
    }
    assert_eq!(venue.0.load(Ordering::Relaxed),1);
}
#[test]
fn account_proof_expiry_and_actual_reduction() {
    let strategy=StrategyId::new("target").unwrap();
    let mut order=approved(&strategy,"held");
    let mut f=crate::account_watch::Fence{valid_until:Some(12),..Default::default()};
    f.proof_generation=Some(order.auth_generation+1);
    assert!(f.order(&order,11));
    f.proof_generation=Some(order.auth_generation);
    assert!(!f.order(&order,11));
    assert!(f.order(&order,12));
    order.side=Side::Sell;
    assert!(!f.order(&order,13));
    order.product=Product::Perpetual;
    assert!(f.order(&order,13));
    order.perp_options.reduce_only=true;
    assert!(!f.order(&order,13));
    f.conflict=true;
    assert!(f.order(&order,13));
}

// Simulate the approved targets at the shared writer boundary. No venue socket.
#[test]
fn t26_scoped_resume_order_and_stop_at_first_write() {
    for case in [
        "manual",
        "strategy",
        "manual-first",
        "strategy-first",
        "concurrent",
    ] {
        let manual = StrategyId::new("desk-tickets").unwrap();
        let a = StrategyId::new("A").unwrap();
        let b = StrategyId::new("B").unwrap();
        let (paused_tx, paused) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let mut racing = approved(&a, "racing");
        racing.auth_generation = 2;
        let config = GatewayWriterConfig::new(
            "gw-scoped-restart",
            Mode::LiveControlled,
            "acct",
            "controlled-writer",
        )
        .with_test_barrier(Arc::new(PauseFirst {
            id: racing.logical_order_id,
            paused: paused_tx,
            release: Mutex::new(release_rx),
        }));
        let venue = Arc::new(CountWrites(AtomicUsize::new(0)));
        let (tx, rx) = mpsc::channel();
        let writer = GatewayWriter::spawn(
            config,
            venue.clone(),
            AuthorityClockHandle::new("scoped-restart"),
            Box::new(move |event| {
                let _ = tx.send(event);
            }),
        );
        let stale = writer.authority("old-epoch");
        writer.stop();
        writer.set_auth_generation(2);
        // Account readiness and an individual sender's permission are independent.
        writer.resume();
        for target in [&manual, &a, &b] {
            writer.stop_strategy(target, "awaiting-approval");
        }
        assert!(
            writer
                .resume_with_authority(StopTarget::strategy(&b), &stale)
                .is_err()
        );
        let enable = |id: &StrategyId| {
            let proof = writer.authority(id.as_str());
            assert_eq!(
                writer.resume_with_authority(StopTarget::strategy(id), &proof),
                Ok(1)
            );
        };
        let fetch = |order: &ApprovedOrderRef, kind| {
            let GatewayEvent::Fact(fact) = rx.recv_timeout(Duration::from_secs(5)).unwrap() else {
                panic!("expected transport fact")
            };
            assert_eq!(
                (fact.logical_order_id, fact.kind),
                (order.logical_order_id, kind),
                "{case}"
            );
        };
        let enqueue = |order: &ApprovedOrderRef| {
            assert_eq!(
                writer.submit_with_capital_lease(order.clone(), None, 0, None),
                SubmitAttemptOutcome::PendingHandoff
            );
        };
        let check = |id: &StrategyId, name, allowed: bool| {
            assert_eq!(writer.is_strategy_stopped(id), !allowed, "{case}");
            let mut order = approved(id, name);
            order.auth_generation = 2;
            let before = venue.0.load(Ordering::SeqCst);
            enqueue(&order);
            if allowed {
                fetch(&order, TransportKind::WriterStarted);
                fetch(&order, TransportKind::HandedOff);
            } else {
                fetch(&order, TransportKind::ProvenNotSent);
            }
            assert_eq!(
                venue.0.load(Ordering::SeqCst),
                before + usize::from(allowed),
                "{case}"
            );
        };
        if case == "concurrent" {
            std::thread::scope(|s| {
                s.spawn(|| enable(&manual));
                s.spawn(|| enable(&a));
            });
        } else {
            let (first, second) = if case.starts_with("manual") {
                (&manual, &a)
            } else {
                (&a, &manual)
            };
            enable(first);
            check(first, "first", true);
            check(second, "notyet", false);
            check(&b, "excluded", false);
            if case.ends_with("-first") {
                enable(second);
            }
        }
        check(&manual, "manual", case != "strategy");
        check(&a, "strategy", case != "manual");
        check(&b, "denied", false);
        if case == "manual" {
            continue;
        }
        let before = venue.0.load(Ordering::SeqCst);
        enqueue(&racing);
        paused.recv_timeout(Duration::from_secs(5)).unwrap();
        writer.stop();
        release.send(()).unwrap();
        fetch(&racing, TransportKind::ProvenNotSent);
        assert_eq!(venue.0.load(Ordering::SeqCst), before);
        assert_eq!(writer.auth_generation(), 2);
        assert!(writer.is_stopped());
        // Late sender approvals may release a scoped hold, never the lane STOP.
        writer.stop_strategy(&a, "retiring");
        enable(&a);
        check(&a, "retired", false);
        check(&manual, "manualstopped", false);
        check(&b, "excludedstopped", false);
        assert_eq!(venue.0.load(Ordering::SeqCst), before);
    }
}


#[test]
fn shutdown_waits_for_every_claim_and_queued_verdict() {
    // Block all writers after their claim on different instruments. A second
    // round for the same keys is now queued, with no writer able to take it.
    struct PauseClaims(mpsc::Sender<()>, Mutex<mpsc::Receiver<()>>);
    impl WriterBarrier for PauseClaims {
        fn reached(&self, point: WriterBarrierPoint, _: &ApprovedOrderRef) {
            if point == WriterBarrierPoint::BeforeFirstWrite {
                self.0.send(()).unwrap();
                self.1.lock().unwrap().recv_timeout(Duration::from_secs(10)).unwrap();
            }
        }
    }
    let strategy = StrategyId::new("boundary").unwrap();
    for count in [1, 4, 16] {
        let (held, pauses) = mpsc::channel();
        let (release, waiting) = mpsc::channel();
        let mut config = GatewayWriterConfig::new(
            "gw-boundary", Mode::LiveControlled, "acct", "controlled-writer",
        ).with_test_barrier(Arc::new(PauseClaims(held, Mutex::new(waiting))));
        config.send_workers = count;
        let venue = Arc::new(CountWrites(AtomicUsize::new(0)));
        let (tx, events) = mpsc::channel();
        let mut writer = GatewayWriter::spawn(config, venue.clone(),
            AuthorityClockHandle::new("gateway-boundary"),
            Box::new(move |event| tx.send(event).unwrap()));
        for round in 0..2 {
            for i in 0..count {
                let mut order = approved(&strategy, &format!("order{round}n{i}"));
                order.instrument = InstrumentId::new(format!("TEST{i}")).unwrap();
                assert!(writer.submit(order, 0));
            }
            if round == 0 {
                for _ in 0..count { pauses.recv_timeout(Duration::from_secs(5)).unwrap(); }
            }
        }
        assert!(writer.begin_drain().is_none());
        writer.stop();
        let join = writer.begin_drain().unwrap();
        assert!(!join.is_finished());
        for _ in 0..count { release.send(()).unwrap(); }
        join.join().unwrap();
        let mut orders = BTreeSet::new();
        for (i, event) in events.try_iter().enumerate() {
            let GatewayEvent::Fact(fact) = event else { panic!("writer failure"); };
            assert_eq!(fact.kind, TransportKind::ProvenNotSent);
            assert_eq!(fact.writer_sequence, i as u64 + 1);
            assert!(orders.insert(fact.logical_order_id));
        }
        assert_eq!(orders.len(), 2 * count);
        assert_eq!(venue.0.load(Ordering::Acquire), 0);
        assert_eq!(writer.in_flight_count(), 0);
    }
}

#[test]
fn shutdown_waits_for_last_callback_even_when_in_flight_is_zero() {
    let strategy = StrategyId::new("boundary").unwrap();
    let (paused, held) = mpsc::channel();
    let (release, waiting) = mpsc::channel();
    let mut writer = GatewayWriter::spawn(
        GatewayWriterConfig::new("gw-boundary", Mode::LiveControlled, "acct", "controlled-writer"),
        Arc::new(CountWrites(AtomicUsize::new(0))),
        AuthorityClockHandle::new("gateway-boundary"),
        Box::new(move |event| {
            if let GatewayEvent::Fact(fact) = event {
                if fact.kind == TransportKind::HandedOff {
                    paused.send(()).unwrap();
                    waiting.recv_timeout(Duration::from_secs(5)).unwrap();
                }
            }
        }));
    assert!(writer.submit(approved(&strategy, "order"), 0));
    held.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(writer.in_flight_count(), 0);
    writer.stop();
    let join = writer.begin_drain().unwrap();
    assert!(!join.is_finished());
    release.send(()).unwrap();
    join.join().unwrap();
}

#[test]
fn shutdown_waits_for_last_post_write_verdict() {
    shutdown_with_held_writers(DrainPause::AfterWrite);
}

#[test]
fn shutdown_waits_for_last_worker_after_all_handoffs() {
    shutdown_with_held_writers(DrainPause::AfterHandoff);
}

#[derive(Clone, Copy, PartialEq)]
enum DrainPause {
    AfterWrite,
    AfterHandoff,
}

fn shutdown_with_held_writers(phase: DrainPause) {
    const WAIT: Duration = Duration::from_secs(10);

    struct HeldVenue {
        phase: DrainPause,
        writes: AtomicUsize,
        paused: mpsc::Sender<mpsc::Sender<()>>,
        resumed: mpsc::Sender<()>,
    }

    impl HeldVenue {
        fn pause(&self) {
            let (release, waiting) = mpsc::channel();
            self.paused.send(release).unwrap();
            waiting.recv_timeout(WAIT).unwrap();
            self.resumed.send(()).unwrap();
        }
    }

    impl VenueTransport for HeldVenue {
        fn send_order(&self, _: &Json, first: &mut FirstWrite<'_>) -> std::io::Result<()> {
            first(&mut || {
                self.writes.fetch_add(1, Ordering::Relaxed);
                Ok(1)
            })?;
            // The synthetic write and WriterStarted have completed outside
            // this wait. No writer holds the first-write gate while paused.
            if self.phase == DrainPause::AfterWrite {
                self.pause();
            }
            Ok(())
        }

        fn endpoint(&self) -> String {
            "controlled-writer".into()
        }
    }

    impl WriterBarrier for HeldVenue {
        fn reached(&self, point: WriterBarrierPoint, _: &ApprovedOrderRef) {
            if self.phase == DrainPause::AfterHandoff && point == WriterBarrierPoint::HandoffAfter {
                self.pause();
            }
        }
    }

    let strategy = StrategyId::new("boundary").unwrap();
    for count in [1, 4, 16] {
        let (paused, holds) = mpsc::channel();
        let (resumed, exits) = mpsc::channel();
        let venue = Arc::new(HeldVenue {
            phase, writes: AtomicUsize::new(0), paused, resumed,
        });
        let mut config = GatewayWriterConfig::new(
            "gw-boundary", Mode::LiveControlled, "acct", "controlled-writer",
        ).with_test_barrier(venue.clone());
        config.send_workers = count;
        let (tx, events) = mpsc::channel();
        let mut writer = GatewayWriter::spawn(config, venue.clone(),
            AuthorityClockHandle::new("gateway-boundary"),
            Box::new(move |event| tx.send(event).unwrap()));
        let mut expected = BTreeSet::new();
        for i in 0..count {
            let mut order = approved(&strategy, &format!("written{i}"));
            order.instrument = InstrumentId::new(format!("TEST{i}")).unwrap();
            assert!(expected.insert(order.logical_order_id));
            assert!(writer.submit(order, 0));
        }
        let mut releases: Vec<_> = (0..count).map(|_| holds.recv_timeout(WAIT).unwrap()).collect();
        let last = releases.pop().unwrap();
        assert_eq!(venue.writes.load(Ordering::Acquire), count);

        let mut starts = expected.clone();
        let mut handoffs = expected;
        let mut sequence = 0;
        let mut next_fact = || {
            let GatewayEvent::Fact(fact) = events.recv_timeout(WAIT).unwrap() else {
                panic!("unexpected writer failure");
            };
            sequence += 1;
            assert_eq!(fact.writer_sequence, sequence);
            assert_eq!(fact.attempt_id, SendAttemptId::derive(fact.logical_order_id, 1, 0));
            fact
        };
        let after_write = phase == DrainPause::AfterWrite;
        for _ in 0..if after_write { count } else { 2 * count } {
            let fact = next_fact();
            match fact.kind {
                TransportKind::WriterStarted => assert!(starts.remove(&fact.logical_order_id)),
                TransportKind::HandedOff if !after_write => {
                    assert!(!starts.contains(&fact.logical_order_id));
                    assert!(handoffs.remove(&fact.logical_order_id));
                }
                _ => panic!("unexpected fact before STOP"),
            }
        }
        assert!(starts.is_empty());
        assert!(events.try_recv().is_err());
        assert_eq!(writer.in_flight_count(), if after_write { count as u64 } else { 0 });
        writer.stop();
        // Probe STOP while dispatch is still open. Keep the post-handoff
        // case free of queued work so only worker retirement can hold it.
        let probe = approved(&strategy, "stopped");
        if after_write {
            assert!(writer.submit(probe.clone(), 0));
        }
        let join = writer.begin_drain().unwrap();
        assert!(!writer.submit(approved(&strategy, "closed"), 0));
        assert!(!join.is_finished());
        for release in releases {
            release.send(()).unwrap();
            exits.recv_timeout(WAIT).unwrap();
        }
        if after_write {
            // A released worker can also drain the STOP probe. With one
            // writer that verdict necessarily follows the last handoff.
            let mut check_outcome = |fact: TransportFact| {
                if fact.logical_order_id == probe.logical_order_id {
                    assert_eq!(fact.kind, TransportKind::ProvenNotSent);
                    assert_eq!(fact.wire_digest, NotSentReason::StopClosed.wire_digest());
                } else {
                    assert_eq!(fact.kind, TransportKind::HandedOff);
                    assert!(handoffs.remove(&fact.logical_order_id));
                }
            };
            if count > 1 {
                for _ in 0..count {
                    check_outcome(next_fact());
                }
            }
            assert_eq!(writer.sent_count(), count as u64 - 1);
            assert_eq!(writer.in_flight_count(), 1);
            assert!(!join.is_finished());
            last.send(()).unwrap();
            check_outcome(next_fact());
            if count == 1 {
                check_outcome(next_fact());
            }
        } else {
            assert!(handoffs.is_empty());
            assert_eq!(writer.in_flight_count(), 0);
            assert!(!join.is_finished());
            last.send(()).unwrap();
        }
        exits.recv_timeout(WAIT).unwrap();
        let (done, finished) = mpsc::channel();
        thread::spawn(move || done.send(join.join().is_ok()).unwrap());
        assert!(finished.recv_timeout(WAIT).unwrap());
        assert!(handoffs.is_empty());
        assert!(events.try_recv().is_err());
        assert_eq!(writer.attempted_count(), count as u64 + u64::from(after_write));
        assert_eq!(writer.send_started_count(), count as u64);
        assert_eq!(writer.sent_count(), count as u64);
        assert_eq!(writer.in_flight_count(), 0);
        assert_eq!(venue.writes.load(Ordering::Acquire), count);
    }
}
