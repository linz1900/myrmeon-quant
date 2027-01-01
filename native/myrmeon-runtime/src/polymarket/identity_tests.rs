//! Faults on the actual writer thread, before any HTTP order prefix.
use super::*;
use crate::{
    gateway::{GatewayEvent, GatewayWriter, GatewayWriterConfig},
    jsonutil::durable_fault::{self, Step},
    polymarket::clob::tests::{peer, request_head, respond},
    recovery::RecoveryOrderState,
};
use myrmeon_core::{
    core::{cut_ref, descriptor_for, proposal_for, EconomicCoreConfig},
    event::{Action, ApprovedOrderRef, TransportKind},
    ids::{ChannelId, DecisionKey, DecisionSlot, LogicalRunId, ScopeId, StrategyId, TriggerKey},
    risk::{CapitalAuthorization, RiskLimits},
    time::{AuthorityClock, AuthorityClockHandle},
};
use std::{io::Read, net::TcpListener, sync::Mutex};

struct WriterProbe {
    venue: Arc<Transport>,
    path: PathBuf,
    step: Step,
    implicit: bool,
    first_calls: AtomicUsize,
    errors: mpsc::Sender<String>,
}

impl VenueTransport for WriterProbe {
    fn endpoint(&self) -> String {
        self.venue.endpoint()
    }

    fn send_order(&self, msg: &Json, first: &mut FirstWrite<'_>) -> io::Result<()> {
        durable_fault::during(&self.path, self.step, || {
            let result = self.venue.send_order(msg, &mut |write| {
                self.first_calls.fetch_add(1, Ordering::SeqCst);
                if self.implicit {
                    // A separate negative control proves that the implicit
                    // order got as far as the first-write gate without saving.
                    return Err(io::Error::other("implicit FAK stopped at first write"));
                }
                first(write)
            });
            if let Err(e) = &result {
                self.errors.send(e.to_string()).unwrap();
            }
            result
        })
    }
}

pub(super) fn transport(clob: &TcpListener, claim: &OutcomeAsset, dir: PathBuf) -> Arc<Transport> {
    let addr = clob.local_addr().unwrap();
    let key = SigningKey::from_slice(&[0x11; 32]).unwrap();
    let wallet = Wallet::eoa(eoa_address(&key));
    Arc::new(Transport {
        scheduler: crate::reconciliation::Scheduler::new().unwrap(),
        addr: addr.to_string(),
        capability: "pm5-synthetic".into(),
        stream: Mutex::new(None),
        client: Arc::new(Client {
            live: false,
            credential: None,
            clob: Clob::controlled(
                addr,
                include_bytes!("../../tests/binance_fixture/ca.der").to_vec(),
                wallet.signer.to_checksum(None),
                OWNER.into(),
                b"public-fixture-only".to_vec(),
                "controlled".into(),
                Duration::from_secs(3),
            )
            .unwrap(),
            rpc_url: "http://127.0.0.1:1/".into(),
            rpc: ureq::Agent::new_with_defaults(),
            key,
            wallet,
            venue: VenueId::new("polymarket").unwrap(),
            account: AccountId::new("pm5-synthetic").unwrap(),
            timeline: TimelineId::new("pm5").unwrap(),
            claims: BTreeMap::from([(
                claim.instrument.clone(),
                (claim.clone(), Price::parse("0.01").unwrap()),
            )]),
            rolling_claims: Default::default(),
            rules: Default::default(),
            claim_fees: Default::default(),
            fee_bps: Bps(100),
            order_identities: dir,
            sink: Arc::new(|_| panic!("unsent intent produced an adapter event")),
            stopping: AtomicBool::new(false),
            active: AtomicUsize::new(0),
            capacity: 1,
            poll: Duration::from_secs(10),
            hints: None,
            rate_until: Mutex::new(None),
            cancel_monitors: Default::default(),
        }),
    })
}

pub(super) fn authorize(
    clock: &AuthorityClockHandle,
    claim: &OutcomeAsset,
    kind: Option<OrderKind>,
    side: Side,
) -> (EconomicCore, EconomicCore, ApprovedOrderRef, LogicalTime) {
    let id = claim.instrument.clone();
    let name = id.as_str();
    let run = LogicalRunId::new("pm5-synthetic").unwrap();
    let strategy = StrategyId::new("pm5-book").unwrap();
    let timeline = TimelineId::new("pm5").unwrap();
    let quote = AssetId::new("pUSD").unwrap();
    let amount = Cash::parse("20").unwrap();
    let product = Product::PredictionClaim;
    let venue = VenueId::new("polymarket").unwrap();
    let config = EconomicCoreConfig {
        descriptor: descriptor_for(
            "pm5",
            "pm5-risk",
            Mode::LiveControlled,
            "polymarket",
            "pm5-synthetic",
            name,
            product,
            &[name, "pUSD"],
        )
        .unwrap(),
        base: AssetId::new(name).unwrap(),
        quote: quote.clone(),
        fee_bps: Bps(100),
        limits: RiskLimits::default(),
        capital: CapitalAuthorization::fixed(amount),
        client_namespace: "pm5".into(),
        logical_run: run.clone(),
        next_client_ordinal: 1,
        order_deadline_ns: 10_000_000_000,
        risk_contract_version: "risk/1".into(),
    };
    let mut core = EconomicCore::new(config, timeline.clone()).unwrap();
    core.install_balance(&quote, amount).unwrap();
    core.allocate(&strategy, &quote, amount).unwrap();
    if side == Side::Sell {
        let token = AssetId::new(name).unwrap();
        core.install_balance(&token, amount).unwrap();
        core.allocate_inventory(&strategy, &token, amount, Cash::parse("4").unwrap())
            .unwrap();
    }
    let price = Price::parse("0.5").unwrap();
    let total = Cash::parse("5.05").unwrap();
    let action = if let Some(kind) = kind {
        let budget = side == Side::Buy && !kind.rests();
        Action::PlaceNative {
            venue,
            instrument: id,
            product,
            side,
            price,
            qty: if budget {
                Qty::ZERO
            } else {
                Qty::parse("10").unwrap()
            },
            total_pusd: budget.then_some(total),
            reduce_only: false,
            native_order: NativeOrder {
                order_type: kind.as_str().into(),
                expiration: (kind == OrderKind::Gtd).then(|| jsonutil::now_ns() / 1_000_000_000 + 1800),
                post_only: kind.rests().then_some(true),
                ..Default::default()
            },
        }
    } else {
        Action::BuyFakBudget {
            venue,
            instrument: id,
            product,
            price,
            total,
        }
    };
    let trigger = TriggerKey {
        mode: Mode::LiveControlled,
        logical_run: run.clone(),
        scope: ScopeId::new("pm5").unwrap(),
        schedule_digest: Digest::of(b"pm5"),
        channel: ChannelId::new("book").unwrap(),
        canonical_occurrence_key: "1".into(),
    };
    let key = DecisionKey {
        strategy_id: strategy.clone(),
        strategy_version: "1".into(),
        trigger_digest: trigger.digest(),
        predecessor_revision: 0,
        decision_slot: DecisionSlot(1),
    };
    let cut = cut_ref("pm5", 1, &timeline).unwrap();
    let logical = cut.logical_time.clone();
    let proposal = proposal_for(key, trigger, cut, strategy, run, 1, 0, vec![action]);
    let mono = clock.now();
    let opening = core.clone();
    let order = core
        .admit_at_trigger_deadline(
            &proposal,
            &logical,
            &mono,
            Some(price),
            mono.ticks_ns + 10_000_000_000,
        )
        .unwrap()
        .order_refs
        .remove(0);
    assert_eq!(order.native_order.is_some(), kind.is_some());
    (opening, core, order, logical)
}

pub(super) fn allowance_read(tls: &mut (impl Read + io::Write), claim: &OutcomeAsset, wallet: Wallet, side: Side) {
    let head = request_head(tls);
    assert!(head.starts_with("GET /balance-allowance?"));
    let path = head.split_whitespace().nth(1).unwrap();
    let reply = tests::allowance_snapshot(claim, wallet, side, path);
    respond(tls, "200 OK", &reply.canonical_string());
}

fn serve_once(listener: &TcpListener, prepared: Option<B256>,
    mut check: Option<(OutcomeAsset, Wallet, Side, bool)>) -> thread::JoinHandle<()> {
    let listener = listener.try_clone().unwrap();
    thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match listener.accept() {
                Ok((socket, _)) => {
                    socket.set_nonblocking(false).unwrap();
                    let mut tls = peer(socket);
                    if let Some((claim, wallet, side, implicit)) = check.take() {
                        allowance_read(&mut tls, &claim, wallet, side);
                        if !implicit { return; }
                        continue;
                    }
                    if let Some(hash) = prepared {
                        let head = request_head(&mut tls);
                        assert!(head.starts_with(&format!("GET /data/order/{hash:#x} ")));
                        respond(&mut tls, "404 Not Found", r#"{"error":"order not found"}"#);
                    } else {
                        // TLS negotiation alone cannot establish a POST prefix.
                        let mut buf = [0u8; 1];
                        match tls.read(&mut buf) {
                            Ok(0) => {}
                            // A peer stopped after TLS and before the first write
                            // can close via FIN or RST on Windows.
                            Err(err)
                                if matches!(
                                    err.kind(),
                                    io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
                                ) => {}
                            other => panic!("unexpected implicit order bytes: {other:?}"),
                        }
                    }
                    return;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(1))
                }
                Err(e) => panic!("expected one local TLS client: {e}"),
            }
        }
    })
}

fn dispatch(step: Step, kind: Option<OrderKind>, side: Side) {
    let clock = AuthorityClockHandle::new("pm5-boot");
    let market = Json::parse(
        r#"{"id":"101","version":"v2","negRisk":false,
        "positionIds":["512","513"],"outcomes":["Up","Down"]}"#,
    )
    .unwrap()
    .set("conditionId", Json::str(format!("0x{:064x}", 512)));
    let claim = market_outcomes(&market).unwrap().remove(0);
    let (opening, mut core, approval, logical) = authorize(&clock, &claim, kind, side);
    let id = approval.logical_order_id;
    let metadata = B256::from(*id.0.as_bytes());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let dir = std::env::temp_dir().join(format!(
        "myrmeon-pm5-{step:?}-{kind:?}-{side:?}-{}-{}",
        std::process::id(),
        jsonutil::now_ns()
    ));
    std::fs::create_dir(&dir).unwrap();
    let mut venue = transport(&listener, &claim, dir.clone());
    let wallet = venue.client.wallet;
    let operator = (side == Side::Sell).then(|| {
        let rpc = TcpListener::bind("127.0.0.1:0").unwrap();
        Arc::get_mut(&mut Arc::get_mut(&mut venue).unwrap().client).unwrap().rpc_url =
            format!("http://{}/", rpc.local_addr().unwrap());
        let claim = claim.clone();
        tests::serve(rpc, move |mut tcp| {
            let (_, _, body) = tests::read_request(&mut tcp);
            let request = Json::parse(std::str::from_utf8(&body).unwrap()).unwrap();
            let result = match request.str_field("method").unwrap() {
                "eth_chainId" => Json::str("0x89"),
                "eth_call" => tests::operator_reply(&claim, wallet, array(&request, "params").unwrap()),
                other => panic!("unexpected permission method {other}"),
            };
            let reply = Json::object().set("jsonrpc", Json::str("2.0")).set("id", Json::int(1))
                .set("result", result);
            respond(&mut tcp, "200 OK", &reply.canonical_string());
        })
    });
    let identity = venue.client.identity_path(metadata);
    let (errors, error_rx) = mpsc::channel();
    let probe = Arc::new(WriterProbe {
        venue: venue.clone(),
        path: identity.clone(),
        step,
        implicit: kind.is_none(),
        first_calls: AtomicUsize::new(0),
        errors,
    });
    let (tx, rx) = mpsc::channel();
    let control = serve_once(&listener, None, Some((claim.clone(), wallet, side, kind.is_none())));
    let config = GatewayWriterConfig::new(
        "pm5-writer",
        Mode::LiveControlled,
        "pm5-synthetic",
        probe.endpoint(),
    );
    let mut writer = GatewayWriter::spawn(
        config,
        probe.clone(),
        clock.clone(),
        Box::new(move |event| tx.send(event).unwrap()),
    );
    assert!(writer.submit(approval, clock.now().ticks_ns));
    writer.shutdown();
    control.join().unwrap();
    if let Some((stop, thread)) = operator {
        let _ = stop.send(());
        thread.join().unwrap();
    }
    let error = error_rx.try_recv().unwrap();
    if kind.is_some() {
        assert!(
            error.contains(&format!("synthetic identity {step:?} failure")),
            "{kind:?} {side:?}: {error}"
        );
        assert_eq!(probe.first_calls.load(Ordering::SeqCst), 0);
    } else {
        assert!(error.contains("implicit FAK stopped at first write"), "{error}");
        assert_eq!(probe.first_calls.load(Ordering::SeqCst), 1);
    }
    assert!(matches!(listener.accept(),Err(e) if e.kind()==io::ErrorKind::WouldBlock));
    assert_eq!((writer.send_started_count(), writer.sent_count()), (0, 0));
    assert_eq!(venue.client.active.load(Ordering::Acquire), 0);
    let GatewayEvent::Fact(fact) = rx.try_recv().unwrap() else {
        panic!("missing Gateway disposition")
    };
    assert_eq!(fact.kind, TransportKind::ProvenNotSent);
    assert_eq!(fact.logical_order_id, id);
    assert!(rx.try_recv().is_err());
    let residual = kind.is_some() && step == Step::Readback;
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), usize::from(residual));
    assert_eq!(identity.exists(), residual);
    if residual {
        // Model loss of the writer fact. A successfully renamed identity can
        // supply a GET key, but cannot prove handoff, execution or a terminal.
        let immutable = std::fs::read(&identity).unwrap();
        // Losing the local order as well leaves a file with no local seed.
        // Local collection cannot establish ownership or venue acceptance.
        let orphan = venue
            .client
            .recovery_evidence_report(&opening, &MarketCheck::default())
            .unwrap();
        assert!(orphan.orders.is_empty() && orphan.evidence.account.is_none());
        assert!(orphan.evidence.trades.is_empty() && orphan.evidence.terminals.is_empty());
        assert!(matches!(listener.accept(),Err(e) if e.kind()==io::ErrorKind::WouldBlock));
        let entry = core.order(&id).unwrap();
        let hash = venue
            .client
            .prepared_identity(metadata, entry.client_order_id.as_str(), &entry.instrument)
            .unwrap()
            .unwrap();
        let (tracked, accepted) = venue.client.tracked_order(entry).unwrap();
        assert_eq!(tracked.order, hash);
        assert!(!accepted && !entry.writer_started && entry.venue_order_id.is_none());
        let before = core.semantic_digest();
        let read = serve_once(&listener, Some(hash), None);
        let report = venue
            .client
            .recovery_evidence_report(&core, &MarketCheck::default())
            .unwrap();
        read.join().unwrap();
        assert_eq!(report.orders.len(), 1);
        assert_eq!(report.orders[0].state, RecoveryOrderState::Unknown);
        assert!(report.evidence.trades.is_empty() && report.evidence.terminals.is_empty());
        assert!(report.evidence.account.is_none());
        assert_eq!(core.semantic_digest(), before);
        assert_eq!(std::fs::read(&identity).unwrap(), immutable);
        assert!(matches!(listener.accept(),Err(e) if e.kind()==io::ErrorKind::WouldBlock));
    }
    core.install_transport_fact(&fact, &logical, &clock.now())
        .unwrap();
    let settled = core.order(&id).unwrap();
    assert_eq!(settled.state, OrderState::ProvenNotSent);
    assert!(!settled.writer_started && settled.fills.is_empty() && settled.venue_order_id.is_none());
    assert_eq!(
        (settled.reserved_cash, settled.reserved_qty, settled.reserved_fee),
        (Cash::ZERO, Cash::ZERO, Cash::ZERO)
    );
    if residual {
        std::fs::remove_file(&identity).unwrap();
    }
    std::fs::remove_dir(dir).unwrap();
}

fn explicit(step: Step) {
    for kind in [OrderKind::Gtc, OrderKind::Gtd, OrderKind::Fak, OrderKind::Fok] {
        for side in [Side::Buy, Side::Sell] {
            dispatch(step, Some(kind), side);
        }
    }
}

#[test]
fn sync_failure_prevents_every_explicit_order_prefix() {
    explicit(Step::Sync)
}

#[test]
fn rename_failure_prevents_every_explicit_order_prefix() {
    explicit(Step::Rename)
}

#[test]
fn readback_failure_leaves_only_an_unproven_candidate() {
    explicit(Step::Readback)
}

#[test]
fn implicit_budget_fak_bypasses_the_save() {
    dispatch(Step::Sync, None, Side::Buy)
}

#[test]
fn controlled_permission_denial_precedes_intent_save_and_first_order_byte() {
    let clock = AuthorityClockHandle::new("controlled-pm3");
    let claim = tests::claim(false);
    let (_, core, approval, _) = authorize(&clock, &claim, Some(OrderKind::Gtc), Side::Buy);
    let before = core.semantic_digest();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let root = std::env::temp_dir().join(format!("pm3-no-save-{}-{}", std::process::id(), jsonutil::now_ns()));
    let venue = transport(&listener, &claim, root.clone());
    let wallet = venue.client.wallet;
    let (stop, handle) = tests::serve(listener, move |tcp| {
        let mut tls = peer(tcp);
        let header = request_head(&mut tls);
        let path = wallet.balance_path("COLLATERAL", None);
        assert!(header.starts_with(&format!("GET {path} ")));
        let denied = Json::object().set("balance", Json::str("900000000"))
            .set("allowances", Json::object().set(claim.route().unwrap().exchange, Json::str("0")));
        respond(&mut tls, "200 OK", &denied.canonical_string());
    });
    let msg = protocol::approved_venue_order(&approval, &Digest::of(b"attempt").hex());
    let error = venue.send_order(&msg, &mut |_| panic!("unexpected order write")).unwrap_err();
    assert_eq!(
        error.get_ref().and_then(|cause| cause.downcast_ref::<PlacementRefusal>()),
        Some(&PlacementRefusal::ExchangeAllowanceInsufficient),
    );
    assert!(!root.exists());
    assert_eq!(core.semantic_digest(), before);
    stop.send(()).unwrap();
    handle.join().unwrap();
}
