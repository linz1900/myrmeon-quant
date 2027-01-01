// Local control tests. No sockets, credentials, venue clients or Journal service.
use super::*;
use crate::account_watch::Snapshot;
use gateway::{FirstWrite, GatewayWriter, GatewayWriterConfig, VenueTransport};
use myrmeon_core::cancel::CancelIntent;
use myrmeon_core::event::{ApprovedOrderRef, JournalAck, TransportKind, VenueReportKind};
use myrmeon_core::ids::SendAttemptId;
use myrmeon_core::native_order::NativeOrder;
use myrmeon_core::strategy::ExecutionAuthorization;

const CONTRACT: &str = "operator-sim";
const JOURNAL: &str = "sim-journal";
const CLAIM: &str = "synthetic-outcome";

struct Venue(mpsc::Sender<String>, bool);

impl VenueTransport for Venue {
    fn drain_reports(&self) -> std::io::Result<Vec<String>> {
        Ok(vec![])
    }

    fn endpoint(&self) -> String {
        "memory".into()
    }

    fn send_order(&self, _: &Json, first: &mut FirstWrite<'_>) -> std::io::Result<()> {
        assert!(self.1, "operator control must never place an order");
        first(&mut || {
            self.0.send("simulated-placement".into()).unwrap();
            Ok(1)
        })?;
        Ok(())
    }

    fn send_cancel(
        &self,
        intent: &CancelIntent,
        first: &mut FirstWrite<'_>,
    ) -> std::io::Result<()> {
        first(&mut || {
            self.0
                .send(intent.native_order_id().unwrap().to_owned())
                .unwrap();
            Ok(1)
        })?;
        Ok(())
    }
}

// The real STOP path verifies an on-disk revocation. Drop the runtime (including its
// diagnostics writer) before cleaning up the fixture's private directory.
struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        for file in [
            "stop.json", "status.json", "status.management.log",
            "status.strategy-revocations.jsonl", "status.strategy-stops.json",
            "status.spot-orders.json", "stop.spot-orders-head", "rc4-history-fixture.json",
        ] {
            let _ = std::fs::remove_file(self.0.join(file));
        }
        let _ = std::fs::remove_dir(&self.0);
    }
}

struct Sim {
    rt: Runtime,
    wire: mpsc::Receiver<JournalWire>,
    cancels: mpsc::Receiver<String>,
    _scratch: Scratch,
    #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    recorded_appends: Option<Vec<DomainEvent>>,
}

impl Sim {
    fn new(exit: bool) -> Self {
        Self::opening(exit, None)
    }

    fn opening(exit: bool, inventory: Option<(Cash, Cash)>) -> Self {
        Self::fixture(exit, inventory, false)
    }

    fn fixture(exit: bool, inventory: Option<(Cash, Cash)>, allow_strategy_sale: bool) -> Self {
        Self::product_fixture(
            Product::PredictionClaim,
            exit,
            inventory,
            allow_strategy_sale,
        )
    }

    fn product_fixture(
        product: Product,
        exit: bool,
        inventory: Option<(Cash, Cash)>,
        allow_strategy_sale: bool,
    ) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "myrmeon-operator-{}-{}-{}",
            std::process::id(),
            jsonutil::now_ns(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        let scratch = Scratch(dir);
        let claim = product == Product::PredictionClaim;
        let mut config = service_config(
            "operator",
            "synthetic",
            if claim { CLAIM } else { "BTCUSDT" },
        );
        config.stop_file = scratch.0.join("stop.json");
        config.status_file = scratch.0.join("status.json");
        config.mode = Mode::LiveControlled;
        config.product = product;
        if claim {
            config.venue_name = "polymarket".into();
            config.polymarket = Some(Json::object());
            config.base = CLAIM.into();
            config.quote = "pUSD".into();
        } else {
            config.venue_name = "binance".into();
            config.risk_contract_version = myrmeon_core::core::POSITION_RISK_VERSION.into();
            config.limits.max_position_notional = Cash::parse("200").unwrap();
            config.limits.max_open_orders = 1;
            // Parse the controlled adapter configuration only. No client is constructed.
            config.binance = crate::binance::NativeConfig::parse(
                &Json::object()
                    .set("adapter", Json::str("BINANCE_NATIVE_LOOPBACK"))
                    .set("addr", Json::str("127.0.0.1:1"))
                    .set("ca_der", Json::str("unused"))
                    .set("fixture_credentials", Json::str("unused")),
            )
            .unwrap();
        }
        config.allocations[0].1 = config.quote.clone();
        config.balances[0].0 = config.quote.clone();
        let owner = strategy_of(&config);
        if let Some((qty, cost)) = inventory {
            config.balances.push((config.base.clone(), qty));
            config
                .inventory
                .push((owner.as_str().into(), config.base.clone(), qty, cost));
        }
        config.execution_authorizations.push(
            ExecutionAuthorization::new(
                CONTRACT,
                owner.clone(),
                "1",
                Digest::of(b"sim"),
                config.order_deadline_ns,
                1,
            )
            .unwrap(),
        );
        let mut risk = Json::object().set("manual_operator", Json::str(CONTRACT));
        if exit {
            if !claim {
                risk = risk
                    .set("refresh_ms", Json::int(5000))
                    .set("valid_ms", Json::int(10000));
            }
            risk = risk.set("account_watch", Json::Bool(true)).set(
                "manual_exit",
                Json::object()
                    .set("max_attempts", Json::int(2))
                    .set("interval_ms", Json::int(100))
                    .set("timeout_ms", Json::int(60000)),
            );
        }
        config.execution_risk = Some(risk);
        let (domains, mut lanes, timeline) = install_lanes(std::slice::from_ref(&config)).unwrap();
        let risk_domain = lanes.pop().unwrap();
        let authority = AuthorityClockHandle::new("operator-sim");
        let (tx, cancels) = mpsc::channel();
        let gateway = GatewayWriter::spawn(
            GatewayWriterConfig::new("sim", config.mode, config.account.clone(), "memory")
                .with_risk_domain(risk_domain.clone())
                .with_authorized_strategies([owner.as_str().to_owned()]),
            Arc::new(Venue(tx, allow_strategy_sale)),
            authority.clone(),
            Box::new(|_| {}),
        );
        let (journal_tx, wire) = mpsc::sync_channel(1);
        let mut journal = JournalOutbox::new(format!("domain:{}", config.risk_domain), 1);
        journal
            .session_started(
                &protocol::message(protocol::WELCOME).set("session", Json::str(JOURNAL)),
            )
            .unwrap();
        let mut rt = Runtime {
            client_session: client_session::Session::Disabled,
            #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
            spot_opening_pin: None,
            #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
            spot_capital_head: Some(Digest::ZERO),
            #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
            spot_admissions: Default::default(),
            recovery_review: Default::default(),
            #[cfg(feature = "polymarket-native")]
            prediction_transport: None,
            #[cfg(feature = "interval")]
            interval_paper: None,
            #[cfg(feature = "interval")]
            series_worker: None,
            #[cfg(all(feature = "interval", feature = "polymarket-native"))]
            rolling: None,
            protection: Default::default(),
            stop_durability: None,
            shutdown: Default::default(),
            faults: faults::Context::beside(&config.status_file, None, None, None),
            journal_incident: None,
            journal_wait_since: None,
            margin_read_only: false,
            lifecycle: None,
            capital_owner: None,
            spot_history_pin: None,
            diagnostics: Diagnostics::new(),
            groups: Vec::new(),
            config,
            domains,
            risk_domain,
            sessions: BTreeMap::new(),
            worker_by_strategy: BTreeMap::new(),
            worker_inputs: BTreeMap::new(),
            durable_workers: BTreeMap::new(),
            checkpoint_verify_tx: mpsc::sync_channel(1).0,
            final_stops: BTreeMap::new(),
            durable_fences: BTreeMap::new(),
            restart_grants: BTreeMap::new(),
            single_execution: None,
            idle_revisions: None,
            operator_cancel: None,
            personal: Default::default(), personal_gateway: Default::default(),
            #[cfg(feature = "interval")]
            pending_series: VecDeque::new(),
            execution_books: BTreeMap::new(),
            execution_gaps: Default::default(),
            paper_mark: None,
            paper_stop_witness: None,
            execution_book_sources: BTreeMap::new(),
            execution_prices: Default::default(),
            last_cut_seq: 0,
            last_cut_seq_by_scope: BTreeMap::new(),
            last_cut_ref_by_scope: BTreeMap::new(),
            authorized_sources: Vec::new(),
            reader_sources: BTreeMap::new(),
            source_bindings: BTreeMap::new(),
            market_stats: Default::default(),
            reader_ingress: Default::default(),
            economic_publisher: None,
            start_mono: authority.now().ticks_ns,
            start_wall: authority.utc_now_ns(),
            authority,
            timeline,
            journal,
            journal_tx,
            journal_awaiting_ack: None,
            journal_blocked: false,
            local_risk: risk_dispatch::LocalRisk::new(true),
            journal_deferred: Vec::new(),
            journal_invalid_batch: false,
            journal_integrity_fault: None,
            journal_retry_after: None,
            journal_ack_rejections: BTreeMap::new(),
            gateway,
            venue_market: None,
            stopped: false,
            send_control: "AUTHORIZED",
            stopped_strategies: BTreeSet::new(),
            scoped_stops: ScopedStops::default(),
            gateway_reconciled_prefix: None,
            gateway_disconnected: false,
            historical_read_pending: false,
            backpressure: false,
            next_session: 1,
            logical_horizon: 0,
            pending_events: 0,
            admission_rejects: BTreeMap::new(),
            decision_refusals: Default::default(),
            last_status_write: Instant::now(),
            economic_restore_complete: true,
            restore: RestoreState {
                epoch: 1,
                restore_complete: true,
                ..Default::default()
            },
            trace: None,
            max_book_age_ns: None,
            run_id: "operator-sim".into(),
            writer_instance_id: "operator-sim-writer".into(),
        };
        // Mirror handle_worker_install for strategies requesting economic inputs.
        let before = rt.core().semantic_digest();
        rt.core_mut().restore_managed_lot_basis(&owner).unwrap();
        assert_eq!(rt.core().semantic_digest(), before);
        observe(
            &mut rt,
            "10000",
            inventory.map_or(Cash::ZERO, |(qty, _)| qty),
        );
        Self {
            rt,
            wire,
            cancels,
            _scratch: scratch,
            #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
            recorded_appends: None,
        }
    }

    // Acknowledge only the batch actually handed to the mock Journal transport.
    fn ack(&mut self) {
        self.ack_events();
    }

    fn ack_events(&mut self) -> Vec<DomainEvent> {
        let JournalWire::Append(frame) = self.wire.try_recv().unwrap() else {
            panic!("missing Journal append");
        };
        let (stream_id, epoch, events) = protocol::journal_append_from(&frame).unwrap();
        let last = events.last().unwrap();
        let frame = protocol::journal_ack_message(&JournalAck {
            session_id: JOURNAL.into(),
            stream_id,
            epoch,
            received_prefix: last.sequence,
            durable_prefix: last.sequence,
            verified_digest: last.event_id,
        });
        handle_journal_ack_frame(&mut self.rt, &frame);
        assert_eq!(self.rt.journal.durable_prefix(), last.sequence);
        #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
        if let Some(log) = self.recorded_appends.as_mut() {
            log.extend_from_slice(&events);
        }
        events
    }

    fn status(&mut self) -> Json {
        operator::dispatch(&mut self.rt, &command(0, request("STATUS"))).unwrap()
    }
}

fn observe(rt: &mut Runtime, cash: &str, held: Cash) {
    let mut snapshot = Snapshot::default();
    // This fixture stands in for an adapter that has completed the wallet
    // open-order page read; the page is simply empty at this observation cut.
    // (The managed-personal resource lane requires an attested complete page.)
    snapshot.pm_orders_observed = true;
    snapshot
        .balance(&rt.config.quote, Cash::parse(cash).unwrap(), Cash::ZERO)
        .unwrap();
    if rt.config.product == Product::Perpetual {
        snapshot.margin = Some(Cash::ZERO);
        snapshot.mark = Some(Cash::parse("100").unwrap());
        if !held.is_zero() {
            snapshot
                .positions
                .insert((rt.config.instrument.clone(), "BOTH".into()), held);
            snapshot.margin = Some(Cash::parse("10").unwrap());
        }
    } else {
        snapshot.balance(&rt.config.base, held, Cash::ZERO).unwrap();
    }
    protection::init(rt, Some(Box::new(move |_| Ok(snapshot.clone())))).unwrap();
}

fn observe_with_cut(rt: &mut Runtime, cash: &str, held: Cash) {
    observe_with_receipt(rt, cash, held, None);
}

fn observe_with_receipt(rt: &mut Runtime, cash: &str, held: Cash, fill: Option<crate::account_watch::FillCoverage>) {
    let mut snapshot = Snapshot::default();
    if let Some(receipt) = fill {
        snapshot.pm_fill_coverage.insert(receipt.native_trade_id.clone(), receipt);
    }
    snapshot.pm_orders_observed = true;
    snapshot
        .balance(&rt.config.quote, Cash::parse(cash).unwrap(), Cash::ZERO)
        .unwrap();
    snapshot
        .balance(&rt.config.base, held, Cash::ZERO)
        .unwrap();
    snapshot.pm_cut = Some(crate::account_watch::BalanceCut {
        wallet: "0x00000000000000000000000000000000000000aa".into(),
        chain_id: 137,
        block_number: 100,
        block_hash: format!("0x{}", "ab".repeat(32)),
        claims: BTreeMap::from([(rt.config.base.clone(), "123".into())]),
    });
    let height = std::sync::atomic::AtomicU64::new(100);
    protection::init(rt, Some(Box::new(move |_| {
        let mut read = snapshot.clone();
        let cut = read.pm_cut.as_mut().unwrap();
        cut.block_number = height.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        cut.block_hash = format!("0x{:064x}", cut.block_number);
        Ok(read)
    }))).unwrap();
}

#[cfg(feature = "capital-controlled-fixtures")]
fn pump_watch(rt: &mut Runtime, millis: u64) {
    let until = Instant::now() + Duration::from_millis(millis);
    while Instant::now() < until {
        protection::tick(rt);
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(feature = "capital-controlled-fixtures")]
fn inventory_terms(side: &str) -> Json {
    Json::object().set(
        "order",
        Json::object()
            .set("product", Json::str("PREDICTION_CLAIM"))
            .set("instrument", Json::str(CLAIM))
            .set("side", Json::str(side)),
    )
}

/// Scripted account read whose finalized cut advances on every dispatch, as a
/// real adapter reads a new block each time. The snapshot can be replaced
/// between phases to reflect wallet state after a newly booked fill.
#[cfg(feature = "capital-controlled-fixtures")]
struct CutRead {
    snapshot: Arc<Mutex<Snapshot>>,
    height: Arc<AtomicU64>,
}

#[cfg(feature = "capital-controlled-fixtures")]
impl CutRead {
    fn new(snapshot: Snapshot) -> Self {
        Self {
            snapshot: Arc::new(Mutex::new(snapshot)),
            height: Arc::new(AtomicU64::new(100)),
        }
    }

    fn publish(&self, snapshot: Snapshot) {
        *self.snapshot.lock().unwrap() = snapshot;
    }

    fn install(&self, rt: &mut Runtime) {
        let snapshot = self.snapshot.clone();
        let height = self.height.clone();
        protection::init(
            rt,
            Some(Box::new(move |_| {
                let mut read = snapshot.lock().unwrap().clone();
                let number = height.fetch_add(1, Ordering::Relaxed);
                let cut = read.pm_cut.as_mut().unwrap();
                cut.block_number = number;
                cut.block_hash = format!("0x{number:064x}");
                Ok(read)
            })),
        )
        .unwrap();
    }
}

/// Balance cut used by the scripted account read. The concrete block number
/// and hash are assigned by `CutRead::install` for each dispatch.
#[cfg(feature = "capital-controlled-fixtures")]
fn cut_snapshot(rt: &Runtime, cash: Cash, held: Cash) -> Snapshot {
    let mut snapshot = Snapshot::default();
    snapshot.pm_orders_observed = true;
    snapshot
        .balance(&rt.config.quote, cash, Cash::ZERO)
        .unwrap();
    snapshot
        .balance(&rt.config.base, held, Cash::ZERO)
        .unwrap();
    let claims = BTreeMap::from([(rt.config.base.clone(), "123".to_owned())]);
    snapshot.pm_claim_assets = claims.clone();
    snapshot.pm_cut = Some(crate::account_watch::BalanceCut {
        wallet: "0x00000000000000000000000000000000000000aa".into(),
        chain_id: 137,
        block_number: 100,
        block_hash: format!("0x{:064x}", 100),
        claims,
    });
    snapshot
}

#[cfg(feature = "capital-controlled-fixtures")]
fn wallet_claim_row(id: &str, side: &str, size: &str, filled: &str, price: &str) -> Json {
    Json::object()
        .set("id", Json::str(id))
        .set("status", Json::str("LIVE"))
        .set("side", Json::str(side))
        .set("order_type", Json::str("GTC"))
        .set("original_size", Json::str(size))
        .set("size_matched", Json::str(filled))
        .set("price", Json::str(price))
        .set("asset_id", Json::str("123"))
}

fn await_match(rt: &mut Runtime) {
    let until = Instant::now() + Duration::from_secs(5);
    while !rt.protection.restart_matched(rt) {
        assert!(
            Instant::now() < until,
            "simulated snapshot did not reconcile"
        );
        protection::tick(rt);
        thread::yield_now();
    }
}

fn request(op: &str) -> Json {
    Json::object()
        .set("contract", Json::str(CONTRACT))
        .set("operation", Json::str(op))
}

fn command(id: u32, req: Json) -> Json {
    Json::object()
        .set("principal", Json::str("private-operator"))
        .set("command_id", Json::str(format!("{id:032x}")))
        .set("request", req)
}

fn revised(op: &str, view: &Json) -> Json {
    request(op).set("revision", view.get("revision").unwrap().clone())
}

#[test]
fn operator_reduction_rejects_wrong_scope_stale_revision_and_conflicting_replay() {
    let mut sim = Sim::new(false);
    let initial = sim.status();
    assert_eq!(initial.str_field("contract"), Ok(CONTRACT));
    assert_eq!(initial.bool_field("reducing"), Ok(false));
    assert_eq!(initial.bool_field("exit_supported"), Ok(false));
    let req = revised("REDUCE_ONLY", &initial);
    let reduce = command(1, req.clone());
    let rt = &mut sim.rt;
    let buy = resting_claim(rt, 0, Side::Buy);
    assert!(!rt.protection.deny(rt.core(), &buy, &rt.authority.now()));
    for wrong in [
        reduce.clone().set("principal", Json::str("other")),
        command(1, req.clone().set("contract", Json::str("operator-other"))),
        reduce.clone().set("command_id", Json::str("invalid")),
    ] {
        assert!(matches!(
            operator::dispatch(rt, &wrong),
            Err(EconError::Unsupported("MANUAL_CONTRACT_SCOPE_MISMATCH"))
        ));
    }
    let close = command(2, revised("CLOSE_AND_STOP", &initial));
    assert!(matches!(
        operator::dispatch(rt, &close),
        Err(EconError::Unsupported(
            "APPROVED_EXIT_RULE_AND_AUTHORITY_REQUIRED"
        ))
    ));
    assert_eq!(rt.core().seq(), 0);

    let pending = operator::dispatch(rt, &reduce).unwrap();
    assert_eq!(pending.bool_field("reducing"), Ok(true));
    assert_eq!(pending.bool_field("reduction_durable"), Ok(false));
    assert_ne!(pending.str_field("revision"), initial.str_field("revision"));
    assert!(rt.protection.reducing(&strategy_of(&rt.config)));
    assert!(rt.protection.deny(rt.core(), &buy, &rt.authority.now()));
    assert!(matches!(
        operator::dispatch(rt, &command(3, req)),
        Err(EconError::Unsupported("STALE_CONTRACT_REFRESH_REQUIRED"))
    ));
    assert!(matches!(
        operator::dispatch(rt, &command(1, revised("CLOSE_AND_STOP", &pending))),
        Err(EconError::Unsupported("OPERATOR_COMMAND_CONFLICT"))
    ));
    assert_eq!(
        operator::dispatch(rt, &reduce)
            .unwrap()
            .bool_field("replayed"),
        Ok(true)
    );
    assert_eq!(rt.core().seq(), 1);
    sim.ack();
    let durable = sim.status();
    assert_eq!(durable.bool_field("reduction_durable"), Ok(true));
    assert_eq!(durable.bool_field("draining"), Ok(false));
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
}

#[test]
fn operator_reviewed_stop_cannot_override_a_later_personal_decision() {
    let mut sim = Sim::new(false);
    let initial = sim.status();
    let draft = command(2, revised("EMERGENCY_STOP", &initial));
    let change = command(1, revised("REDUCE_ONLY", &initial));
    operator::dispatch(&mut sim.rt, &change).unwrap();
    sim.ack();
    assert!(matches!(
        operator::dispatch(&mut sim.rt, &draft),
        Err(EconError::Unsupported("STALE_CONTRACT_REFRESH_REQUIRED"))
    ));
    assert!(!sim.rt.gateway.is_stopped());
    let approved = command(3, revised("EMERGENCY_STOP", &sim.status()));
    let reply = operator::dispatch(&mut sim.rt, &approved).unwrap();
    assert_eq!(reply.bool_field("stopped"), Ok(true));
}

#[test]
fn operator_emergency_stop_during_restore_is_durable_and_idempotent() {
    let mut sim = Sim::new(false);
    sim.rt.economic_restore_complete = false;
    sim.rt.journal_blocked = true;
    let incomplete = sim.status();
    assert_eq!(incomplete.get("orders"), Some(&Json::Null));
    assert_eq!(incomplete.get("balances"), Some(&Json::Null));
    let stop = command(1, request("EMERGENCY_STOP"));
    let rt = &mut sim.rt;
    let reply = operator::dispatch(rt, &stop).unwrap();
    assert_eq!(reply.bool_field("stopped"), Ok(true));
    assert_eq!(reply.bool_field("stop_durable"), Ok(true));
    assert_eq!(reply.str_field("send_control"), Ok("PARENT_STOP"));
    assert_eq!(reply.bool_field("retirement_verified"), Ok(false));
    assert!(rt.gateway.is_stopped() && rt.core().is_stopped());
    let seq = rt.core().seq();
    assert!(seq > rt.journal.durable_prefix());
    let saved = jsonutil::load(&rt.config.stop_file).unwrap();
    assert_eq!(saved.uint_field::<u64>("economic_stop_sequence"), Ok(seq));
    assert_eq!(
        operator::dispatch(rt, &stop)
            .unwrap()
            .bool_field("stop_durable"),
        Ok(true)
    );
    assert_eq!(rt.core().seq(), seq);
}

#[test]
fn operator_group_guard_requires_durable_restriction_and_current_authority() {
    let mut sim = Sim::new(true);
    let guarded = |status: &Json| {
        command(
            2,
            revised("CLOSE_AND_STOP", status).set("group_guard", Json::str("durable_reduction")),
        )
    };
    let reject = |rt: &mut Runtime, req: &Json| {
        let seq = rt.core().seq();
        assert!(matches!(
            operator::dispatch(rt, req),
            Err(EconError::Unsupported("GROUP_EXIT_REFRESH_REQUIRED"))
        ));
        assert_eq!(rt.core().seq(), seq);
    };
    await_match(&mut sim.rt);
    let initial = sim.status();
    assert_eq!(initial.bool_field("group_exit_ready"), Ok(true));
    reject(&mut sim.rt, &guarded(&initial));
    let reduce = command(1, revised("REDUCE_ONLY", &initial));
    let pending = operator::dispatch(&mut sim.rt, &reduce).unwrap();
    let close = guarded(&pending);
    reject(&mut sim.rt, &close);
    sim.ack();
    observe(&mut sim.rt, "10000", Cash::ZERO);
    reject(&mut sim.rt, &close);
    await_match(&mut sim.rt);
    sim.rt.gateway_disconnected = true;
    reject(&mut sim.rt, &close);
    sim.rt.gateway_disconnected = false;
    let result = operator::dispatch(&mut sim.rt, &close).unwrap();
    assert_eq!(result.bool_field("draining"), Ok(true));
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
}

#[test]
fn operator_close_and_stop_requires_durable_request_and_matched_flat_snapshot() {
    let mut sim = Sim::new(true);
    let initial = sim.status();
    let reduce = command(1, revised("REDUCE_ONLY", &initial));
    let pending = operator::dispatch(&mut sim.rt, &reduce).unwrap();
    sim.ack();
    let close = command(2, revised("CLOSE_AND_STOP", &pending));
    let rt = &mut sim.rt;
    rt.gateway_disconnected = true;
    assert!(matches!(
        operator::dispatch(rt, &close),
        Err(EconError::Unsupported(
            "APPROVED_EXIT_RULE_AND_AUTHORITY_REQUIRED"
        ))
    ));
    rt.gateway_disconnected = false;
    let draining = operator::dispatch(rt, &close).unwrap();
    assert_eq!(draining.bool_field("draining"), Ok(true));
    assert_eq!(draining.str_field("exit_phase"), Ok("WAITING_JOURNAL"));
    assert!(!operator::exit_requested(rt, &strategy_of(&rt.config)));
    operator::finish_if_clear(rt);
    assert!(!rt.stopped);
    sim.ack();
    assert_eq!(sim.status().str_field("exit_phase"), Ok("RECONCILING"));
    let rt = &mut sim.rt;
    operator::finish_if_clear(rt);
    assert!(!rt.stopped);
    await_match(rt);
    operator::finish_if_clear(rt);
    assert!(rt.stopped && rt.gateway.is_stopped());
    let final_view = sim.status();
    assert_eq!(final_view.str_field("exit_phase"), Ok("STOPPED"));
    assert_eq!(final_view.bool_field("stop_durable"), Ok(true));
    assert_eq!(final_view.int_field("attempts"), Ok(0));
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
    assert_eq!(final_view.bool_field("retirement_verified"), Ok(false));
    sim.ack();
    // The stop advanced the evidence cut. Start a new synthetic observer
    // instead of waiting through its normal 30-second polling interval.
    observe(&mut sim.rt, "10000", Cash::ZERO);
    assert_eq!(sim.status().bool_field("retirement_verified"), Ok(false));
    await_match(&mut sim.rt);
    assert_eq!(sim.status().bool_field("retirement_verified"), Ok(true));
    sim.rt.journal_blocked = true;
    assert_eq!(sim.status().bool_field("retirement_verified"), Ok(false));
    sim.rt.journal_blocked = false;
    sim.rt.gateway_disconnected = true;
    assert_eq!(sim.status().bool_field("retirement_verified"), Ok(false));
    sim.rt.gateway_disconnected = false;
    sim.rt.stop_durability = None;
    assert_eq!(sim.status().bool_field("retirement_verified"), Ok(false));
    let restored = EconomicCore::from_state_json(&sim.rt.core().to_state_json()).unwrap();
    let prefix = sim.rt.journal.durable_prefix();
    assert_eq!(
        operator::restored_exit_stop(&sim.rt.config, &restored, prefix - 1),
        None
    );
    sim.rt.stop_durability = operator::restored_exit_stop(&sim.rt.config, &restored, prefix);
    assert_eq!(sim.status().bool_field("retirement_verified"), Ok(true));
    let path = &sim.rt.config.stop_file;
    let saved = jsonutil::load(path).unwrap();
    for (field, invalid) in [
        ("command_id", Json::str("flat-operator-different")),
        ("risk_domain", Json::str("another")),
        ("auth_generation", Json::int(0)),
        ("economic_stop_sequence", Json::int(0)),
        ("writer_state", Json::str("LANE_GATE_OPEN")),
    ] {
        jsonutil::save_durable(path, &saved.clone().set(field, invalid)).unwrap();
        assert_eq!(
            operator::restored_exit_stop(&sim.rt.config, &restored, prefix),
            None,
            "{field}"
        );
    }
    std::fs::remove_file(path).unwrap();
    assert_eq!(operator::restored_exit_stop(&sim.rt.config, &restored, prefix), None);
    assert!(restored.is_stopped() && sim.rt.gateway.is_stopped());
}

#[test]
fn c4_preview_uses_registered_fee_and_checks_declared_ceiling() {
    use myrmeon_core::Bps;
    for (default, registered) in [(100, 500), (500, 100)] {
        let mut sim = Sim::fixture(false, None, true);
        let rt = &mut sim.rt;
        rt.config.fee_bps = Bps(default);
        let (domains, mut lanes, _) = install_lanes(std::slice::from_ref(&rt.config)).unwrap();
        rt.domains = domains;
        rt.risk_domain = lanes.pop().unwrap();
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        let id = InstrumentId::new("pm.extra").unwrap();
        let spec = Json::object()
            .set("market", Json::object())
            .set("asset_id", Json::str("512"))
            .set("tick_size", Json::str("0.001"))
            .set("fee_upper_bps", Json::int(registered));
        rt.core_mut().register_personal_market(&id, &spec, &logical, &mono).unwrap();
        let primary = InstrumentId::new(CLAIM).unwrap();
        assert_eq!(protection::personal_fee_ceiling(rt, &primary, Bps(700)), Ok(Bps(default)));
        assert_eq!(protection::personal_fee_ceiling(rt, &id, Bps(700)), Ok(Bps(registered)));
        assert_eq!(protection::personal_fee_ceiling(rt, &id, Bps(registered - 1)), Err("ORDER_FEE_LIMIT"));
    }
}

// Seed Manual obligations through the same durable request and exact terms
// binding as the desktop. No strategy can impersonate the Manual owner.
fn manual_fixture_order(rt: &mut Runtime, slot: u32, instrument: &str, side: Side, qty: &str) -> ApprovedOrderRef {
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let owner = strategy_of(&rt.config);
    let id = format!("manual-fixture-{slot}");
    let order = Json::parse(r#"{"venue":"polymarket","product":"PREDICTION_CLAIM","order_type":"GTC",
        "quantity_kind":"SHARES","price":"0.5","fee_upper_bps":1000}"#).unwrap()
        .set("instrument", Json::str(instrument)).set("side", Json::str(side.as_str()))
        .set("quantity", Json::str(qty));
    let terms = Json::parse(r#"{"schema":"myrmeon-order-request/2","book":"personal",
        "origin":"PERSONAL","policy_version":1,"wait_policy":"NO_WAIT"}"#).unwrap()
        .set("request_id", Json::str(&id)).set("account_scope", Json::str(&rt.config.account))
        .set("authorization_generation", Json::int(rt.core().auth_generation() as i64))
        .set("deadline_ns", Json::str((logical.ticks_ns + rt.config.order_deadline_ns).to_string()))
        .set("order", order);
    let proof = Json::object().set("request_id", Json::str(&id))
        .set("terms_sha256", Json::str(Digest::of_json(&terms).hex()));
    rt.core_mut().submit_personal_request(&terms, &proof, &logical, &mono).unwrap();
    rt.core_mut().admit_personal_request(&id, &owner, 1, Price::parse("0.5").unwrap(),
        &BTreeMap::new(), &logical, &mono).unwrap()
        .unwrap_or_else(|| panic!("manual fixture admission: {:?}", rt.core().personal_request(&id)))
}

fn resting_claim(rt: &Runtime, slot: u32, side: Side) -> DecisionProposal {
    let mut proposal = proposal_for_lane(&rt.config, slot, "0.5", "10");
    proposal.trigger_key.mode = rt.config.mode;
    proposal.decision_key.trigger_digest = proposal.trigger_key.digest();
    let price = Price::parse("0.5").unwrap();
    proposal.actions = vec![Action::PlaceNative {
        venue: VenueId::new(&rt.config.venue_name).unwrap(),
        instrument: InstrumentId::new(CLAIM).unwrap(),
        product: Product::PredictionClaim,
        side,
        price,
        qty: Qty::parse("10").unwrap(),
        total_pusd: None,
        reduce_only: false,
        native_order: NativeOrder {
            order_type: "GTC".into(),
            ..Default::default()
        },
    }];
    proposal
}

// Seed a resting claim through the real admission, transport and venue-report paths.
// Only the subsequent operator cancellation can enter our in-memory writer.
#[test]
fn recovery_progress_rejects_stale_scope_even_with_a_valid_correction_ack() {
    for change in ["unchanged", "generation", "economic", "epoch", "rejected", "pending",
        "backpressure", "historical", "disconnected"] {
        let mut sim = Sim::new(false);
        let rt = &mut sim.rt;
        let proposal = resting_claim(rt, 0, Side::Buy);
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        let deadline = mono.ticks_ns + rt.config.order_deadline_ns;
        let receipt = rt.core_mut().admit_at_trigger_deadline(
            &proposal, &logical, &mono, Some(Price::parse("0.5").unwrap()), deadline,
        ).unwrap();
        accept_order(rt, &receipt.order_refs[0]);
        flush_core_events(rt);
        let end = rt.core().seq();
        rt.economic_restore_complete = false;
        rt.restore = RestoreState {
            epoch: 2, correction_end: end, reconciled_in_memory: true,
            diagnostics: Some(Json::object()),
            pending_cut: Some(recovery_review::Cut::capture(rt.core(), 2)),
            ..Default::default()
        };
        match change {
            "generation" => {
                let generation = rt.core().auth_generation();
                rt.core_mut().set_auth_generation(generation + 1);
            }
            "economic" => { rt.core_mut().stop("late emergency", &logical, &mono).unwrap(); }
            "epoch" => rt.restore.epoch += 1,
            "backpressure" => rt.backpressure = true,
            "historical" => rt.historical_read_pending = true,
            "disconnected" => rt.gateway_disconnected = true,
            "rejected" => rt.shutdown.applied_report(false),
            "pending" => {
                assert!(rt.shutdown.delivery.reports(vec![1], |_| {
                    assert!(rt.shutdown.reports_pending());
                    true
                }));
            }
            _ => {}
        }
        sim.ack();
        assert_eq!(sim.rt.journal.durable_prefix(), end);
        assert_eq!(sim.rt.economic_restore_complete, change == "unchanged", "{change}");
        if change == "pending" {
            assert!(sim.rt.restore.reconciled_in_memory);
            sim.rt.shutdown.applied_report(true);
            publish_recovery_progress(&mut sim.rt);
            assert!(sim.rt.economic_restore_complete);
            continue;
        }
        if change != "unchanged" {
            assert_eq!(sim.rt.restore.reason, "RECOVERY_EVIDENCE_CHANGED");
            assert!(!sim.rt.restore.reconciled_in_memory);
        }
    }
}

mod cancel_ownership_tests {
    include!("cancel_ownership_tests.rs");
}

#[cfg(feature = "capital-controlled-fixtures")]
mod rv5_tests {
    include!("rv5_paused_fills_tests.rs");
}

mod cancel_refusal_tests {
    include!("cancel_refusal_tests.rs");
}

fn resting_order(sim: &mut Sim) -> Json {
    resting_order_with_id(sim, "sim-gtc")
}

fn resting_order_with_id(sim: &mut Sim, native_id: &str) -> Json {
    let rt = &mut sim.rt;
    let proposal = resting_claim(rt, 0, Side::Buy);
    let price = Price::parse("0.5").unwrap();
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let deadline = mono.ticks_ns + rt.config.order_deadline_ns;
    let receipt = rt
        .core_mut()
        .admit_at_trigger_deadline(&proposal, &logical, &mono, Some(price), deadline)
        .unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
    accept_identified(rt, &receipt.order_refs[0], native_id);
    flush_core_events(rt);
    sim.ack();
    let view = sim.status();
    let row = &view.get("orders").unwrap().as_array().unwrap()[0];
    assert_eq!(row.bool_field("cancelable"), Ok(true));
    revised("CANCEL", &view)
        .set("order", row.get("id").unwrap().clone())
        .set("order_revision", row.get("revision").unwrap().clone())
}

// A Polymarket terminal must bind the same nonzero order hash as the
// initial acceptance, including across the split-Journal simulation.
const EXIT_CLAIM_HASH: &str = "0x5757575757575757575757575757575757575757575757575757575757575757";

fn accept_order(rt: &mut Runtime, order: &ApprovedOrderRef) -> VenueReport {
    accept_identified(rt, order, "sim-gtc")
}

fn accept_identified(rt: &mut Runtime, order: &ApprovedOrderRef, claim_id: &str) -> VenueReport {
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let fact = TransportFact {
        writer_id: "synthetic-placement".into(),
        writer_sequence: order.economic_revision,
        logical_order_id: order.logical_order_id,
        attempt_id: SendAttemptId::derive(order.logical_order_id, 1, 0),
        kind: TransportKind::WriterStarted,
        wire_digest: Digest::of(b"sim"),
        clock: mono.clone(),
        causal_ref: None,
    };
    rt.core_mut()
        .install_transport_fact(&fact, &logical, &mono)
        .unwrap();
    let report = VenueReport {
        claim_position: None,
        kind: VenueReportKind::Accepted,
        venue: order.venue.clone(),
        account: AccountId::new(&rt.config.account).unwrap(),
        instrument: order.instrument.clone(),
        venue_order_id: if claim_id.starts_with("algo:") {
            claim_id.into()
        } else if rt.config.binance.is_some() {
            (100 + order.economic_revision).to_string()
        } else {
            claim_id.into()
        },
        client_order_id: order.client_order_id.as_str().into(),
        native_trade_id: None,
        qty: Qty::ZERO,
        price: order.price,
        gross_quote: None,
        fee: Cash::ZERO,
        fee_asset: AssetId::new(&rt.config.quote).unwrap(),
        time: logical.clone(),
        provenance: "sim".into(),
    };
    rt.core_mut()
        .apply_report(&report, &logical, &mono)
        .unwrap();
    report
}

#[test]
fn operator_retirement_cancels_opening_only_after_both_acks() {
    let mut sim = Sim::new(true);
    let risk = sim.rt.config.execution_risk.take().unwrap();
    let exit = risk
        .get("manual_exit")
        .unwrap()
        .clone()
        .set("cancel_opening", Json::Bool(true));
    sim.rt.config.execution_risk = Some(risk.set("manual_exit", exit));
    resting_order(&mut sim);
    let close = command(1, revised("CLOSE_AND_STOP", &sim.status()));
    operator::dispatch(&mut sim.rt, &close).unwrap();
    operator::finish_if_clear(&mut sim.rt);
    assert!(sim.rt.operator_cancel.is_none());
    sim.ack();
    operator::finish_if_clear(&mut sim.rt);
    assert!(sim.rt.operator_cancel.is_some());
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
    sim.ack();
    assert_eq!(
        sim.cancels.recv_timeout(Duration::from_secs(5)).unwrap(),
        "sim-gtc"
    );
    operator::finish_if_clear(&mut sim.rt);
    assert!(sim.rt.operator_cancel.is_none());
    assert!(sim.rt.core().active_orders().next().is_some());
    sim.rt.gateway.shutdown();
}

/// Hold the first account read across a real Core fill, then let the same
/// observer recover on a second, independent read. There is no H1 request.
#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn r2_crossed_buy_cut_rechecks_without_a_phantom_external_order() {
    use std::sync::mpsc;
    let mut sim = Sim::fixture(false, None, true);
    sim.rt.config.allocations[0].0 = "desk-tickets".into();
    sim.rt.config.execution_authorizations.clear();
    sim.rt.config.execution_risk = Some(
        Json::object()
            .set("manual_operator", Json::str("private-operator"))
            .set("account_watch", Json::Bool(true))
            .set("refresh_ms", Json::int(5000))
            .set("valid_ms", Json::int(20000)),
    );
    sim.rt.config.recovery = Some(Json::object());
    sim.rt.config.capital_fixture = Some((Digest::of(b"r2-crossing"), sim._scratch.0.clone()));
    sim.rt.config.opening_book = sim.rt.config.desktop_opening();
    let (domains, mut lanes, _) = install_lanes(std::slice::from_ref(&sim.rt.config)).unwrap();
    sim.rt.domains = domains;
    sim.rt.risk_domain = lanes.pop().unwrap();
    sim.rt.gateway.authorize_strategy("desk-tickets");
    let ticket = manual_fixture_order(&mut sim.rt, 1, CLAIM, Side::Buy, "10");
    let accepted = accept_order(&mut sim.rt, &ticket);
    flush_core_events(&mut sim.rt);
    sim.ack();

    let (begun, started) = mpsc::channel();
    let (publish, inbox) = mpsc::channel::<Snapshot>();
    let inbox = Mutex::new(inbox);
    protection::init(&mut sim.rt, Some(Box::new(move |input| {
        begun.send(input.fills.len()).unwrap();
        Ok(inbox.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap())
    }))).unwrap();
    protection::tick(&mut sim.rt);
    assert_eq!(started.recv_timeout(Duration::from_secs(2)).unwrap(), 0);

    let native = format!("137:0x{:064x}:0", 187);
    let six = Cash::parse("6").unwrap();
    apply_sale_report(&mut sim.rt, VenueReport {
        kind: VenueReportKind::PartiallyFilled, qty: Qty::parse("6").unwrap(),
        gross_quote: Some(Cash::parse("3").unwrap()),
        native_trade_id: Some(native.clone()), ..accepted
    });
    flush_core_events(&mut sim.rt);
    sim.ack();
    let order = sim.rt.core().order(&ticket.logical_order_id).unwrap();
    assert_eq!(order.filled_qty, six);
    assert_eq!(order.fills.len(), 1);
    let venue = order.venue_order_id.clone().unwrap();
    let cash = sim.rt.core().ledger().total(&AssetId::new(&sim.rt.config.quote).unwrap()).unwrap();
    let mut page = cut_snapshot(&sim.rt, cash, six);
    page.pm_open_order(CLAIM, &venue, &wallet_claim_row(&venue, "BUY", "10", "6", "0.5")).unwrap();
    page.pm_own_verified.insert((CLAIM.to_owned(), venue.clone()), Some(six));
    // First dispatch did not know the fill. Do not add receipt coverage to it.
    publish.send(page.clone()).unwrap();
    let cut = page.pm_cut.as_mut().unwrap();
    cut.block_number = 101;
    cut.block_hash = format!("0x{:064x}", 101);
    page.pm_fill_coverage.insert(native.clone(), crate::account_watch::FillCoverage {
        native_trade_id: native, tx_hash: format!("0x{:064x}", 187), log_index: 0,
        block_number: 100, block_hash: format!("0x{:064x}", 100),
        wallet: "0x00000000000000000000000000000000000000aa".into(),
        chain_id: 137, asset_id: "123".into(), order_hash: venue, side: Side::Buy,
        shares: six, gross_quote: Cash::parse("3").unwrap(), fee: order.fills[0].fee,
        fee_asset: order.fills[0].fee_asset.as_str().to_owned(),
    });
    // Hold the second read as well, so slow CI cannot skip the stale state.
    let until = Instant::now() + Duration::from_secs(4);
    loop {
        protection::tick(&mut sim.rt);
        if let Ok(fills) = started.try_recv() {
            assert_eq!(fills, 1);
            break;
        }
        assert!(Instant::now() < until, "no expedited recheck before 5s normal refresh");
        std::thread::sleep(Duration::from_millis(10));
    }
    let status = sim.rt.protection.status(&sim.rt);
    let view = status.get("resource").unwrap();
    assert_eq!(view.int_field("external_count"), Ok(0));
    assert!(view.get("external_holds").unwrap().as_object().unwrap().is_empty());
    assert!(view.int_field("end_sequence").unwrap() > view.int_field("start_sequence").unwrap());
    assert_eq!(protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")),
               Some("ACCOUNT_RESOURCE_STALE"));
    publish.send(page).unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        protection::tick(&mut sim.rt);
        if protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")).is_none() { break; }
        assert!(Instant::now() < until, "fresh observation did not restore inventory");
        std::thread::sleep(Duration::from_millis(10));
    }
    let status = sim.rt.protection.status(&sim.rt);
    let view = status.get("resource").unwrap();
    assert_eq!(view.int_field("external_count"), Ok(0));
    assert_eq!(view.get("ceilings").unwrap().get("desk-tickets").unwrap().str_field(CLAIM), Ok("6"));
    assert_eq!(sim.rt.core().order(&ticket.logical_order_id).unwrap().fills.len(), 1);
    sim.rt.gateway.shutdown();
}

/// V02: a synchronized account is not the same as one action being ready.
/// When a fresh observation contains the shared quote but not the targeted
/// outcome asset, PREVIEW, admission and the final Gateway write fence all
/// refuse the dependent BUY with the same asset-specific reason, while the
/// readiness projection still reports the account sync as successful.
#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn v02_missing_target_asset_denies_preview_admission_and_final_write_consistently() {
    let mut sim = Sim::fixture(false, None, true);
    sim.rt.config.allocations[0].0 = "desk-tickets".into();
    sim.rt.config.execution_authorizations.clear();
    sim.rt.config.execution_risk = Some(
        Json::object()
            .set("manual_operator", Json::str("private-operator"))
            .set("account_watch", Json::Bool(true))
            .set("refresh_ms", Json::int(5000))
            .set("valid_ms", Json::int(20000)),
    );
    sim.rt.config.recovery = Some(Json::object());
    sim.rt.config.capital_fixture = Some((Digest::of(b"v02-missing-target"), sim._scratch.0.clone()));
    sim.rt.config.opening_book = sim.rt.config.desktop_opening();
    let (domains, mut lanes, _) = install_lanes(std::slice::from_ref(&sim.rt.config)).unwrap();
    sim.rt.domains = domains;
    sim.rt.risk_domain = lanes.pop().unwrap();
    sim.rt.gateway.authorize_strategy("desk-tickets");

    // A fresh, complete account read that contains the shared quote balance
    // but not the outcome token this BUY targets.
    let mut snapshot = Snapshot::default();
    snapshot.pm_orders_observed = true;
    snapshot
        .balance("pUSD", Cash::parse("10000").unwrap(), Cash::ZERO)
        .unwrap();
    snapshot.pm_cut = Some(crate::account_watch::BalanceCut {
        wallet: "0x00000000000000000000000000000000000000aa".into(),
        chain_id: 137,
        block_number: 100,
        block_hash: format!("0x{:064x}", 100),
        claims: BTreeMap::from([(CLAIM.to_owned(), "123".into())]),
    });
    let read = CutRead::new(snapshot);
    read.install(&mut sim.rt);
    protection::tick(&mut sim.rt);
    pump_watch(&mut sim.rt, 450);

    let terms = Json::object().set(
        "order",
        Json::object()
            .set("product", Json::str("PREDICTION_CLAIM"))
            .set("instrument", Json::str(CLAIM))
            .set("side", Json::str("BUY"))
            .set("order_type", Json::str("GTC"))
            .set("quantity_kind", Json::str("SHARES"))
            .set("quantity", Json::str("10"))
            .set("price", Json::str("0.5"))
            .set("fee_upper_bps", Json::int(0)),
    );
    let expected = Some("ACCOUNT_RESOURCE_UNOBSERVED");
    // PREVIEW gate (personal::dispatch calls only this function for PREVIEW).
    assert_eq!(protection::inventory_terms_deny(&sim.rt, &terms), expected);
    // Admission gate.
    assert_eq!(
        protection::personal_terms_resource_deny(
            &sim.rt,
            &StrategyId::new("desk-tickets").unwrap(),
            &terms,
            Price::parse("0.5").unwrap(),
        ),
        expected
    );
    // The readiness projection separates successful sync from action readiness
    // and names each dependency asset, version and reason.
    let readiness = protection::action_readiness(&sim.rt, &terms);
    assert_eq!(readiness.bool_field("sync_ready"), Ok(true));
    assert_eq!(readiness.bool_field("action_ready"), Ok(false));
    assert_eq!(
        readiness.str_field("action_reason"),
        Ok("ACCOUNT_RESOURCE_UNOBSERVED")
    );
    let rows = readiness.get("assets").unwrap().as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].str_field("role"), Ok("base"));
    assert_eq!(rows[0].bool_field("observed"), Ok(false));
    assert_eq!(rows[0].bool_field("ready"), Ok(false));
    assert_eq!(
        rows[0].str_field("reason"),
        Ok("ACCOUNT_RESOURCE_UNOBSERVED")
    );
    assert_eq!(rows[1].str_field("role"), Ok("quote"));
    assert_eq!(rows[1].bool_field("ready"), Ok(true));
    // The service STATUS carries the same per-asset readiness report.
    let status = sim.rt.protection.status(&sim.rt);
    assert_eq!(
        status.get("readiness").unwrap().bool_field("sync_ready"),
        Ok(true)
    );
    let status_rows = status
        .get("readiness")
        .unwrap()
        .get("assets")
        .unwrap()
        .as_array()
        .unwrap();
    let base = status_rows
        .iter()
        .find(|row| row.str_field("asset") == Ok(CLAIM))
        .expect("base readiness row");
    assert_eq!(base.bool_field("ready"), Ok(false));

    // Final Gateway write gate: direct Core admission bypasses the earlier
    // gates only to produce the order reference the writer re-checks.
    let ticket = manual_fixture_order(&mut sim.rt, 1, CLAIM, Side::Buy, "10");
    flush_core_events(&mut sim.rt);
    let now = sim.rt.authority.now().ticks_ns;
    assert!(!protection::final_write_ready(
        &sim.rt,
        &ticket,
        now
    ));
    sim.rt.gateway.shutdown();
}

#[test]
fn static_live_replay_restores_the_pin_without_a_trading_lease() {
    for restart in [false, true] {
        let mut sim = Sim::new(false);
        let owner = sim.rt.config.execution_authorizations[0].strategy_id.clone();
        let digest = Digest::of(b"reviewed");
        sim.rt.config.live_config_digest = Some(digest);
        // A rolled-back clock makes the pinned expiry look far in the future.
        sim.rt.config.live_strategy_expiries.insert(owner.clone(), i64::MAX);
        bind_static_leases(&sim.rt.config, &sim.rt.gateway, restart);
        sim.rt.gateway.bind_strategy_lease(&owner, digest, i64::MAX);
        assert_eq!(sim.rt.gateway.strategy_lease_active(&owner), !restart);
        assert_eq!(sim.rt.gateway.attempted_count(), 0);
    }
}

#[test]
fn replay_of_a_live_non_desk_allocation_cannot_derive_a_worker() {
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    sim_grant(&mut sim, true);
    propose(&mut sim.rt, desk_allocation("80"));
    sim.ack_events();
    assert!(sim.rt.core().capital().grant().unwrap().desk_source.is_none());
    propose(&mut sim.rt, desk_activation("A", "confirmed"));
    sim.ack_events();
    let id = StrategyId::new("A").unwrap();
    assert!(sim.rt.core().capital().confirmed_contract(&id).is_some());
    sim.rt.config.mode = Mode::Live;
    sim.rt.restore.epoch = 2;
    sim.rt.economic_restore_complete = true;
    let attempts = capital::WORKER_LAUNCH_ATTEMPTS.get();
    let before = sim.rt.core().to_state_json();
    capital::restore_workers(&mut sim.rt);
    assert_eq!(capital::WORKER_LAUNCH_ATTEMPTS.get(), attempts);
    assert!(!sim.rt.gateway.capital_lease_active(&id));
    assert_eq!(sim.rt.core().to_state_json(), before);
}

#[test]
fn personal_cancel_after_entry_expiry_only_targets_existing_order() {
    let mut sim = Sim::new(false);
    let request = resting_order(&mut sim);
    let owner = sim.rt.config.execution_authorizations[0].strategy_id.clone();
    sim.rt.gateway.bind_strategy_lease(&owner, Digest::ZERO, 1);
    assert!(!sim.rt.gateway.strategy_lease_active(&owner));
    operator::dispatch(&mut sim.rt, &command(71, request)).unwrap();
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
    sim.ack();
    assert_eq!(sim.cancels.recv_timeout(Duration::from_secs(5)).unwrap(), "sim-gtc");
    assert!(!sim.rt.gateway.strategy_lease_active(&owner));
}

#[test]
fn operator_rejects_absent_or_ambiguous_static_owner_before_any_effect() {
    let mut sim = Sim::new(false);
    let cancel = command(2, resting_order(&mut sim));
    let rt = &mut sim.rt;
    let grant = rt.config.sole_execution_grant().unwrap().clone();
    let before = rt.core().ledger().to_state_json();
    for grants in [vec![], vec![grant.clone(), grant.clone()]] {
        rt.config.execution_authorizations = grants;
        assert!(rt.config.original_book_owner().is_err());
        assert!(matches!(operator::dispatch(rt, &cancel),
            Err(EconError::Unsupported("MANUAL_CONTRACT_SCOPE_MISMATCH"))));
        assert!(rt.operator_cancel.is_none());
        assert_eq!(rt.core().ledger().to_state_json(), before);
    }
}

#[test]
fn operator_cancel_checks_revision_then_dispatches_once_after_ack() {
    let mut sim = Sim::new(false);
    let request = resting_order(&mut sim);
    let stale = command(
        1,
        request
            .clone()
            .set("order_revision", Json::str(Digest::ZERO.hex())),
    );
    let cancel = command(2, request);
    let rt = &mut sim.rt;
    let before = rt.core().ledger().to_state_json();
    assert!(matches!(
        operator::dispatch(rt, &stale),
        Err(EconError::Unsupported("CANCEL_TARGET_UNAVAILABLE"))
    ));
    assert!(rt.operator_cancel.is_none());
    let pending = operator::dispatch(rt, &cancel).unwrap();
    let row = &pending.get("orders").unwrap().as_array().unwrap()[0];
    assert_eq!(row.bool_field("cancelable"), Ok(false));
    assert_eq!(row.str_field("cancel_state"), Ok("PENDING"));
    assert!(rt.operator_cancel.is_some());
    operator::release_confirmed(rt);
    assert!(rt.operator_cancel.is_some());
    assert_eq!(rt.gateway.attempted_count(), 0);
    assert_eq!(
        operator::dispatch(rt, &cancel)
            .unwrap()
            .bool_field("replayed"),
        Ok(true)
    );
    sim.ack();
    assert!(sim.rt.operator_cancel.is_none());
    assert_eq!(
        sim.cancels.recv_timeout(Duration::from_secs(5)).unwrap(),
        "sim-gtc"
    );
    assert_eq!(
        operator::dispatch(&mut sim.rt, &cancel)
            .unwrap()
            .bool_field("replayed"),
        Ok(true)
    );
    sim.rt.gateway.shutdown();
    assert!(sim.cancels.try_recv().is_err());
    assert_eq!(sim.rt.core().ledger().to_state_json(), before);
    assert!(sim.rt.core().active_orders().next().unwrap().is_open());
}

#[test]
fn operator_stop_invalidates_cancel_before_ack() {
    let mut sim = Sim::new(false);
    let cancel = command(1, resting_order(&mut sim));
    operator::dispatch(&mut sim.rt, &cancel).unwrap();
    operator::dispatch(&mut sim.rt, &command(2, request("EMERGENCY_STOP"))).unwrap();
    sim.ack();
    assert!(sim.rt.operator_cancel.is_none());
    let order = sim.rt.core().active_orders().next().unwrap();
    assert_eq!(
        order.cancel_transport,
        Some(TransportKind::CancelProvenNotSent)
    );
    assert!(order.is_open());
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
    assert!(sim.cancels.try_recv().is_err());
}

fn admit_exit(
    rt: &mut Runtime,
    proposal: &DecisionProposal,
) -> myrmeon_core::core::DecisionAdmission {
    let session = authenticated_session(&rt.config, 1, &proposal.strategy_instance, 1).unwrap();
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let prices = BTreeMap::from([(
        InstrumentId::new(&rt.config.instrument).unwrap(),
        Price::parse(if rt.config.binance.is_some() {
            "100"
        } else {
            "0.5"
        })
        .unwrap(),
    )]);
    if rt.config.product == Product::Spot {
        for (symbol, price) in &prices {
            rt.core_mut().set_spot_position_mark(symbol, *price);
        }
    }
    let deadline = mono.ticks_ns + rt.config.order_deadline_ns;
    rt.admit_scoped(
        &session,
        proposal,
        &logical,
        &mono,
        &prices,
        &BTreeMap::new(),
        Some(deadline),
    )
    .unwrap()
    .admission
}

#[test]
fn operator_exit_waits_for_journal_then_releases_exactly_once() {
    let mut sim = Sim::fixture(
        true,
        Some((Cash::parse("10").unwrap(), Cash::parse("4").unwrap())),
        true,
    );
    let close = command(1, revised("CLOSE_AND_STOP", &sim.status()));
    operator::dispatch(&mut sim.rt, &close).unwrap();
    sim.ack();
    await_match(&mut sim.rt);
    let mono = sim.rt.authority.now();
    let capped = operator::limit_deadline(&sim.rt, &strategy_of(&sim.rt.config), &mono, Some(i64::MAX))
        .unwrap()
        .unwrap();
    assert!(capped > mono.ticks_ns && capped <= mono.ticks_ns + 60_000_000_000);
    let sell = resting_claim(&sim.rt, 0, Side::Sell);
    let first = admit_exit(&mut sim.rt, &sell);
    let [order] = first.submission_refs() else {
        panic!("expected one sale")
    };
    assert!(operator::defer_exit(
        &mut sim.rt,
        order,
        &None,
        first.receipt.accepted_cursor
    ));
    flush_core_events(&mut sim.rt);
    operator::release_confirmed(&mut sim.rt);
    assert_eq!(sim.status().str_field("exit_phase"), Ok("WAITING_JOURNAL"));
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
    sim.ack();
    assert!(sim.rt.protection.pending_exits.is_empty());
    assert_eq!(
        sim.cancels.recv_timeout(Duration::from_secs(3)).unwrap(),
        "simulated-placement"
    );
    operator::release_confirmed(&mut sim.rt);
    assert_eq!(sim.rt.gateway.attempted_count(), 1);
}

#[test]
fn operator_exit_survives_other_delivery_but_never_revives_a_retired_review() {
    use gateway::{GatewayEvent, WriterBarrier, WriterBarrierPoint};
    const WAIT: Duration = Duration::from_secs(5);
    struct Park(mpsc::Sender<String>, Mutex<mpsc::Receiver<()>>);
    impl WriterBarrier for Park {
        fn reached(&self, point: WriterBarrierPoint, order: &ApprovedOrderRef) {
            if point == WriterBarrierPoint::BeforeFirstWrite {
                self.0.send(order.logical_order_id.hex()).unwrap();
                self.1.lock().unwrap().recv_timeout(WAIT).unwrap();
            }
        }
    }
    // Pause inside the mock syscall, after the authority read and before
    // accepting a byte. The production barrier hooks all run outside the gate.
    struct InsideWrite(mpsc::Sender<()>, Mutex<mpsc::Receiver<()>>, mpsc::Sender<String>);
    impl VenueTransport for InsideWrite {
        fn endpoint(&self) -> String { "memory".into() }
        fn send_order(&self, _: &Json, first: &mut FirstWrite<'_>) -> std::io::Result<()> {
            first(&mut || {
                self.0.send(()).unwrap();
                self.1.lock().unwrap().recv_timeout(WAIT).unwrap();
                self.2.send("simulated-placement".into()).unwrap();
                Ok(1)
            })?;
            Ok(())
        }
    }
    struct ResumeSameBytes(mpsc::Sender<()>, Mutex<mpsc::Receiver<()>>, mpsc::Sender<String>);
    impl VenueTransport for ResumeSameBytes {
        fn endpoint(&self) -> String { "memory".into() }
        fn send_order(&self, _: &Json, first: &mut FirstWrite<'_>) -> std::io::Result<()> {
            let mut write = || { self.2.send("simulated-placement".into()).unwrap(); Ok(1) };
            assert_eq!(first(&mut write).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
            self.0.send(()).unwrap();
            self.1.lock().unwrap().recv_timeout(WAIT).unwrap();
            first(&mut write)?;
            Ok(())
        }
    }
    for case in ["inside_write", "first_fill", "cancel", "split", "partial_cancel",
        "before_write_first_fill", "before_write_cancel", "before_write_split",
        "before_write_partial_cancel", "batch_pending", "before_write_batch_pending",
        "delivery", "ack", "fill", "scope", "failed_scope", "own_scope", "stop", "revoked", "risk", "pending", "wrong_account",
        "before_write_stop", "before_write_revoked", "before_write_risk",
        "before_write_pending", "before_write_wrong_account", "before_write_changed", "before_write_bounded"]
    {
        let held = Cash::parse("10").unwrap();
        let mut sim = Sim::fixture(true, Some((held, Cash::parse("4").unwrap())), true);
        let rt = &mut sim.rt;
        let owner = strategy_of(&rt.config);
        let sibling = StrategyId::new("other-owner").unwrap();
        let quote = rt.core().config().quote.clone();
        rt.core_mut().allocate(&sibling, &quote, Cash::parse("100").unwrap()).unwrap();
        let (ready, parked) = mpsc::channel();
        let (resume, release) = mpsc::channel();
        let (writes, received) = mpsc::channel();
        let (tx, facts) = mpsc::channel();
        rt.gateway.shutdown();
        let config = GatewayWriterConfig::new("sim", rt.config.mode, rt.config.account.clone(), "memory")
            .with_risk_domain(rt.risk_domain.clone())
            .with_authorized_strategies([owner.as_str().to_owned()])
            .with_test_barrier(Arc::new(Park(ready, Mutex::new(release))));
        let gate = gateway::PreparedGate::new(&config, &rt.authority);
        let probe = gate.reports();
        rt.shutdown.delivery = Arc::new(shutdown::Delivery::bound(&gate));
        let (entry, inside) = mpsc::channel();
        let (finish, proceed) = mpsc::channel();
        let transport: Arc<dyn VenueTransport> = if case == "inside_write" {
            Arc::new(InsideWrite(entry, Mutex::new(proceed), writes))
        } else if case == "before_write_batch_pending" {
            Arc::new(ResumeSameBytes(entry, Mutex::new(proceed), writes))
        } else { Arc::new(Venue(writes, true)) };
        rt.gateway = GatewayWriter::spawn_on(
            gate, config, transport, rt.authority.clone(),
            Box::new(move |event| {
                if let GatewayEvent::Fact(f) = event { tx.send(f).unwrap(); }
            }),
        );
        let duplicate = if case == "fill" {
            let mut earlier = resting_claim(rt, 2, Side::Buy);
            earlier.strategy_instance = sibling.clone();
            earlier.decision_key.strategy_id = sibling.clone();
            let mono = rt.authority.now();
            let logical = rt.visible_time(&mono, None);
            let deadline = mono.ticks_ns + rt.config.order_deadline_ns;
            let filled = rt.core_mut().admit_at_trigger_deadline(
                &earlier, &logical, &mono, Some(Price::parse("0.5").unwrap()), deadline)
                .unwrap().order_refs.remove(0);
            let accepted = accept_identified(rt, &filled, &format!("0x{}", "ba".repeat(32)));
            let fill = VenueReport { kind: VenueReportKind::Filled, qty: filled.qty,
                native_trade_id: Some("sibling-fill".into()), gross_quote: Some(Cash::parse("5").unwrap()),
                ..accepted };
            rt.core_mut().apply_report(&fill, &logical, &mono).unwrap();
            assert!(!rt.core().has_unresolved_settlement());
            flush_core_events(rt);
            sim.ack();
            observe(&mut sim.rt, "9995", Cash::parse("20").unwrap());
            Some(fill)
        } else {
            observe(rt, "10000", held);
            None
        };
        await_match(&mut sim.rt);
        let close = command(1, revised("CLOSE_AND_STOP", &sim.status()));
        operator::dispatch(&mut sim.rt, &close).unwrap();
        sim.ack();
        let rt = &mut sim.rt;
        // A lower bid by another owner on the same claim already holds its
        // principal and fee. Its writer facts and reports can overlap the exit.
        let mut buy = resting_claim(rt, 1, Side::Buy);
        buy.strategy_instance = sibling.clone();
        buy.decision_key.strategy_id = sibling.clone();
        // The adverse case alone has a crossing predecessor. A lower
        // bounded sibling remains independent even while UNKNOWN.
        let bid = Price::parse(if case == "before_write_changed" { "0.5" } else { "0.4" }).unwrap();
        if let Action::PlaceNative { price, .. } = &mut buy.actions[0] { *price = bid; }
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        let deadline = mono.ticks_ns + rt.config.order_deadline_ns;
        let other = rt.core_mut().admit_at_trigger_deadline(
            &buy, &logical, &mono, Some(bid), deadline).unwrap().order_refs.remove(0);
        let sell = resting_claim(rt, 0, Side::Sell);
        let admitted = admit_exit(rt, &sell);
        assert!(admitted.should_submit, "{case}: {:?}", admitted.receipt);
        let order = &admitted.submission_refs()[0];
        assert!(operator::defer_authorized_exit(rt, order, &None, admitted.receipt.accepted_cursor, None));
        let through = rt.core().seq();
        flush_core_events(rt);
        let deliver = |rt: &mut Runtime, writer_sequence, kind| {
            let mono = rt.authority.now();
            let logical = rt.visible_time(&mono, None);
            let fact = TransportFact {
                writer_id: "sibling".into(), writer_sequence, kind, clock: mono.clone(),
                logical_order_id: other.logical_order_id, causal_ref: None,
                attempt_id: SendAttemptId::derive(other.logical_order_id, other.auth_generation, 0),
                wire_digest: Digest::of(b"sibling"),
            };
            order_isolation::writer_fact(rt, &fact, &logical, &mono).unwrap();
            rt.shutdown.applied_writer(true, writer_sequence);
            rt.observe_scoped_responsibility(other.logical_order_id);
            capital::refresh_risk_fence(rt);
            flush_core_events(rt);
        };
        deliver(rt, 1, TransportKind::WriterStarted);
        assert!(rt.core().evidence_sequence() > through);
        let ack = VenueReport {
            claim_position: None, kind: VenueReportKind::Accepted, venue: other.venue.clone(),
            account: AccountId::new(&rt.config.account).unwrap(), instrument: other.instrument.clone(),
            venue_order_id: EXIT_CLAIM_HASH.into(), client_order_id: other.client_order_id.as_str().into(),
            native_trade_id: None, qty: Qty::ZERO, price: other.price, gross_quote: None,
            fee: Cash::ZERO, fee_asset: quote, time: logical.clone(), provenance: "sim".into(),
        };
        let (tx, rx) = mpsc::channel();
        let (normal, _wake) = mpsc::channel();
        let urgent = UrgentIngress { tx, normal, armed: Arc::new(std::sync::atomic::AtomicBool::new(false)) };
        let mut archive = order_archive::Lane::new(urgent, None, None).unwrap();
        let variant = case.strip_prefix("before_write_").unwrap_or(case);
        let trade = |kind, qty: &str, gross: &str, id: &str| VenueReport {
            kind, qty: Qty::parse(qty).unwrap(), gross_quote: Some(Cash::parse(gross).unwrap()),
            native_trade_id: Some(id.to_owned()), ..ack.clone()
        };
        let first = trade(VenueReportKind::PartiallyFilled, "4", "1.6", "other-1");
        let cancel = VenueReport { kind: VenueReportKind::Canceled, ..ack.clone() };
        let events = match variant {
            "first_fill" => vec![trade(VenueReportKind::Filled, "10", "4", "other-full")],
            "cancel" => vec![cancel.clone()],
            "split" | "batch_pending" => vec![first.clone(),
                trade(VenueReportKind::Filled, "6", "2.4", "other-2")],
            "partial_cancel" => vec![first.clone(), VenueReport { qty: first.qty, ..cancel }],
            _ => vec![],
        };
        let mut batch = |rt: &mut Runtime, inputs: Vec<VenueReport>, pending: bool| {
            if inputs.is_empty() {
                let Event::VenueReport(r, mono) = rx.recv_timeout(WAIT).unwrap() else { panic!() };
                handle_venue_report(rt, &mut archive, r, mono);
                assert!(!rt.shutdown.reports_pending());
                return;
            }
            let count = inputs.len();
            assert!(rt.shutdown.delivery.reports(inputs, |r| {
                // The parked writer has not taken the gate. Enqueueing a
                // registered batch must not hold it either.
                if case == "before_write_pending" { assert!(!probe.contended()); }
                archive.sender.send(Event::VenueReport(r, rt.authority.now()))
            }));
            assert!(rt.shutdown.reports_pending());
            for i in 0..count - usize::from(pending) {
                let Event::VenueReport(r, mono) = rx.recv_timeout(WAIT).unwrap() else { panic!() };
                handle_venue_report(rt, &mut archive, r, mono);
                assert_eq!(rt.shutdown.reports_pending(), i + 1 < count);
            }
        };
        let mut report = |rt: &mut Runtime, input: VenueReport, pending: bool, change: bool| {
            if rt.shutdown.reports_pending() && !pending {
                batch(rt, Vec::new(), false);
                return;
            }
            if !change || events.is_empty() {
                batch(rt, vec![input], pending);
                return;
            }
            // One accepted batch includes the first economic event and its
            // successor. A parked final report must not publish a partial cut.
            batch(rt, events.clone(), variant == "batch_pending");
            if variant == "batch_pending" { return; }
            assert!(!rt.shutdown.rejected_input(), "{case}");
            let applied = rt.core().seq();
            batch(rt, events.clone(), false);
            assert_eq!(rt.core().seq(), applied, "repeated economic report in {case}");
        };
        let scope = |rt: &mut Runtime, who: &StrategyId, expected| {
            let key = format!("manual-reducing-{}", Digest::of(who.as_str().as_bytes()).hex());
            rt.protection.restrict_to_reductions(&rt.gateway, who.clone());
            exit_journal::write(rt, who, |core| core.change_risk(&key, expected, "local-operator",
                "REDUCE_ONLY", None, Json::object().set("state", Json::str("REDUCING"))
                    .set("strategy", Json::str(who.as_str())), &logical, &mono))
        };
        let scoped = matches!(case, "scope" | "failed_scope" | "own_scope")
            .then(|| scope(rt, &sibling, 0).unwrap());
        if case != "delivery" {
            report(rt, ack.clone(), false, false);
            assert_eq!(rt.core().order(&other.logical_order_id).unwrap().state.as_str(), "ACKED");
            let after = rt.core().seq();
            report(rt, ack.clone(), false, false);
            if let Some(fill) = duplicate.clone() { report(rt, fill, false, false); }
            assert_eq!(rt.core().seq(), after, "duplicate report was posted again");
            if !events.is_empty() && !case.starts_with("before_write_") {
                report(rt, ack.clone(), false, true);
            }
            if case == "pending" { report(rt, ack.clone(), true, false); }
            if case == "wrong_account" {
                report(rt, VenueReport { account: AccountId::new("foreign").unwrap(), ..ack.clone() }, false, false);
                assert!(rt.shutdown.rejected_input());
            }
        }
        assert!(received.try_recv().is_err());
        let interrupt = |rt: &Runtime| match case {
            "stop" | "before_write_stop" => { rt.gateway.stop(); rt.gateway.resume(); }
            "revoked" | "before_write_revoked" => rt.gateway.set_auth_generation(order.auth_generation + 1),
            "risk" | "before_write_risk" => {
                rt.gateway.set_history_conflict(false, BTreeSet::from([order.instrument.clone()]));
                rt.gateway.set_history_conflict(false, BTreeSet::new());
            }
            _ => (),
        };
        let succeeds = matches!(case, "inside_write" | "delivery" | "ack" | "fill" | "scope" | "before_write_bounded")
            || matches!(case, "pending" | "batch_pending")
            || !events.is_empty();
        let reaches_writer = succeeds || scoped.is_some() || case.starts_with("before_write");
        if !reaches_writer { interrupt(rt); }
        sim.ack();
        let rt = &mut sim.rt;
        assert_eq!(rt.journal.durable_prefix(), through);
        if matches!(case, "pending" | "batch_pending") {
            assert_eq!(rt.protection.pending_exits.len(), 1);
            // Also enter below the outer check as if registration won
            // between selecting this item and constructing its permit.
            rt.shutdown.placements_deferred = false;
            operator::release_ready_exits(rt);
            assert!(rt.shutdown.placements_deferred);
            assert_eq!(rt.protection.pending_exits.len(), 1);
            assert!(!rt.gateway.is_sealed(&order.logical_order_id));
            assert!(parked.try_recv().is_err());
            report(rt, ack.clone(), false, false);
            assert!(!rt.shutdown.placements_deferred);
        }
        assert!(rt.protection.pending_exits.is_empty());
        operator::release_confirmed(rt);
        if reaches_writer {
            assert_eq!(parked.recv_timeout(WAIT).expect(case), order.logical_order_id.hex());
            deliver(rt, 2, TransportKind::HandedOff);
            interrupt(rt);
            if case != "delivery" {
                if let Some(seq) = scoped {
                    match case {
                        "failed_scope" => assert!(scope(rt, &sibling, 0).is_err()),
                        "own_scope" => { scope(rt, &owner, 0).unwrap(); }
                        _ => { scope(rt, &sibling, seq).unwrap(); }
                    }
                }
                let mut next = duplicate.clone().unwrap_or_else(|| ack.clone());
                if case == "before_write_wrong_account" { next.account = AccountId::new("foreign").unwrap(); }
                if matches!(variant, "changed" | "bounded") { next.kind = VenueReportKind::Unknown; }
                report(rt, next, case == "before_write_pending", case.starts_with("before_write_"));
                if case == "before_write_wrong_account" { assert!(rt.shutdown.rejected_input()); }
                if matches!(variant, "changed" | "bounded") {
                    assert_eq!(rt.core().order(&other.logical_order_id).unwrap().state.as_str(), "UNKNOWN");
                    let reason = order_isolation::installed_dependency(rt, order);
                    assert_eq!(reason, (variant == "changed").then_some("POTENTIAL_SELF_MATCH"), "{case}");
                    if variant == "changed" { report(rt, ack.clone(), false, false); }
                }
            }
            resume.send(()).unwrap();
            if case == "before_write_batch_pending" {
                inside.recv_timeout(WAIT).unwrap();
                assert!(received.try_recv().is_err());
                assert!(!probe.contended());
                report(rt, ack.clone(), false, false);
                finish.send(()).unwrap();
                assert_eq!(parked.recv_timeout(WAIT).unwrap(), order.logical_order_id.hex());
                resume.send(()).unwrap();
            }
            if case == "inside_write" {
                inside.recv_timeout(WAIT).unwrap();
                assert!(probe.contended(), "the actual syscall must own the report gate");
                let delivery = rt.shutdown.delivery.clone();
                let applied = rt.shutdown.applied_reports();
                let (begun, registering) = mpsc::channel();
                let (sent, queued) = mpsc::channel();
                let producer = thread::spawn(move || {
                    begun.send(()).unwrap();
                    assert!(delivery.reports(vec![1, 2], |item| {
                        assert!(delivery.intact_at(applied + 2));
                        sent.send(item).is_ok()
                    }));
                });
                registering.recv_timeout(WAIT).unwrap();
                assert!(matches!(queued.recv_timeout(Duration::from_millis(40)), Err(mpsc::RecvTimeoutError::Timeout)));
                assert!(rt.shutdown.delivery.intact_at(applied));
                finish.send(()).unwrap();
                assert_eq!(queued.recv_timeout(WAIT).unwrap(), 1);
                assert_eq!(queued.recv_timeout(WAIT).unwrap(), 2);
                producer.join().unwrap();
                assert!(rt.shutdown.reports_pending());
            }
            if succeeds {
                assert_eq!(received.recv_timeout(WAIT).expect(case), "simulated-placement");
                assert_eq!(facts.recv_timeout(WAIT).unwrap().kind, TransportKind::WriterStarted);
                assert_eq!(facts.recv_timeout(WAIT).unwrap().kind, TransportKind::HandedOff);
            } else {
                assert_eq!(facts.recv_timeout(WAIT).unwrap().kind, TransportKind::ProvenNotSent, "{case}");
            }
        } else {
            assert!(rt.gateway.is_sealed(&order.logical_order_id));
        }
        rt.gateway.shutdown();
        assert!(received.try_recv().is_err(), "{case}");
        let still_held = rt.core().order(&other.logical_order_id).unwrap();
        if events.is_empty() {
            assert_eq!(still_held.reserved_cash, other.reserved_cash);
            assert_eq!(still_held.reserved_fee, other.reserved_fee);
        } else {
            let (state, qty, count) = match variant {
                "first_fill" => ("FILLED", "10", 1),
                "split" => ("FILLED", "10", 2),
                "cancel" => ("CANCELED", "0", 0),
                "partial_cancel" => ("CANCELED", "4", 1),
                "batch_pending" => ("FILLED", "10", 2),
                _ => unreachable!(),
            };
            assert_eq!(still_held.state.as_str(), state, "{case}");
            assert_eq!(still_held.filled_qty, Cash::parse(qty).unwrap());
            assert_eq!(still_held.fills.len(), count);
            assert!(!still_held.reserved_cash.is_positive());
            assert_eq!(rt.core().strategy_position(&owner, &order.instrument).unwrap().0, held);
        }
        if let Some(fill) = duplicate {
            let stored = rt.core().order_by_client_id(&fill.client_order_id).unwrap();
            assert_eq!(stored.fills.len(), 1);
            assert_eq!(stored.fills[0].source_report_digest, fill.report_digest());
        }
        assert_eq!(sim.status().int_field("attempts"), Ok(1));
    }
}

fn apply_sale_report(rt: &mut Runtime, mut report: VenueReport) {
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    report.time = logical.clone();
    rt.core_mut()
        .apply_report(&report, &logical, &mono)
        .unwrap();
}

#[test]
fn operator_partial_exit_keeps_residual_and_does_not_charge_duplicate_decisions() {
    let mut sim = Sim::opening(
        true,
        Some((Cash::parse("10").unwrap(), Cash::parse("4").unwrap())),
    );
    let owner = strategy_of(&sim.rt.config);
    let instrument = InstrumentId::new(CLAIM).unwrap();
    let account = |rt: &Runtime| account_view_for(rt, None, true, &owner, Some(&instrument));
    let close = command(1, revised("CLOSE_AND_STOP", &sim.status()));
    let pending = operator::dispatch(&mut sim.rt, &close).unwrap();
    assert_eq!(pending.bool_field("draining"), Ok(true));
    assert!(account(&sim.rt)
        .get("economic")
        .unwrap()
        .get("EXIT_REQUESTED")
        .is_none());
    sim.ack();
    await_match(&mut sim.rt);
    let view = account(&sim.rt);
    assert_eq!(view.str_field("position"), Ok("10"));
    assert_eq!(
        view.get("economic").unwrap().str_field("EXIT_REQUESTED"),
        Ok("1")
    );
    assert_eq!(sim.status().str_field("exit_phase"), Ok("READY"));
    operator::finish_if_clear(&mut sim.rt);
    assert!(!sim.rt.stopped);

    let sell = resting_claim(&sim.rt, 0, Side::Sell);
    let first = admit_exit(&mut sim.rt, &sell);
    assert_eq!(
        first.receipt.disposition,
        Disposition::Accepted,
        "{:?}",
        first.receipt
    );
    let accepted = accept_identified(&mut sim.rt, &first.receipt.order_refs[0], EXIT_CLAIM_HASH);
    assert_eq!(sim.status().str_field("exit_phase"), Ok("WAITING_ORDERS"));
    operator::finish_if_clear(&mut sim.rt);
    assert!(!sim.rt.stopped);

    let four = Qty::parse("4").unwrap();
    apply_sale_report(
        &mut sim.rt,
        VenueReport {
            kind: VenueReportKind::PartiallyFilled,
            qty: four,
            native_trade_id: Some("sim-fill".into()),
            gross_quote: Some(Cash::parse("2").unwrap()),
            ..accepted.clone()
        },
    );
    assert_eq!(account(&sim.rt).str_field("position"), Ok("6"));
    assert_eq!(account(&sim.rt).str_field("base_free"), Ok("0"));
    apply_sale_report(
        &mut sim.rt,
        VenueReport {
            kind: VenueReportKind::Unknown,
            ..accepted.clone()
        },
    );
    let unknown = sim.status();
    assert_eq!(unknown.int_field("unknown_count"), Ok(1));
    assert_eq!(unknown.str_field("exit_phase"), Ok("WAITING_ORDERS"));
    let another = resting_claim(&sim.rt, 1, Side::Sell);
    assert_eq!(
        admit_exit(&mut sim.rt, &another).receipt.disposition,
        Disposition::Rejected {
            code: "RISK_RESTRICTED".into()
        }
    );
    assert_eq!(sim.status().int_field("attempts"), Ok(1));
    operator::finish_if_clear(&mut sim.rt);
    assert!(!sim.rt.stopped);

    apply_sale_report(
        &mut sim.rt,
        VenueReport {
            kind: VenueReportKind::Canceled,
            qty: four,
            ..accepted
        },
    );
    flush_core_events(&mut sim.rt);
    sim.ack();
    // Restore protection with independently specified totals after the remaining six are released.
    observe(&mut sim.rt, "10002", Cash::parse("6").unwrap());
    await_match(&mut sim.rt);
    let residual = sim.status();
    assert_eq!(residual.str_field("orders_state"), Ok("CLEAR"));
    assert_eq!(residual.str_field("economic_state"), Ok("PENDING"));
    assert_eq!(account(&sim.rt).str_field("base_free"), Ok("6"));
    operator::finish_if_clear(&mut sim.rt);
    assert!(!sim.rt.stopped && !sim.rt.gateway.is_stopped());

    // A replay after the interval must reach Core deduplication without consuming the last attempt.
    let until = Instant::now() + Duration::from_secs(5);
    while sim.status().str_field("exit_phase") == Ok("WAITING_INTERVAL") {
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(sim.status().str_field("exit_phase"), Ok("READY"));
    let seq = sim.rt.core().seq();
    let repeat = admit_exit(&mut sim.rt, &sell);
    assert_eq!(repeat.receipt.disposition, Disposition::Duplicate);
    assert!(!repeat.installed && !repeat.should_submit);
    assert_eq!(sim.rt.core().seq(), seq);
    assert_eq!(sim.status().int_field("attempts"), Ok(1));

    let mut same_origin = sell;
    same_origin.predecessor_revision = 1;
    same_origin.decision_key.predecessor_revision = 1;
    let repeated_trigger = admit_exit(&mut sim.rt, &same_origin);
    assert!(repeated_trigger.is_duplicate() && !repeated_trigger.should_submit);
    assert_eq!(sim.status().int_field("attempts"), Ok(1));
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
}

fn binance_limit(
    rt: &Runtime,
    slot: u32,
    side: Side,
    qty: &str,
    reduce_only: bool,
) -> DecisionProposal {
    let mut p = proposal_for_lane(&rt.config, slot, "100", qty);
    p.trigger_key.mode = rt.config.mode;
    p.decision_key.trigger_digest = p.trigger_key.digest();
    p.actions = vec![Action::PlaceNative {
        venue: VenueId::new(&rt.config.venue_name).unwrap(),
        instrument: InstrumentId::new(&rt.config.instrument).unwrap(),
        product: rt.config.product,
        side,
        price: Price::parse("100").unwrap(),
        qty: Qty::parse(qty).unwrap(),
        total_pusd: None,
        reduce_only,
        native_order: NativeOrder {
            order_type: "LIMIT".into(),
            time_in_force: Some("GTC".into()),
            ..Default::default()
        },
    }];
    p
}

#[test]
fn operator_handoff_cancels_only_pinned_venue_exit_and_reconciles_residual() {
    for enabled in [false, true] {
        let mut sim = Sim::fixture(
            true,
            Some((Cash::parse("10").unwrap(), Cash::parse("4").unwrap())),
            true,
        );
        let risk = sim.rt.config.execution_risk.take().unwrap();
        let policy = risk
            .get("manual_exit")
            .unwrap()
            .clone()
            .set("handoff_protection", Json::Bool(enabled));
        sim.rt.config.execution_risk = Some(risk.set("manual_exit", policy));
        await_match(&mut sim.rt);
        let sell = resting_claim(&sim.rt, 0, Side::Sell);
        let first = admit_exit(&mut sim.rt, &sell);
        assert_eq!(first.receipt.disposition, Disposition::Accepted);
        let accepted = accept_identified(&mut sim.rt, &first.receipt.order_refs[0], EXIT_CLAIM_HASH);
        flush_core_events(&mut sim.rt);
        sim.ack();
        let close = command(1, revised("CLOSE_AND_STOP", &sim.status()));
        operator::dispatch(&mut sim.rt, &close).unwrap();
        operator::finish_if_clear(&mut sim.rt);
        assert!(sim.rt.operator_cancel.is_none());
        sim.ack();
        operator::finish_if_clear(&mut sim.rt);
        assert_eq!(sim.rt.operator_cancel.is_some(), enabled);
        if !enabled {
            assert_eq!(sim.status().str_field("exit_phase"), Ok("WAITING_ORDERS"));
            continue;
        }
        sim.ack();
        assert_eq!(
            sim.cancels.recv_timeout(Duration::from_secs(5)).unwrap(),
            EXIT_CLAIM_HASH
        );
        let qty = Qty::parse("4").unwrap();
        apply_sale_report(
            &mut sim.rt,
            VenueReport {
                kind: VenueReportKind::PartiallyFilled,
                qty,
                native_trade_id: Some("race".into()),
                gross_quote: Some(Cash::parse("2").unwrap()),
                ..accepted.clone()
            },
        );
        assert_eq!(
            sim.status().str_field("exit_phase"),
            Ok("WAITING_PROTECTION_TERMINAL")
        );
        operator::finish_if_clear(&mut sim.rt);
        assert!(sim.rt.operator_cancel.is_none());
        apply_sale_report(
            &mut sim.rt,
            VenueReport {
                kind: VenueReportKind::Canceled,
                qty,
                ..accepted
            },
        );
        flush_core_events(&mut sim.rt);
        sim.ack();
        assert_eq!(sim.status().str_field("exit_phase"), Ok("RECONCILING"));
        observe(&mut sim.rt, "10002", Cash::parse("6").unwrap());
        await_match(&mut sim.rt);
        assert_eq!(sim.status().str_field("exit_phase"), Ok("READY"));
        let mut next = resting_claim(&sim.rt, 1, Side::Sell);
        next.predecessor_revision = 1;
        next.decision_key.predecessor_revision = 1;
        if let Action::PlaceNative { qty, .. } = &mut next.actions[0] {
            *qty = Qty::parse("6").unwrap();
        }
        let res = admit_exit(&mut sim.rt, &next);
        assert_eq!(res.receipt.disposition, Disposition::Accepted);
        accept_identified(&mut sim.rt, &res.receipt.order_refs[0], "local-exit");
        flush_core_events(&mut sim.rt);
        sim.ack();
        operator::finish_if_clear(&mut sim.rt);
        assert!(sim.rt.operator_cancel.is_none());
        assert_eq!(sim.status().str_field("exit_phase"), Ok("WAITING_ORDERS"));
    }
}

#[test]
fn operator_handoff_spot_trigger_and_unconfirmed_cancel_keep_inventory_locked() {
    let mut sim = Sim::product_fixture(
        Product::Spot,
        true,
        Some((Cash::parse("1").unwrap(), Cash::parse("100").unwrap())),
        true,
    );
    let risk = sim.rt.config.execution_risk.take().unwrap();
    let policy = risk
        .get("manual_exit")
        .unwrap()
        .clone()
        .set("handoff_protection", Json::Bool(true));
    sim.rt.config.execution_risk = Some(risk.set("manual_exit", policy));
    await_match(&mut sim.rt);
    let mut order = binance_limit(&sim.rt, 0, Side::Sell, "1", false);
    if let Action::PlaceNative { native_order, .. } = &mut order.actions[0] {
        native_order.order_type = "STOP_LOSS_LIMIT".into();
        native_order.trigger_price = Some(Price::parse("101").unwrap());
    }
    let admission = admit_exit(&mut sim.rt, &order);
    assert_eq!(admission.receipt.disposition, Disposition::Accepted);
    let accepted = accept_order(&mut sim.rt, &admission.receipt.order_refs[0]);
    flush_core_events(&mut sim.rt);
    sim.ack();
    let close = command(1, revised("CLOSE_AND_STOP", &sim.status()));
    operator::dispatch(&mut sim.rt, &close).unwrap();
    sim.ack();
    operator::finish_if_clear(&mut sim.rt);
    assert!(sim.rt.operator_cancel.is_some());
    sim.ack();
    assert_eq!(
        sim.cancels.recv_timeout(Duration::from_secs(5)).unwrap(),
        accepted.venue_order_id
    );
    apply_sale_report(
        &mut sim.rt,
        VenueReport {
            kind: VenueReportKind::Unknown,
            ..accepted
        },
    );
    assert_eq!(sim.status().int_field("unknown_count"), Ok(1));
    operator::finish_if_clear(&mut sim.rt);
    assert!(sim.rt.operator_cancel.is_none());
    assert_ne!(sim.status().str_field("exit_phase"), Ok("READY"));
}

#[test]
fn operator_perpetual_handoff_checks_signed_inventory_and_unknown_before_dispatch() {
    for interrupted in [true, false] {
        let mut sim = Sim::product_fixture(Product::Perpetual, true, None, true);
        let risk = sim.rt.config.execution_risk.take().unwrap();
        let policy = risk
            .get("manual_exit")
            .unwrap()
            .clone()
            .set("handoff_protection", Json::Bool(true));
        sim.rt.config.execution_risk = Some(risk.set("manual_exit", policy));
        await_match(&mut sim.rt);
        let entry = binance_limit(&sim.rt, 0, Side::Sell, "1", false);
        let first = admit_exit(&mut sim.rt, &entry);
        binance_fill(&mut sim, &first.submission_refs()[0], "short");
        observe(&mut sim.rt, "10000", Cash::parse("-1").unwrap());
        await_match(&mut sim.rt);
        let mut stop = binance_limit(&sim.rt, 1, Side::Buy, "1", true);
        if let Action::PlaceNative { native_order, .. } = &mut stop.actions[0] {
            native_order.order_type = "STOP".into();
            native_order.trigger_price = Some(Price::parse("99").unwrap());
        }
        let second = admit_exit(&mut sim.rt, &stop);
        assert_eq!(second.receipt.disposition, Disposition::Accepted);
        let accepted = accept_identified(&mut sim.rt, &second.submission_refs()[0], "algo:218");
        flush_core_events(&mut sim.rt);
        sim.ack();
        let close = command(1, revised("CLOSE_AND_STOP", &sim.status()));
        operator::dispatch(&mut sim.rt, &close).unwrap();
        sim.ack();
        operator::finish_if_clear(&mut sim.rt);
        assert!(sim.rt.operator_cancel.is_none());
        let mut snapshot = Snapshot::default();
        snapshot
            .balance(
                &sim.rt.config.quote,
                Cash::parse("10000").unwrap(),
                Cash::ZERO,
            )
            .unwrap();
        snapshot.positions.insert(
            (sim.rt.config.instrument.clone(), "BOTH".into()),
            Cash::parse("-1").unwrap(),
        );
        snapshot.orders.insert((
            sim.rt.config.instrument.clone(),
            accepted.venue_order_id.clone(),
        ));
        snapshot.mark = Some(Cash::parse("100").unwrap());
        snapshot.margin = Some(Cash::parse("10").unwrap());
        protection::init(&mut sim.rt, Some(Box::new(move |_| Ok(snapshot.clone())))).unwrap();
        await_match(&mut sim.rt);
        operator::finish_if_clear(&mut sim.rt);
        assert!(sim.rt.operator_cancel.is_some());
        if interrupted {
            apply_sale_report(
                &mut sim.rt,
                VenueReport {
                    kind: VenueReportKind::Unknown,
                    ..accepted
                },
            );
        }
        sim.ack();
        if interrupted {
            assert_eq!(sim.rt.gateway.attempted_count(), 0);
            assert_eq!(sim.status().int_field("unknown_count"), Ok(1));
        } else {
            assert_eq!(
                sim.cancels.recv_timeout(Duration::from_secs(5)).unwrap(),
                "algo:218"
            );
        }
        assert_ne!(sim.status().str_field("exit_phase"), Ok("READY"));
    }
}

#[test]
fn operator_binance_scopes_and_cancels_only_the_selected_resting_order() {
    for product in [Product::Spot, Product::Perpetual] {
        let inventory = (product == Product::Spot)
            .then(|| (Cash::parse("1").unwrap(), Cash::parse("100").unwrap()));
        let mut sim = Sim::product_fixture(product, false, inventory, false);
        let rt = &mut sim.rt;
        let before = rt.config.clone();
        rt.config.venue_name = "foreign".into();
        assert!(operator::dispatch(rt, &command(0, request("STATUS"))).is_err());
        rt.config = before;
        if product == Product::Spot {
            // One unit is already held. At 100 per unit, buying two exceeds
            // the position cap of 200 while a single unit reaches it exactly.
            let oversized = binance_limit(rt, 9, Side::Buy, "2", false);
            assert_eq!(
                admit_exit(rt, &oversized).receipt.disposition,
                Disposition::Rejected {
                    code: "POSITION_LIMIT".into()
                }
            );
        }
        let order = binance_limit(rt, 0, Side::Buy, "1", false);
        let admission = admit_exit(rt, &order);
        assert_eq!(admission.receipt.disposition, Disposition::Accepted);
        let report = accept_order(rt, &admission.submission_refs()[0]);
        flush_core_events(rt);
        sim.ack();
        let status = sim.status();
        assert_eq!(status.str_field("product"), Ok(product.as_str()));
        let row = &status.get("orders").unwrap().as_array().unwrap()[0];
        assert_eq!(row.bool_field("cancelable"), Ok(true));
        assert_eq!(row.str_field("time_in_force"), Ok("GTC"));
        let cancel = command(
            2,
            revised("CANCEL", &status)
                .set("order", row.get("id").unwrap().clone())
                .set("order_revision", row.get("revision").unwrap().clone()),
        );
        let before = sim.rt.core().ledger().to_state_json();
        operator::dispatch(&mut sim.rt, &cancel).unwrap();
        assert_eq!(sim.rt.gateway.attempted_count(), 0);
        sim.ack();
        assert_eq!(
            sim.cancels.recv_timeout(Duration::from_secs(3)).unwrap(),
            report.venue_order_id
        );
        assert_eq!(
            operator::dispatch(&mut sim.rt, &cancel)
                .unwrap()
                .bool_field("replayed"),
            Ok(true)
        );
        assert_eq!(sim.rt.core().ledger().to_state_json(), before);
        assert_eq!(sim.status().str_field("orders_state"), Ok("PENDING"));
    }
}

fn binance_fill(sim: &mut Sim, order: &ApprovedOrderRef, trade: &str) -> Vec<DomainEvent> {
    let report = accept_order(&mut sim.rt, order);
    apply_sale_report(
        &mut sim.rt,
        VenueReport {
            kind: VenueReportKind::Filled,
            qty: Qty::parse("1").unwrap(),
            native_trade_id: Some(trade.into()),
            gross_quote: order
                .mode
                .requires_native_consideration(order.product)
                .then(|| Cash::parse("100").unwrap()),
            ..report
        },
    );
    flush_core_events(&mut sim.rt);
    sim.ack_events()
}

#[test]
fn supplemental_watch_keeps_retirements_and_only_collects_prediction_order_ids() {
    let retired = BTreeSet::from(["old-instrument".to_string()]);
    let mut prediction = Sim::new(false);
    resting_order(&mut prediction);
    let pm = crate::account_watch::watch_input(prediction.rt.core(), retired.clone());
    assert_eq!(pm.retired, retired);
    assert!(pm.managed_pm.contains(&(CLAIM.to_string(), "sim-gtc".to_string())));
    for product in [Product::Spot, Product::Perpetual] {
        let mut sim = Sim::product_fixture(product, true, None, true);
        await_match(&mut sim.rt);
        let proposal = binance_limit(&sim.rt, 0, Side::Buy, "1", false);
        let admission = admit_exit(&mut sim.rt, &proposal);
        binance_fill(&mut sim, &admission.submission_refs()[0], "entry");
        let view = crate::account_watch::watch_input(sim.rt.core(), retired.clone());
        assert_eq!(view.retired, retired);
        assert!(view.fills.is_empty() && view.managed_pm.is_empty());
        assert_eq!(sim.rt.core().orders().count(), 1);
        assert_eq!(sim.status().get("positions").unwrap().as_array().unwrap()[0]
            .str_field("quantity"), Ok("1"));
    }
}

#[test]
fn operator_binance_spot_and_one_way_perp_require_a_matched_bounded_reduction() {
    for (product, opening, closing, holding) in [
        (Product::Spot, Side::Buy, Side::Sell, "1"),
        (Product::Perpetual, Side::Buy, Side::Sell, "1"),
        (Product::Perpetual, Side::Sell, Side::Buy, "-1"),
    ] {
        let perp = product == Product::Perpetual;
        let mut sim = Sim::product_fixture(product, true, None, true);
        await_match(&mut sim.rt);
        let opening_order = binance_limit(&sim.rt, 0, opening, "1", false);
        let admission = admit_exit(&mut sim.rt, &opening_order);
        assert_eq!(admission.receipt.disposition, Disposition::Accepted);
        let mut fills = binance_fill(&mut sim, &admission.submission_refs()[0], "entry");
        let status = sim.status();
        let position = &status.get("positions").unwrap().as_array().unwrap()[0];
        assert_eq!(position.str_field("quantity"), Ok(holding));
        let reduce = command(1, revised("REDUCE_ONLY", &status));
        operator::dispatch(&mut sim.rt, &reduce).unwrap();
        sim.ack();
        let increase = binance_limit(&sim.rt, 1, opening, "1", false);
        assert!(sim
            .rt
            .protection
            .deny(sim.rt.core(), &increase, &sim.rt.authority.now()));
        let mut wrong = sim.rt.config.clone();
        wrong.instrument = "ETHUSDT".into();
        assert!(operator::restore(&wrong, sim.rt.core()).is_err());
        let close = command(2, revised("CLOSE_AND_STOP", &sim.status()));
        operator::dispatch(&mut sim.rt, &close).unwrap();
        sim.ack();
        assert_eq!(sim.status().str_field("exit_phase"), Ok("RECONCILING"));
        observe(
            &mut sim.rt,
            if perp { "10000" } else { "9900" },
            Cash::parse(holding).unwrap(),
        );
        await_match(&mut sim.rt);
        assert_eq!(sim.status().str_field("exit_phase"), Ok("READY"));
        for (slot, side, amount, reduce_only) in [
            (2, opening, "1", perp),
            (3, closing, "2", perp),
            (4, closing, "1", !perp),
        ] {
            let invalid = binance_limit(&sim.rt, slot, side, amount, reduce_only);
            assert_eq!(
                admit_exit(&mut sim.rt, &invalid).receipt.disposition,
                Disposition::Rejected {
                    code: "RISK_RESTRICTED".into()
                }
            );
        }
        assert_eq!(sim.status().int_field("attempts"), Ok(0));
        let terms = |side: Side, qty: &str| {
            let mut row = Json::object().set("venue", Json::str("binance"))
                .set("instrument", Json::str("BTCUSDT")).set("product", Json::str(product.as_str()))
                .set("order_type", Json::str("LIMIT")).set("time_in_force", Json::str("GTC"))
                .set("price", Json::str("100")).set("quantity_kind", Json::str("BASE"))
                .set("quantity", Json::str(qty)).set("side", Json::str(side.as_str()));
            if perp { row = row.set("reduce_only", Json::Bool(true)); }
            Json::object().set("order", row)
        };
        let owner = strategy_of(&sim.rt.config);
        let close_terms = terms(closing, "1");
        let core = sim.rt.core();
        assert!(core.personal_reduction_available(&owner, &close_terms, None).unwrap());
        assert!(!core.personal_reduction_available(&owner, &terms(opening, "1"), None).unwrap());
        assert!(!core.personal_reduction_available(&owner, &terms(closing, "1.00000001"), None).unwrap());
        let exit = binance_limit(&sim.rt, 5, closing, "1", perp);
        let admitted = admit_exit(&mut sim.rt, &exit);
        assert_eq!(
            admitted.receipt.disposition,
            Disposition::Accepted,
            "{:?}",
            admitted.receipt
        );
        let order = &admitted.submission_refs()[0];
        assert_eq!(order.perp_options.reduce_only, perp);
        assert_eq!(order.side, closing);
        let installed = sim.rt.core().order(&order.logical_order_id).unwrap();
        assert!(sim.rt.core().personal_reduction_available(&owner, &close_terms, Some(installed)).unwrap());
        assert!(!sim.rt.core().personal_reduction_available(&owner, &close_terms, None).unwrap());
        assert!(operator::defer_exit(
            &mut sim.rt,
            order,
            &None,
            admitted.receipt.accepted_cursor
        ));
        flush_core_events(&mut sim.rt);
        assert_eq!(sim.rt.gateway.attempted_count(), 0);
        sim.ack();
        assert_eq!(
            sim.cancels.recv_timeout(Duration::from_secs(3)).unwrap(),
            "simulated-placement"
        );
        assert_eq!(sim.status().int_field("attempts"), Ok(1));
        fills.extend(binance_fill(&mut sim, order, "exit"));
        if perp {
            let project = |events: &[DomainEvent]| crate::history::test_order_movements(sim.rt.core(), events, owner.as_str());
            let page = project(&fills).unwrap();
            assert_eq!(page.str_field("product"), Ok("PERP"));
            let rows = page.get("perpetual").unwrap();
            let margin = Cash::parse(rows.str_field("margin_added").unwrap()).unwrap();
            assert!(margin.is_positive());
            assert_eq!(rows.str_field("margin_added"), rows.str_field("margin_released"));
            assert_eq!(rows.str_field("realized_pnl"), Ok("0"));
            assert_eq!(page.get("remaining_lots"), Some(&Json::array(vec![])));
            assert!(page.get("origin_inventory").is_none());
            fills.retain(|e| e.event_type != myrmeon_core::event::DomainEventType::FillApplied);
            assert!(project(&fills).is_err());
        }
        operator::finish_if_clear(&mut sim.rt);
        assert!(!sim.rt.stopped);
        observe(&mut sim.rt, "10000", Cash::ZERO);
        await_match(&mut sim.rt);
        operator::finish_if_clear(&mut sim.rt);
        assert!(sim.rt.stopped && sim.rt.gateway.is_stopped());
        assert_eq!(sim.status().int_field("position_count"), Ok(0));
    }
}

#[test]
fn operator_binance_revocation_between_admission_and_ack_seals_the_exit() {
    let inventory = Some((Cash::parse("1").unwrap(), Cash::parse("100").unwrap()));
    let mut sim = Sim::product_fixture(Product::Spot, true, inventory, true);
    await_match(&mut sim.rt);
    let close = command(1, revised("CLOSE_AND_STOP", &sim.status()));
    operator::dispatch(&mut sim.rt, &close).unwrap();
    sim.ack();
    let exit = binance_limit(&sim.rt, 0, Side::Sell, "1", false);
    let admitted = admit_exit(&mut sim.rt, &exit);
    let order = &admitted.submission_refs()[0];
    assert!(order.deadline_mono_ns < sim.rt.protection.observation_expiry().unwrap());
    assert!(operator::defer_exit(
        &mut sim.rt,
        order,
        &None,
        admitted.receipt.accepted_cursor
    ));
    flush_core_events(&mut sim.rt);
    sim.rt.send_control = "AWAITING_SEND_GRANT";
    sim.ack();
    assert!(sim.rt.gateway.is_sealed(&order.logical_order_id));
    assert!(sim.rt.core().active_orders().next().is_none());
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
    assert_eq!(sim.status().str_field("economic_state"), Ok("PENDING"));
    sim.rt.send_control = "AUTHORIZED";
    operator::release_confirmed(&mut sim.rt);
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
    assert_eq!(sim.status().int_field("attempts"), Ok(1));
}
#[test]
fn w3_cancel_partial_then_fill_in_flight() {
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    let proposal = binance_limit(&sim.rt, 0, Side::Buy, "1", false);
    let admission = admit_exit(&mut sim.rt, &proposal);
    let order = admission.submission_refs()[0].clone();
    let report = accept_order(&mut sim.rt, &order);
    let fill = |kind, qty, gross, id: &str| VenueReport {
        kind,
        qty: Qty::parse(qty).unwrap(),
        gross_quote: order
            .mode
            .requires_native_consideration(order.product)
            .then(|| Cash::parse(gross).unwrap()),
        native_trade_id: Some(id.into()),
        ..report.clone()
    };
    apply_sale_report(
        &mut sim.rt,
        fill(VenueReportKind::PartiallyFilled, "0.4", "40", "partial"),
    );
    flush_core_events(&mut sim.rt);
    sim.ack();
    let status = sim.status();
    let row = &status.get("orders").unwrap().as_array().unwrap()[0];
    let cancel = command(
        2,
        revised("CANCEL", &status)
            .set("order", row.get("id").unwrap().clone())
            .set("order_revision", row.get("revision").unwrap().clone()),
    );
    let held = sim.rt.core().ledger().to_state_json();
    operator::dispatch(&mut sim.rt, &cancel).unwrap();
    operator::release_confirmed(&mut sim.rt);
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
    sim.ack();
    assert_eq!(
        sim.cancels.recv_timeout(Duration::from_secs(3)).unwrap(),
        report.venue_order_id
    );
    assert_eq!(sim.rt.core().ledger().to_state_json(), held);
    assert_eq!(sim.status().str_field("orders_state"), Ok("PENDING"));
    let last = fill(VenueReportKind::Filled, "0.6", "60", "last");
    apply_sale_report(&mut sim.rt, last.clone());
    let settled = sim.rt.core().ledger().to_state_json();
    assert_ne!(settled, held);
    apply_sale_report(&mut sim.rt, last);
    assert_eq!(sim.rt.core().ledger().to_state_json(), settled);
    let entry = sim.rt.core().order(&order.logical_order_id).unwrap();
    assert_eq!(entry.filled_qty, Cash::parse("1").unwrap());
    assert_eq!(entry.state.as_str(), "FILLED");
    assert!(operator::dispatch(&mut sim.rt, &cancel)
        .unwrap()
        .bool_field("replayed")
        .unwrap());
    sim.rt.gateway.shutdown();
    assert!(sim.cancels.try_recv().is_err());
}

#[test]
fn w3_cancel_journal_session_lost_keeps_reserve_and_blocks_dispatch() {
    let mut sim = Sim::new(false);
    let cancel = command(1, resting_order(&mut sim));
    let held = sim.rt.core().ledger().to_state_json();
    let durable = sim.rt.journal.durable_prefix();
    operator::dispatch(&mut sim.rt, &cancel).unwrap();
    assert!(matches!(sim.wire.try_recv(), Ok(JournalWire::Append(_))));
    handle_journal_session_lost(&mut sim.rt);
    operator::release_confirmed(&mut sim.rt);
    sim.rt.gateway.shutdown();
    assert!(sim.rt.journal_blocked);
    assert_eq!(sim.rt.journal.durable_prefix(), durable);
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
    assert!(sim.cancels.try_recv().is_err());
    assert!(sim.rt.operator_cancel.is_some());
    assert_eq!(sim.rt.core().ledger().to_state_json(), held);
}
#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn w3_personal_placement_and_bound_cancel() {
    let mut sim = Sim::fixture(false, None, true);
    let rt = &mut sim.rt;
    rt.config.allocations[0].0 = "desk-tickets".into();
    rt.config.execution_authorizations.clear();
    rt.config.execution_risk = Some(
        Json::object()
            .set("manual_operator", Json::str("private-operator"))
            .set("account_watch", Json::Bool(true)),
    );
    rt.config.recovery = Some(Json::object());
    rt.config.capital_fixture = Some((Digest::of(b"w3"), sim._scratch.0.clone()));
    rt.config.opening_book = rt.config.desktop_opening();
    let (domains, mut lanes, _) = install_lanes(std::slice::from_ref(&rt.config)).unwrap();
    rt.domains = domains;
    rt.risk_domain = lanes.pop().unwrap();
    assert!(rt.config.has_manual_book());
    assert!(operator::restore(&rt.config, rt.core()).unwrap().is_none());
    rt.gateway.authorize_strategy("desk-tickets");
    rt.capital_owner = Some(capital::Owner::new(String::new(), mpsc::channel().0, true, None, None, None));
    observe(rt, "10000", Cash::ZERO);
    await_match(rt);
    assert!(capital::personal_ready(rt));
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let id = "w3-request";
    let r=Json::parse(r#"{"schema":"myrmeon-order-request/2","request_id":"w3-request","account_scope":"synthetic","book":"personal","origin":"PERSONAL","authorization_generation":1,"policy_version":1,"wait_policy":"UNTIL_DEADLINE","order":{"venue":"polymarket","product":"PREDICTION_CLAIM","instrument":"synthetic-outcome","side":"BUY","order_type":"GTC","quantity_kind":"SHARES","quantity":"10","price":"0.5","fee_upper_bps":1000}}"#).unwrap().set("deadline_ns",Json::str((logical.ticks_ns+30_000_000_000).to_string()));
    let c = Json::object()
        .set("request_id", Json::str(id))
        .set("terms_sha256", Json::str(Digest::of_json(&r).hex()));
    rt.core_mut()
        .submit_personal_request(&r, &c, &logical, &mono)
        .unwrap();
    let owner = strategy_of(&rt.config);
    let order = rt
        .core_mut()
        .admit_personal_request(
            id,
            &owner,
            1,
            Price::parse("0.5").unwrap(),
            &BTreeMap::new(),
            &logical,
            &mono,
        )
        .unwrap()
        .unwrap();
    personal_gateway::enqueue(rt, id, order.clone(), None).unwrap();
    flush_core_events(rt);
    personal_gateway::release_confirmed(rt);
    assert_eq!(rt.gateway.attempted_count(), 0);
    sim.ack();
    assert_eq!(
        sim.cancels.recv_timeout(Duration::from_secs(3)).unwrap(),
        "simulated-placement"
    );
    let rt = &mut sim.rt;
    assert_eq!(
        personal_gateway::status(rt, id).unwrap().str_field("state"),
        Ok("UNKNOWN")
    );
    assert!(personal_gateway::enqueue(rt, id, order.clone(), None).is_err());
    let accepted = accept_order(rt, &order);
    apply_sale_report(
        rt,
        VenueReport {
            kind: VenueReportKind::PartiallyFilled,
            qty: Qty::parse("4").unwrap(),
            native_trade_id: Some("w3-part".into()),
            gross_quote: Some(Cash::parse("2").unwrap()),
            ..accepted.clone()
        },
    );
    flush_core_events(rt);
    sim.ack();
    let rt = &mut sim.rt;
    let status = personal_gateway::status(rt, id).unwrap();
    assert_eq!(status.str_field("state"), Ok("PARTIALLY_FILLED"));
    let row = &status.get("orders").unwrap().as_array().unwrap()[0];
    let req = Json::object()
        .set("operation", Json::str("CANCEL"))
        .set("request_id", Json::str(id))
        .set("order", row.get("id").unwrap().clone())
        .set("order_revision", row.get("revision").unwrap().clone());
    assert!(personal_gateway::cancel(
        rt,
        &command(1, req.clone().set("order", Json::str(Digest::ZERO.hex())))
    )
    .is_err());
    let cmd = command(2, req);
    let held = rt.core().ledger().to_state_json();
    let pending = personal_gateway::cancel(rt, &cmd).unwrap();
    let original = &pending.get("orders").unwrap().as_array().unwrap()[0];
    assert_eq!(original.str_field("state"), Ok("PARTIALLY_FILLED"));
    assert_eq!(original.str_field("cancel_state"), Ok("PENDING"));
    assert_eq!(original.bool_field("cancelable"), Ok(false));
    assert_eq!(original.str_field("liability"), Ok("PARTIAL_AND_RESERVED"));
    assert_eq!(original.get("reserved_cash"), row.get("reserved_cash"));
    assert!(Cash::parse(original.str_field("reserved_cash").unwrap()).unwrap().is_positive());
    assert!(sim.cancels.try_recv().is_err());
    // Account uncertainty must not stop an already bound cancellation.
    sim.rt.gateway.set_capital_risk_blocked(true);
    sim.ack();
    assert_eq!(
        sim.cancels.recv_timeout(Duration::from_secs(3)).unwrap(),
        "sim-gtc"
    );
    let rt = &mut sim.rt;
    assert_eq!(held, rt.core().ledger().to_state_json());
    let last = VenueReport {
        kind: VenueReportKind::Filled,
        qty: Qty::parse("6").unwrap(),
        native_trade_id: Some("w3-last".into()),
        gross_quote: Some(Cash::parse("3").unwrap()),
        ..accepted
    };
    apply_sale_report(rt, last.clone());
    let final_ledger = rt.core().ledger().to_state_json();
    apply_sale_report(rt, last);
    assert_eq!(final_ledger, rt.core().ledger().to_state_json());
    assert_eq!(
        personal_gateway::status(rt, id).unwrap().str_field("state"),
        Ok("FILLED")
    );
    let finished = personal_gateway::status(rt, id).unwrap();
    let final_row = &finished.get("orders").unwrap().as_array().unwrap()[0];
    assert_eq!(final_row.str_field("liability"), Ok("NONE"));
    assert_eq!(final_row.str_field("reserved_cash"), Ok("0"));
    assert_eq!(final_row.str_field("filled"), Ok("10"));
    assert_eq!(final_row.bool_field("cancelable"), Ok(false));
    assert_eq!(
        personal_gateway::cancel(rt, &cmd)
            .unwrap()
            .bool_field("replayed"),
        Ok(true)
    );
    rt.gateway.shutdown();
    assert!(sim.cancels.try_recv().is_err());
}

/// A sale first admitted after the gap cannot be its cause. The direct
/// Core admission here deliberately bypasses the Gateway to exercise replay
/// against an unrelated, real local booking of exactly the missing amount.
#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn b1_later_own_sale_and_top_up_never_resolve_the_original_gap() {
    let inventory = Some((Cash::parse("6").unwrap(), Cash::parse("6").unwrap()));
    let mut sim = Sim::fixture(false, inventory, true);
    sim.rt.config.allocations[0].0 = "desk-tickets".into();
    if let Some(row) = sim.rt.config.inventory.get_mut(0) {
        row.0 = "desk-tickets".into();
    }
    sim.rt.config.execution_authorizations.clear();
    sim.rt.config.execution_risk = Some(
        Json::object()
            .set("manual_operator", Json::str("private-operator"))
            .set("account_watch", Json::Bool(true))
            .set("refresh_ms", Json::int(5000))
            .set("valid_ms", Json::int(20000)),
    );
    sim.rt.config.recovery = Some(Json::object());
    sim.rt.config.capital_fixture = Some((Digest::of(b"b1-resolve"), sim._scratch.0.clone()));
    sim.rt.config.opening_book = sim.rt.config.desktop_opening();
    let (domains, mut lanes, _) = install_lanes(std::slice::from_ref(&sim.rt.config)).unwrap();
    sim.rt.domains = domains;
    sim.rt.risk_domain = lanes.pop().unwrap();
    assert!(sim.rt.config.has_manual_book());
    sim.rt.gateway.authorize_strategy("desk-tickets");
    let scope = format!(
        "account-inventory/{}/{}",
        sim.rt.config.risk_domain, sim.rt.config.base
    );

    // First clean sample: mismatch 6 vs 4 → pending only, no durable record.
    observe_with_cut(&mut sim.rt, "10000", Cash::parse("4").unwrap());
    protection::tick(&mut sim.rt);
    pump_watch(&mut sim.rt, 400);
    assert!(sim.rt.core().risk_record(&scope).is_none());
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")),
        Some("ACCOUNT_INVENTORY_RECHECK")
    );
    // Second independent clean observation (later read time, same asset
    // version) confirms and journals ACTIVE through the existing risk stream.
    pump_watch(&mut sim.rt, 5_400);
    let active = sim.rt.core().risk_record(&scope).expect("ACTIVE risk record");
    assert_eq!(
        active.get("value").unwrap().str_field("state"),
        Ok("ACTIVE")
    );
    sim.ack();
    pump_watch(&mut sim.rt, 250);
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")),
        Some("ACCOUNT_INVENTORY_GAP")
    );
    // Recharge / top-up alone never removes the confirmed gap.
    observe_with_cut(&mut sim.rt, "10000", Cash::parse("6").unwrap());
    pump_watch(&mut sim.rt, 450);
    assert_eq!(
        sim.rt.core()
            .risk_record(&scope)
            .unwrap()
            .get("value")
            .unwrap()
            .str_field("state"),
        Ok("ACTIVE")
    );

    // A subsequent sale reduces ownership 6 → 4, after the original cutoff.
    let ticket = manual_fixture_order(&mut sim.rt, 1, CLAIM, Side::Sell, "6");
    let report = accept_order(&mut sim.rt, &ticket);
    let fill = VenueReport {
        kind: VenueReportKind::PartiallyFilled,
        qty: Qty::parse("2").unwrap(),
        gross_quote: Some(Cash::parse("1").unwrap()),
        native_trade_id: Some(
            "137:0x00000000000000000000000000000000000000000000000000000000000000bb:0".into(),
        ),
        ..report.clone()
    };
    apply_sale_report(&mut sim.rt, fill);
    flush_core_events(&mut sim.rt);
    sim.ack();
    pump_watch(&mut sim.rt, 450);
    let companion = scope.replacen("account-inventory/", "account-inventory-resolved/", 1);
    assert!(sim.rt.core().risk_record(&companion).is_none());
    assert_eq!(sim.rt.core().risk_record(&scope).unwrap()
        .get("value").unwrap().str_field("state"), Ok("ACTIVE"));
    // Reinitialize the guard from Core. A balance matching the smaller
    // holding does not resolve the first case either.
    observe_with_cut(&mut sim.rt, "10000", Cash::parse("4").unwrap());
    pump_watch(&mut sim.rt, 450);
    for side in ["SELL", "BUY"] {
        assert_eq!(
            protection::inventory_terms_deny(&sim.rt, &inventory_terms(side)),
            Some("ACCOUNT_INVENTORY_GAP")
        );
    }
    assert!(sim.rt.core().risk_record(&companion).is_none());
    sim.rt.gateway.shutdown();
}

/// An own sell that was already resting when the shortage was first observed
/// can explain it once its delayed fill is booked under a finalized receipt
/// from the original cut. That resolution is automatic (no operator command)
/// but still requires the durable Journal ACK, an explicit recheck phase, and
/// a later clean observation before the asset becomes usable again.
#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn b1_late_fill_of_original_sell_auto_resolves_after_durable_ack_and_fresh_read() {
    let inventory = Some((Cash::parse("6").unwrap(), Cash::parse("6").unwrap()));
    let mut sim = Sim::fixture(false, inventory, true);
    sim.rt.config.allocations[0].0 = "desk-tickets".into();
    if let Some(row) = sim.rt.config.inventory.get_mut(0) {
        row.0 = "desk-tickets".into();
    }
    sim.rt.config.execution_authorizations.clear();
    sim.rt.config.execution_risk = Some(
        Json::object()
            .set("manual_operator", Json::str("private-operator"))
            .set("account_watch", Json::Bool(true))
            .set("refresh_ms", Json::int(5000))
            .set("valid_ms", Json::int(20000)),
    );
    sim.rt.config.recovery = Some(Json::object());
    sim.rt.config.capital_fixture = Some((Digest::of(b"b1-original-fill"), sim._scratch.0.clone()));
    sim.rt.config.opening_book = sim.rt.config.desktop_opening();
    let (domains, mut lanes, _) = install_lanes(std::slice::from_ref(&sim.rt.config)).unwrap();
    sim.rt.domains = domains;
    sim.rt.risk_domain = lanes.pop().unwrap();
    assert!(sim.rt.config.has_manual_book());
    sim.rt.gateway.authorize_strategy("desk-tickets");
    let scope = format!(
        "account-inventory/{}/{}",
        sim.rt.config.risk_domain, sim.rt.config.base
    );
    let companion = scope.replacen("account-inventory/", "account-inventory-resolved/", 1);

    // The sell order is already resting at the first clean shortage read: the
    // six shares are reserved, so attributed ownership is still six while the
    // wallet balance already shows four.
    let ticket = manual_fixture_order(&mut sim.rt, 1, CLAIM, Side::Sell, "6");
    let accepted = accept_order(&mut sim.rt, &ticket);
    flush_core_events(&mut sim.rt);
    sim.ack();

    // The wallet row still reports zero matched and independent verification
    // agrees at this cut; only the gross balance already records the shortfall.
    let mut origin = cut_snapshot(&sim.rt, Cash::parse("10000").unwrap(), Cash::parse("4").unwrap());
    origin
        .pm_open_order(
            CLAIM,
            "sim-gtc",
            &wallet_claim_row("sim-gtc", "SELL", "6", "0", "0.5"),
        )
        .unwrap();
    origin.pm_own_verified.insert(
        (CLAIM.to_owned(), "sim-gtc".to_owned()),
        Some(Cash::ZERO),
    );
    let read = CutRead::new(origin);
    read.install(&mut sim.rt);

    // First clean sample: mismatch 6 vs 4 is pending only, no durable record.
    protection::tick(&mut sim.rt);
    pump_watch(&mut sim.rt, 400);
    assert!(sim.rt.core().risk_record(&scope).is_none());
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")),
        Some("ACCOUNT_INVENTORY_RECHECK")
    );
    // Second independent clean cut at a later block confirms the incident and
    // keeps the already-resting sell order as the only permitted explanation.
    pump_watch(&mut sim.rt, 5_400);
    let active = sim.rt.core().risk_record(&scope).expect("ACTIVE risk record");
    let active_value = active.get("value").unwrap();
    assert_eq!(active_value.str_field("schema"), Ok("myrmeon-inventory-gap/2"));
    assert_eq!(active_value.str_field("state"), Ok("ACTIVE"));
    let sells = active_value
        .get("origin")
        .unwrap()
        .get("sells")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(sells.len(), 1);
    assert_eq!(sells[0].str_field("order"), Ok("sim-gtc"));
    sim.ack();
    pump_watch(&mut sim.rt, 250);
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")),
        Some("ACCOUNT_INVENTORY_GAP")
    );

    // The delayed own fill finally arrives. Its receipt was finalized at the
    // original cut's block (100), so it can explain that cut's missing shares.
    let native =
        "137:0x00000000000000000000000000000000000000000000000000000000000000bb:0".to_owned();
    apply_sale_report(
        &mut sim.rt,
        VenueReport {
            kind: VenueReportKind::PartiallyFilled,
            qty: Qty::parse("2").unwrap(),
            gross_quote: Some(Cash::parse("1").unwrap()),
            native_trade_id: Some(native.clone()),
            ..accepted.clone()
        },
    );
    flush_core_events(&mut sim.rt);
    sim.ack();
    assert_eq!(
        sim.rt
            .core()
            .order(&ticket.logical_order_id)
            .unwrap()
            .filled_qty,
        Cash::parse("2").unwrap()
    );

    // The next observation reports the new wallet row (2 of 6 matched), the
    // independently verified cumulative and the finalized receipt at block 100.
    let cash = sim
        .rt
        .core()
        .ledger()
        .total(&AssetId::new(&sim.rt.config.quote).unwrap())
        .unwrap();
    let mut after = cut_snapshot(&sim.rt, cash, Cash::parse("4").unwrap());
    after
        .pm_open_order(
            CLAIM,
            "sim-gtc",
            &wallet_claim_row("sim-gtc", "SELL", "6", "2", "0.5"),
        )
        .unwrap();
    after.pm_own_verified.insert(
        (CLAIM.to_owned(), "sim-gtc".to_owned()),
        Some(Cash::parse("2").unwrap()),
    );
    after.pm_fill_coverage.insert(
        native.clone(),
        crate::account_watch::FillCoverage {
            native_trade_id: native.clone(),
            tx_hash: "0x00000000000000000000000000000000000000000000000000000000000000bb".into(),
            log_index: 0,
            block_number: 100,
            block_hash: format!("0x{:064x}", 100),
            wallet: "0x00000000000000000000000000000000000000aa".into(),
            chain_id: 137,
            asset_id: "123".into(),
            order_hash: "sim-gtc".into(),
            side: Side::Sell,
            shares: Cash::parse("2").unwrap(),
            gross_quote: Cash::parse("1").unwrap(),
            fee: Cash::ZERO,
            fee_asset: "pUSD".into(),
        },
    );
    read.publish(after);
    // Reinitialize over the durable ACTIVE record, as a restart would.
    read.install(&mut sim.rt);
    protection::tick(&mut sim.rt);
    pump_watch(&mut sim.rt, 450);
    // The companion RESOLVED record is written automatically, while the original
    // ACTIVE incident stays independently addressable.
    let resolved = sim.rt.core().risk_record(&companion).expect("RESOLVED companion");
    assert_eq!(
        resolved.get("value").unwrap().str_field("state"),
        Ok("RESOLVED")
    );
    assert_eq!(
        resolved
            .get("value")
            .unwrap()
            .get("resolution")
            .unwrap()
            .str_field("kind"),
        Ok("LATE_OWN_FILLS")
    );
    assert_eq!(
        sim.rt
            .core()
            .risk_record(&scope)
            .unwrap()
            .get("value")
            .unwrap()
            .str_field("state"),
        Ok("ACTIVE")
    );
    // Before the Journal ACK the guard keeps the original attribution veto.
    pump_watch(&mut sim.rt, 250);
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")),
        Some("ACCOUNT_INVENTORY_GAP")
    );
    // ACK makes the resolution durable: replay only moves this asset to
    // "awaiting a fresh observation".
    sim.ack();
    pump_watch(&mut sim.rt, 250);
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")),
        Some("ACCOUNT_INVENTORY_RECHECK")
    );
    // A later clean cut (observed after the ACK) clears the recheck; no manual
    // operator command or balance-only shortcut was involved.
    pump_watch(&mut sim.rt, 5_500);
    for side in ["SELL", "BUY"] {
        assert_eq!(
            protection::inventory_terms_deny(&sim.rt, &inventory_terms(side)),
            None
        );
    }
    assert_eq!(
        sim.rt
            .core()
            .risk_record(&scope)
            .unwrap()
            .get("value")
            .unwrap()
            .str_field("state"),
        Ok("ACTIVE")
    );
    assert_eq!(
        sim.rt
            .core()
            .risk_record(&companion)
            .unwrap()
            .get("value")
            .unwrap()
            .str_field("state"),
        Ok("RESOLVED")
    );
    sim.rt.gateway.shutdown();
}

#[cfg(test)]
#[path = "personal_isolation_tests.rs"]
mod personal_isolation_tests;

#[cfg(test)]
#[path = "r6_partial_tests.rs"]
mod r6_partial_tests;

#[cfg(test)]
#[path = "r6_cancel_tests.rs"]
mod r6_cancel_tests;

#[cfg(test)]
#[path = "v09_queue_recheck_tests.rs"]
mod v09_queue_recheck_tests;

#[cfg(test)]
#[path = "g06_inventory_tests.rs"]
mod g06_inventory_tests;

#[cfg(test)]
#[path = "v06_history_tests.rs"]
mod v06_history_tests;

fn cmd(name: &str) -> Json {
    Json::object().set("command_id", Json::str(name))
    .set("action", Json::str(name)).set("grant_id", Json::str("owner"))
    .set("grant_generation", Json::int(1))
}

fn propose(rt: &mut Runtime, row: Json) {
    use myrmeon_core::capital::{CapitalCommand, CapitalSubmission};
    let now = jsonutil::now_ns() / 1_000_000;
    let request = CapitalCommand::from_json(&row).unwrap();
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let result = rt.core_mut().propose_capital_command(&request, now as u64, &logical, &mono).unwrap();
    assert!(matches!(result, CapitalSubmission::Pending(_)));
    flush_core_events(rt);
}

fn sim_grant(sim: &mut Sim, additional: bool) -> Vec<DomainEvent> {
    let binding = Digest::of(b"test credential revision");
    sim.rt.capital_owner = Some(capital::Owner::new(String::new(), mpsc::channel().0, true, None, Some(binding), None));
    let now = jsonutil::now_ns() / 1_000_000;
    propose(&mut sim.rt, cmd("AUTHORIZE")
        .set("principal", Json::str("private-operator")).set("credential_binding", Json::str(binding.hex()))
        .set("instruments", Json::array(vec![Json::str("BTCUSDT")]))
        .set("expires_at_ms", Json::int(now+60000)).set("principal_limit", Json::str("100"))
        .set("task_limits", Json::object().set("desktop", Json::object()
            .set("max_principal", Json::str("100")).set("allow_additional_principal", Json::Bool(additional)))));
    sim.ack_events()
}

#[test]
fn registration_failure_keeps_fence_and_journals_deferred_revoke_once() {
    use myrmeon_core::capital::{CapitalCommand, CapitalSubmission};
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    let now = jsonutil::now_ns() / 1_000_000;
    let mut log = sim_grant(&mut sim, false);
    let book = "second-symbol";
    propose(&mut sim.rt, cmd("ALLOCATE").set("strategy_id", Json::str(book))
        .set("allocation_id", Json::str(book)).set("task_id", Json::str("desktop"))
        .set("amount", Json::str("100")).set("allow_additional_principal", Json::Bool(false)));
    log.extend(sim.ack_events());
    let definition = Json::object().set("instrument", Json::str("ETHUSDT"))
        .set("personal_symbol_v1", Json::object().set("base", Json::str("ETH"))
            .set("quote", Json::str("USDT")).set("owner", Json::str(book))
            .set("primary_owner", Json::str("strategy-operator")).set("fee_upper_bps", Json::int(10)));
    propose(&mut sim.rt, cmd("ACTIVATE_CONTRACT").set("contract", Json::object()
        .set("strategy_id", Json::str(book)).set("allocation_id", Json::str(book))
        .set("contract_id", Json::str("ticket")).set("generation", Json::int(1))
        .set("manifest_digest", Json::str(Digest::of(b"manifest").hex()))
        .set("program_digest", Json::str(Digest::of(b"program").hex()))
        .set("config_digest", Json::str(Digest::of_json(&definition).hex()))
        .set("definition", definition).set("kind", Json::str("CONTINUOUS"))
        .set("expires_at_ms", Json::int(now+30000))));
    let revoke = CapitalCommand::from_json(&cmd("REVOKE")).unwrap();
    capital::simulate_revoke_during_activation(&mut sim.rt, StrategyId::new(book).unwrap(), revoke.clone());
    // Sim has no Binance transport. Publishing the new symbol must fail.
    let activation = sim.ack_events();
    assert!(sim.rt.backpressure);
    assert!(matches!(sim.rt.core().capital_command_receipt(&revoke).unwrap(), Some(CapitalSubmission::Pending(_))));
    capital::acknowledged(&mut sim.rt, &activation);
    log.extend(activation);
    let revoked = sim.ack_events();
    capital::acknowledged(&mut sim.rt, &revoked);
    log.extend(revoked);
    assert!(sim.rt.backpressure && sim.rt.core().capital().grant().unwrap().revoked);
    assert!(sim.wire.try_recv().is_err());
    let receipt = sim.rt.core().capital_command_receipt(&revoke).unwrap();
    assert!(matches!(receipt, Some(CapitalSubmission::Durable(_))));
    let mut restart = Sim::product_fixture(Product::Spot, false, None, false);
    restart.rt.core_mut().replay_events(&log).unwrap();
    assert!(restart.rt.core().capital().grant().unwrap().revoked);
    assert_eq!(restart.rt.core().capital_command_receipt(&revoke).unwrap(), receipt);
}

fn b_activation(contract_id: &str) -> Json {
    desk_activation("B", contract_id)
}

fn desk_activation(owner: &str, contract_id: &str) -> Json {
    let definition = Json::object().set("instrument", Json::str("BTCUSDT"));
    cmd("ACTIVATE_CONTRACT").set("contract", Json::object()
        .set("strategy_id", Json::str(owner)).set("allocation_id", Json::str(owner))
        .set("contract_id", Json::str(contract_id)).set("generation", Json::int(1))
        .set("manifest_digest", Json::str(Digest::of(b"manifest").hex()))
        .set("program_digest", Json::str(Digest::of(b"program").hex()))
        .set("config_digest", Json::str(Digest::of_json(&definition).hex()))
        .set("definition", definition).set("kind", Json::str("CONTINUOUS"))
        .set("execution_id", Json::Null)
        .set("expires_at_ms", Json::int(jsonutil::now_ns() / 1_000_000 + 30000)))
}

fn fill_b(sim: &mut Sim, slot: u32, side: Side, trade_id: &str) -> Vec<DomainEvent> {
    desk_fill(sim, "B", slot, side, trade_id, "0")
}

fn desk_fill(sim: &mut Sim, owner: &str, slot: u32, side: Side, trade_id: &str, fee: &str) -> Vec<DomainEvent> {
    let mut proposal = binance_limit(&sim.rt, slot, side, "0.1", false);
    proposal.strategy_instance = StrategyId::new(owner).unwrap();
    proposal.decision_key.strategy_id = proposal.strategy_instance.clone();
    let mono = sim.rt.authority.now();
    let logical = sim.rt.visible_time(&mono, None);
    let deadline = mono.ticks_ns + sim.rt.config.order_deadline_ns;
    let receipt = sim.rt.core_mut().admit_at_trigger_deadline(&proposal, &logical, &mono,
        Some(Price::parse("100").unwrap()), deadline).unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
    let report = accept_order(&mut sim.rt, &receipt.order_refs[0]);
    apply_sale_report(&mut sim.rt, VenueReport {
        kind: VenueReportKind::Filled, qty: Qty::parse("0.1").unwrap(),
        fee: Cash::parse(fee).unwrap(), native_trade_id: Some(trade_id.into()),
        gross_quote: receipt.order_refs[0].mode.requires_native_consideration(Product::Spot)
            .then(|| Cash::parse("10").unwrap()), ..report
    });
    flush_core_events(&mut sim.rt);
    sim.ack_events()
}

#[test]
fn desk_boundary_requires_ack_and_preserves_account_equity_on_replay() {
    desk_return_replay(false);
}

#[test]
fn full_return_preserves_valuation_across_b_fills_and_checkpoint_replay() {
    desk_return_replay(true);
}

fn desk_allocation(amount: &str) -> Json {
    cmd("ALLOCATE").set("allocation_id", Json::str("A"))
        .set("strategy_id", Json::str("A")).set("amount", Json::str(amount))
        .set("allow_additional_principal", Json::Bool(true)).set("task_id", Json::str("desktop"))
}

fn funded_desk() -> (Sim, EconomicCore, Vec<DomainEvent>) {
    let (mut sim, opening, grant) = desk_setup(Mode::LiveControlled);
    propose(&mut sim.rt, grant);
    let mut log = sim.ack_events();
    propose(&mut sim.rt, desk_allocation("80"));
    log.extend(sim.ack_events());
    (sim, opening, log)
}

fn desk_setup(mode: Mode) -> (Sim, EconomicCore, Json) {
    desk_setup_product(mode, Product::Spot)
}

fn desk_setup_product(mode: Mode, product: Product) -> (Sim, EconomicCore, Json) {
    let mut sim = Sim::product_fixture(product, false, None, false);
    sim.rt.config.mode = mode;
    sim.rt.config.allocations[0].0 = "desk-tickets".into();
    sim.rt.config.execution_authorizations.clear();
    let opening = prepare_core(&sim.rt.config, &sim.rt.timeline);
    *sim.rt.core_mut() = opening.clone();
    let binding = Digest::of(b"test credential revision");
    sim.rt.capital_owner = Some(capital::Owner::new(String::new(), mpsc::channel().0, true, None, Some(binding), None));
    let source = Json::object().set("schema", Json::str("myrmeon-desk-principal/1"))
        .set("book", Json::str("desk-tickets")).set("mode", Json::str(sim.rt.config.mode.as_str()))
        .set("venue", Json::str(&sim.rt.config.venue_name)).set("account", Json::str("synthetic"))
        .set("product", Json::str(product.as_str())).set("settlement_asset", Json::str(&sim.rt.config.quote))
        .set("rule", Json::str("REVOLVING"))
        .set("rotation_tasks", Json::array(vec![Json::str("desktop")]))
        .set("strategies_by_task", Json::object().set("desktop", Json::array(vec![Json::str("A"), Json::str("B"), Json::str("C")])));
    let grant = cmd("AUTHORIZE").set("principal", Json::str("private-operator"))
        .set("credential_binding", Json::str(binding.hex())).set("principal_source", source)
        .set("instruments", Json::array(vec![Json::str(&sim.rt.config.instrument)]))
        .set("expires_at_ms", Json::int(jsonutil::now_ns()/1_000_000+60000))
        .set("principal_limit", Json::str("100"))
        .set("task_limits", Json::object().set("desktop", Json::object()
            .set("max_principal", Json::str("100")).set("allow_additional_principal", Json::Bool(true))));
    (sim, opening, grant)
}

#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn live_prediction_desk_observes_holds_and_never_attributes_an_unknown_wallet_delta() {
    let (mut sim, _, grant) = desk_setup_product(Mode::Live, Product::PredictionClaim);
    let config = &mut sim.rt.config;
    config.execution_risk = Some(Json::object()
        .set("refresh_ms", Json::int(5000))
        .set("manual_operator", Json::str("private-operator")).set("account_watch", Json::Bool(true)));
    config.recovery = Some(Json::object());
    config.opening_book = config.desktop_opening();
    config.live_config_digest = Some(Digest::of(b"service"));
    config.live_opening_digest = Some(Digest::of(b"opening"));
    config.personal_wallet_cash = true;
    config.balances[0].1 = config.allocations[0].2;
    config.polymarket = Some(Json::object().set("adapter", Json::str("POLYMARKET_NATIVE_LIVE"))
        .set("credential_ref", Json::str("synthetic")).set("credential_revision", Json::int(1)));
    let core = prepare_core(config, &sim.rt.timeline);
    *sim.rt.core_mut() = core;
    let status = |rt: &Runtime| capital::query(rt, "private-operator", &cmd("STATUS"), None);
    let balance = |rt: &Runtime| status(rt).get("capital").unwrap().get("source_balance").unwrap().clone();
    let mut snapshot = cut_snapshot(&sim.rt, Cash::parse("5000").unwrap(), Cash::ZERO);
    snapshot.pm_set_fee_policy(myrmeon_core::fixed::Bps::new(50).unwrap(), "mock").unwrap();
    snapshot.pm_open_order(CLAIM, "external", &wallet_claim_row("external", "BUY", "9900", "0", "0.5")).unwrap();
    CutRead::new(snapshot).install(&mut sim.rt);
    await_match(&mut sim.rt);
    let initial = status(&sim.rt);
    assert_eq!(initial.get("source_balance").unwrap().str_field("funding_limit"), Ok("25.25"));
    assert!(capital::simulate_redelivery(&mut sim.rt, &grant).unwrap().is_none());
    sim.ack();
    await_match(&mut sim.rt);
    let draw = desk_allocation("80");
    assert!(capital::simulate_verified(&mut sim.rt, &draw, Some(&draw)).is_err());
    observe_with_cut(&mut sim.rt, "5000", Cash::ZERO);
    await_match(&mut sim.rt);
    assert!(capital::simulate_verified(&mut sim.rt, &draw, Some(&draw)).unwrap().is_none());
    sim.ack();
    observe_with_cut(&mut sim.rt, "5030", Cash::ZERO);
    await_match(&mut sim.rt);
    // Two consistent finalized heights normally allow the single personal
    // wallet to follow a balance change. A split wallet still lacks an owner.
    let deadline = Instant::now() + Duration::from_secs(12);
    while sim.rt.protection.status(&sim.rt).get("observed_cut").unwrap()
        .int_field("block_number").unwrap() == 100
    {
        assert!(Instant::now() < deadline, "second wallet cut was not consumed");
        protection::tick(&mut sim.rt);
        thread::sleep(Duration::from_millis(10));
    }
    assert!(sim.rt.protection.restart_matched(&sim.rt));
    assert_eq!(sim.rt.core().external_transfers(&AssetId::new("pUSD").unwrap()), Cash::ZERO);
    assert_eq!(balance(&sim.rt).str_field("free"), Ok("4920"));
    assert_eq!(balance(&sim.rt).bool_field("funding_evidence_ready"), Ok(false));
    let add = cmd("ADD_PRINCIPAL").set("allocation_id", Json::str("A")).set("amount", Json::str("10"));
    assert!(capital::simulate_verified(&mut sim.rt, &add, Some(&add)).is_err());
    observe_with_cut(&mut sim.rt, "5000", Cash::ZERO);
    await_match(&mut sim.rt);
    assert!(capital::simulate_verified(&mut sim.rt, &add, Some(&add)).unwrap().is_none());
    sim.ack();
    assert_eq!(balance(&sim.rt).str_field("free"), Ok("4910"));
    assert!(capital::simulate_redelivery(&mut sim.rt, &desk_activation("A", "denied")).is_err());
    let risk = cmd("RISK_STATUS").set("scope", Json::str("account"));
    assert_eq!(protection::loss::command(&mut sim.rt, "private-operator", None, &risk).unwrap()
        .str_field("status"), Ok("OK"));
    let denied = cmd("RISK_SET").set("scope", Json::str("strategy:A"));
    assert!(protection::loss::command(&mut sim.rt, "private-operator", None, &denied).is_err());
    observe_with_cut(&mut sim.rt, "5030", Cash::ZERO);
    await_match(&mut sim.rt);
    assert!(capital::simulate_redelivery(&mut sim.rt, &cmd("REVOKE")).unwrap().is_none());
    sim.ack();
    assert!(sim.rt.core().capital().grant().unwrap().revoked);
    assert!(sim.rt.core().capital().contracts().next().is_none());
    assert!(sim.wire.try_recv().is_err());
}

fn refresh_owner(rt: &mut Runtime, product: Product) {
    if product == Product::Spot { observe(rt, "10000", Cash::ZERO); }
    else { observe_with_cut(rt, "10000", Cash::ZERO); }
    await_match(rt);
}

fn granted_live_owner(product: Product) -> Sim {
    let (mut sim, _, grant) = desk_setup_product(Mode::Live, product);
    let config = &mut sim.rt.config;
    config.execution_risk = Some(Json::object()
        .set("manual_operator", Json::str("private-operator")).set("account_watch", Json::Bool(true)));
    config.recovery = Some(Json::object());
    config.opening_book = config.desktop_opening();
    config.live_config_digest = Some(Digest::of(b"service"));
    config.live_opening_digest = Some(Digest::of(b"opening"));
    let reference = Json::object().set("credential_ref", Json::str("synthetic")).set("credential_revision", Json::int(1));
    if product == Product::Spot {
        config.binance.as_mut().unwrap().credential = crate::credentials::Reference::parse(&reference).unwrap();
        observe(&mut sim.rt, "10000", Cash::ZERO);
    } else {
        config.polymarket = Some(reference.set("adapter", Json::str("POLYMARKET_NATIVE_LIVE")));
        observe_with_cut(&mut sim.rt, "10000", Cash::ZERO);
    }
    await_match(&mut sim.rt);
    assert!(capital::simulate_redelivery(&mut sim.rt, &grant).unwrap().is_none());
    sim.ack();
    refresh_owner(&mut sim.rt, product);
    sim
}

fn funded_live_owner(product: Product) -> Sim {
    let mut sim = granted_live_owner(product);
    let draw = desk_allocation("80");
    assert!(capital::simulate_verified(&mut sim.rt, &draw, Some(&draw)).unwrap().is_none());
    sim.ack();
    refresh_owner(&mut sim.rt, product);
    sim
}

fn reviewed_desk_activation(rt: &Runtime) -> Json {
    let row = desk_activation("A", "reviewed");
    let definition = Json::object().set("instrument", Json::str(&rt.config.instrument))
        .set("manifest", myrmeon_core::strategy::StrategyManifest::with_defaults("A").unwrap().to_json())
        .set("program", Json::object())
        .set("desk_limits_v2", Json::object().set("max_order", Json::str("10")));
    let contract = row.get("contract").unwrap().clone()
        .set("config_digest", Json::str(Digest::of_json(&definition).hex())).set("definition", definition);
    row.set("contract", contract)
}

fn desk_resting_order(product: Product, automatic: bool) -> (Sim, StrategyId, String) {
    let mut sim = funded_live_owner(product);
    let (tx, cancels) = mpsc::channel();
    sim.rt.gateway.shutdown();
    sim.rt.gateway = GatewayWriter::spawn(
        GatewayWriterConfig::new("sim", sim.rt.config.mode, sim.rt.config.account.clone(), "memory")
            .with_risk_domain(sim.rt.risk_domain.clone())
            .with_authorized_strategies(["desk-tickets".to_owned()]),
        Arc::new(Venue(tx, false)), sim.rt.authority.clone(), Box::new(|_| {}),
    );
    sim.cancels = cancels;
    let owner = StrategyId::new("A").unwrap();
    let mut activation = reviewed_desk_activation(&sim.rt);
    if automatic {
        let row = activation.get("contract").unwrap().clone();
        let terms = row.get("definition").unwrap().clone().set("manual_exit", Json::object()
            .set("max_attempts", Json::int(2)).set("interval_ms", Json::int(100))
            .set("timeout_ms", Json::int(60000)).set("cancel_opening", Json::Bool(true)));
        activation = activation.set("contract", row.set("config_digest", Json::str(Digest::of_json(&terms).hex()))
            .set("definition", terms));
    }
    propose(&mut sim.rt, activation);
    sim.ack();
    let rt = &mut sim.rt;
    assert!(rt.config.execution_authorizations.is_empty());
    let mut proposal = if product == Product::Spot {
        binance_limit(rt, 0, Side::Buy, "0.1", false)
    } else {
        resting_claim(rt, 0, Side::Buy)
    };
    proposal.strategy_instance = owner.clone();
    proposal.decision_key.strategy_id = owner.clone();
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let deadline = mono.ticks_ns + rt.config.order_deadline_ns;
    let price = Price::parse(if product == Product::Spot { "100" } else { "0.5" }).unwrap();
    let receipt = rt.core_mut().admit_at_trigger_deadline(
        &proposal, &logical, &mono, Some(price), deadline).unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
    let venue = accept_order(rt, &receipt.order_refs[0]);
    flush_core_events(rt);
    sim.ack();
    (sim, owner, venue.venue_order_id)
}

#[test]
fn pending_activity_filters_before_paging_and_pins_held_orders() {
    let (mut sim, _, grant) = desk_setup_product(Mode::LiveControlled, Product::PredictionClaim);
    sim.rt.config.execution_risk = Some(Json::object()
        .set("manual_operator", Json::str("private-operator")).set("account_watch", Json::Bool(true)));
    sim.rt.config.recovery = Some(Json::object());
    sim.rt.config.opening_book = Some(OpeningBook::DeskTickets);
    let activation = reviewed_desk_activation(&sim.rt);
    for cmd in [grant, desk_allocation("80"), activation] {
        propose(&mut sim.rt, cmd);
        sim.ack();
    }
    let owner = StrategyId::new("A").unwrap();
    let mut proposal = resting_claim(&sim.rt, 0, Side::Buy);
    proposal.strategy_instance = owner.clone();
    proposal.decision_key.strategy_id = owner.clone();
    let mono = sim.rt.authority.now();
    let logical = sim.rt.visible_time(&mono, None);
    let deadline = mono.ticks_ns + sim.rt.config.order_deadline_ns;
    let receipt = sim.rt.core_mut().admit_at_trigger_deadline(&proposal, &logical, &mono,
        Some(Price::parse("0.5").unwrap()), deadline).unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
    let venue = accept_order(&mut sim.rt, &receipt.order_refs[0]).venue_order_id;
    flush_core_events(&mut sim.rt);
    sim.ack();
    let rt = &mut sim.rt;
    let order = rt.core().active_orders().next().unwrap();
    let key = order.id;
    let client = order.client_order_id.as_str().to_owned();
    let query = Json::object().set("operation", Json::str("ACCOUNT_ACTIVITY"))
        .set("account_id", Json::str(&rt.config.account)).set("request_id", Json::str("read"))
        .set("limit", Json::int(25));
    let pending = query.clone().set("pending_only", Json::Bool(true));
    let read = |rt: &mut Runtime, request| personal::dispatch(rt, &command(1, request)).unwrap();
    assert!(read(rt, pending.clone()).get("orders").unwrap().as_array().unwrap().is_empty());
    rt.restore.held_orders.insert(client.clone());
    let submit = |rt: &mut Runtime, i| {
        let id = format!("recent-{i}");
        let terms = Json::parse(r#"{"schema":"myrmeon-order-request/2","book":"personal","origin":"PERSONAL",
            "policy_version":1,"wait_policy":"UNTIL_DEADLINE","order":{"venue":"polymarket",
            "product":"PREDICTION_CLAIM","instrument":"synthetic-outcome","side":"BUY","order_type":"GTC",
            "quantity_kind":"SHARES","quantity":"2","price":"0.5","fee_upper_bps":1000}}"#).unwrap()
            .set("account_scope", Json::str(&rt.config.account))
            .set("authorization_generation", Json::int(rt.core().auth_generation() as i64))
            .set("deadline_ns", Json::str((rt.authority.utc_now_ns() + 60_000_000_000).to_string()))
            .set("request_id", Json::str(&id));
        let proof = Json::object().set("request_id", Json::str(&id))
            .set("terms_sha256", Json::str(Digest::of_json(&terms).hex()));
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        rt.core_mut().submit_personal_request(&terms, &proof, &logical, &mono).unwrap();
    };
    for i in 0..25 { submit(rt, i); }
    let before = (rt.core().semantic_digest(), rt.gateway.attempted_count());
    let all = read(rt, query.clone());
    assert_eq!(all.get("requests").unwrap().as_array().unwrap().len(), 25);
    assert!(all.get("orders").unwrap().as_array().unwrap().is_empty());
    let result = read(rt, pending.clone());
    assert_eq!(result.bool_field("pending_only"), Ok(true));
    let rows = result.get("orders").unwrap().as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].str_field("state"), Ok("UNKNOWN"));
    assert_eq!(rows[0].str_field("venue_order_id"), Ok(venue.as_str()));
    assert_eq!(rows[0].str_field("_strategy_id"), Ok(owner.as_str()));
    assert_eq!(rows[0].get("_capital_owner"), Some(&rt.core().capital().order_owner(&key).unwrap().to_json()));
    assert_eq!(rows[0].bool_field("cancelable"), Ok(false));
    assert_eq!(before, (rt.core().semantic_digest(), rt.gateway.attempted_count()));
    let recovered = EconomicCore::from_state_json(&rt.core().to_state_json()).unwrap();
    let original = std::mem::replace(rt.core_mut(), recovered);
    assert_eq!(read(rt, pending.clone()).get("orders"), result.get("orders"));
    *rt.core_mut() = original;

    // A durable installed request without a live queue is also unresolved.
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    rt.core_mut().admit_personal_request("recent-24", &StrategyId::new("desk-tickets").unwrap(), 1,
        Price::parse("0.5").unwrap(), &BTreeMap::new(), &logical, &mono).unwrap().unwrap();
    flush_core_events(rt);
    sim.ack();
    let rt = &mut sim.rt;
    let first = read(rt, pending.clone().set("limit", Json::int(1)));
    assert_eq!(first.get("unverified"), Some(&Json::array(vec![Json::str("recent-24")])));
    let cursor = first.get("next_cursor").unwrap().clone();
    let follow = pending.clone().set("cursor", cursor.clone());
    assert_eq!(read(rt, query.set("cursor", cursor)).str_field("reason"), Ok("REVISION_CHANGED"));
    let second = read(rt, follow.clone());
    assert_eq!(second.get("orders"), result.get("orders"));
    assert_eq!(second.get("next_cursor"), Some(&Json::Null));
    rt.restore.held_orders.remove(&client);
    assert_eq!(read(rt, follow.clone()).str_field("reason"), Ok("REVISION_CHANGED"));
    rt.restore.held_orders.insert(client);
    submit(rt, 25);
    assert_eq!(read(rt, follow).str_field("reason"), Ok("REVISION_CHANGED"));
}

#[test]
fn desk_owner_cancel_checks_durable_binding_before_and_after_expiry_or_revocation() {
    for product in [Product::Spot, Product::PredictionClaim] {
        for state in ["active", "expired", "revoked", "renewed"] {
            let (mut sim, owner, venue_id) = desk_resting_order(product, false);
            if state == "renewed" {
                use myrmeon_core::capital::{CapitalAction, CapitalCommand};
                let mut replay = sim.rt.core().clone();
                let mut grant = sim.rt.core().capital().grant().unwrap().clone();
                grant.grant.generation += 1;
                *grant.expires_at_ms.as_mut().unwrap() += 10_000;
                propose(&mut sim.rt, CapitalCommand {
                    reviewed_replacement_digest: None,
                    command_id: "renew".into(),
                    action: CapitalAction::Authorize(grant),
                }.to_json());
                assert!(sim.rt.core().capital().cancellation_grant(&owner).is_none());
                replay.replay_events(&sim.ack_events()).unwrap();
                assert_eq!(replay.semantic_digest(), sim.rt.core().semantic_digest());
                let restored = EconomicCore::from_state_json(&replay.to_state_json()).unwrap();
                assert_eq!(restored.semantic_digest(), replay.semantic_digest());
                *sim.rt.core_mut() = restored;
                let now = capital::contract_now_ms(&sim.rt);
                capital::retire_expired_desk_workers(&mut sim.rt, now);
                assert!(sim.rt.core().capital().active_contract(&owner, now).is_none());
                assert!(!operator::cancellation_allowed(&sim.rt, &owner, false));
            } else if state == "revoked" {
                propose(&mut sim.rt, cmd("REVOKE"));
                sim.ack();
            } else if state == "expired" {
                let rt = &mut sim.rt;
                let mono = rt.authority.now();
                let logical = rt.visible_time(&mono, None);
                let expires = rt.core().capital().contract(&owner).unwrap().expires_at_ms;
                assert!(rt.core_mut().observe_desk_expiry(&owner, expires, &logical, &mono).unwrap());
                flush_core_events(rt);
                sim.ack();
            }
            let rt = &mut sim.rt;
            let before = rt.core().ledger().to_state_json();
            let status = request("STATUS").set("contract", Json::str("reviewed"));
            let view = operator::dispatch(rt, &command(1, status)).unwrap();
            let row = &view.get("orders").unwrap().as_array().unwrap()[0];
            assert_eq!(row.bool_field("cancelable"), Ok(true), "{view:?}");
            let req = revised("CANCEL", &view).set("contract", Json::str("reviewed"))
                .set("order", row.get("id").unwrap().clone())
                .set("order_revision", row.get("revision").unwrap().clone());
            assert!(operator::dispatch(rt, &command(2, req.clone().set("contract", Json::str("wrong")))).is_err());
            assert!(operator::dispatch(rt, &command(3, req.clone()
                .set("order_revision", Json::str(Digest::ZERO.hex())))).is_err());
            assert!(operator::dispatch(rt, &command(4, req.clone()).set("principal", Json::str("task"))).is_err());
            let cancel = command(5, req);
            operator::dispatch(rt, &cancel).unwrap();
            operator::release_confirmed(rt);
            assert!(rt.operator_cancel.is_some());
            assert_eq!(rt.gateway.attempted_count(), 0);
            sim.ack();
            assert_eq!(sim.cancels.recv_timeout(Duration::from_secs(5)).unwrap(), venue_id);
            assert_eq!(operator::dispatch(&mut sim.rt, &cancel).unwrap().bool_field("replayed"), Ok(true));
            sim.rt.gateway.shutdown();
            assert!(sim.cancels.try_recv().is_err());
            assert_eq!(sim.rt.core().ledger().to_state_json(), before);
            assert!(sim.rt.core().active_orders().next().unwrap().is_open());
            assert_eq!(sim.rt.core().capital().confirmed_contract(&owner).is_none(), state != "active");
        }
    }
}

#[test]
fn desk_owner_cancel_automatic_retirement_needs_lease_and_both_acks() {
    for product in [Product::Spot, Product::PredictionClaim] {
        let (mut sim, owner, venue_id) = desk_resting_order(product, true);
        let rt = &mut sim.rt;
        let status = command(1, request("STATUS").set("contract", Json::str("reviewed")));
        let view = operator::dispatch(rt, &status).unwrap();
        assert_eq!(view.bool_field("group_exit_ready"), Ok(false));
        let close = command(2, revised("CLOSE_AND_STOP", &view).set("contract", Json::str("reviewed")));
        assert!(operator::dispatch(rt, &close).is_err());
        rt.gateway.bind_capital_lease(&owner, Digest::of(b"simulated lease"),
            rt.authority.contract_now_ns() + 30_000_000_000, None);
        operator::dispatch(rt, &close).unwrap();
        operator::finish_if_clear(rt);
        assert!(rt.operator_cancel.is_none());
        sim.ack();
        operator::finish_if_clear(&mut sim.rt);
        assert!(sim.rt.operator_cancel.is_some());
        assert_eq!(sim.rt.gateway.attempted_count(), 0);
        sim.ack();
        assert_eq!(sim.cancels.recv_timeout(Duration::from_secs(5)).unwrap(), venue_id);
        sim.rt.gateway.shutdown();
        assert!(sim.cancels.try_recv().is_err());
        assert!(sim.rt.core().active_orders().next().unwrap().is_open());
    }
}

#[test]
fn private_owner_can_edit_or_disable_each_limit_without_reviving_a_revoked_grant() {
    for product in [Product::Spot, Product::PredictionClaim] {
        let mut sim = funded_live_owner(product);
        assert!(capital::simulate_redelivery(&mut sim.rt, &cmd("REVOKE")).unwrap().is_none());
        sim.ack();
        refresh_owner(&mut sim.rt, product);
        let submit = |rt: &mut Runtime, request: &Json| protection::loss::command(rt, "private-operator", None, request);
        for scope in ["account", "strategy:desk-tickets", "strategy:A"] {
            let status = Json::object().set("action", Json::str("RISK_STATUS")).set("scope", Json::str(scope));
            for metric in ["daily_loss", "drawdown_bps"] {
                for value in ["2", "3", "1", "off"] {
                    let revision = submit(&mut sim.rt, &status).unwrap().int_field("revision").unwrap();
                    let mut request = Json::object()
                        .set("action", Json::str(if value == "off" { "RISK_DISABLE" } else { "RISK_SET" }))
                        .set("command_id", Json::str(format!("{scope}-{metric}-{value}")))
                        .set("scope", Json::str(scope)).set("metric", Json::str(metric))
                        .set("reason", Json::str("本人核对")).set("expected_revision", Json::int(revision));
                    if value != "off" { request = request.set("value", Json::str(value)); }
                    if scope == "strategy:A" {
                        request = request.set("grant_id", Json::str("owner")).set("grant_generation", Json::int(1))
                            .set("financial_revision", Json::int(sim.rt.core().financial_revision() as i64));
                    }
                    let response = submit(&mut sim.rt, &request)
                        .unwrap_or_else(|e| panic!("{product:?} {scope} {metric} {value}: {e}"));
                    assert_eq!(response.str_field("status"), Ok("AWAITING_JOURNAL"));
                    let lookup = status.clone().set("reviewed_command", request.clone());
                    assert_eq!(submit(&mut sim.rt, &lookup).unwrap().str_field("status"), Ok("AWAITING_JOURNAL"));
                    settle_protected_desk(&mut sim, &mut Vec::new());
                    refresh_owner(&mut sim.rt, product);
                    for query in [&lookup, &request] {
                        assert_eq!(submit(&mut sim.rt, query).unwrap().str_field("status"), Ok("DURABLE"));
                    }
                    let after = submit(&mut sim.rt, &status).unwrap();
                    let state = after.get("policy").unwrap().get("state").unwrap();
                    if value == "off" { assert!(state.get(metric).is_none_or(|v| *v == Json::Null)); }
                    else if metric == "daily_loss" { assert_eq!(state.str_field(metric), Ok(value)); }
                    else { assert_eq!(state.int_field(metric), Ok(value.parse().unwrap())); }
                    assert!(sim.rt.core().capital().grant().unwrap().revoked);
                    assert!(sim.rt.core().capital().contracts().next().is_none());
                    assert_eq!(sim.rt.gateway.attempted_count(), 0);
                }
            }
        }
    }
}

#[test]
fn account_cash_review_creates_only_the_bound_book_after_confirmation() {
    for product in [Product::Spot, Product::PredictionClaim] {
        let mut sim = granted_live_owner(product);
        let desk = StrategyId::new("desk-tickets").unwrap();
        let before = sim.rt.core().spendable_cash(&desk).unwrap();
        let command = reviewed_desk_activation(&sim.rt);
        let contract = command.get("contract").unwrap();
        let with_task = |task| {
            let definition = contract.get("definition").unwrap().clone()
                .set("shared_quote_v1", Json::str("ACCOUNT_FREE"))
                .set("account_task_v1", Json::str(task));
            command.clone().set("contract", contract.clone()
                .set("config_digest", Json::str(Digest::of_json(&definition).hex()))
                .set("definition", definition))
        };
        assert!(capital::simulate_owner_apply(&mut sim.rt, &command, true, None).is_err());
        assert!(capital::simulate_owner_apply(&mut sim.rt, &with_task("other"), true, None).is_err());
        let row = with_task("desktop");
        let preview = capital::simulate_owner_apply(&mut sim.rt, &row, true, None).unwrap().unwrap();
        let review = Digest::parse_hex(preview.str_field("review_sha256").unwrap()).unwrap();
        assert!(sim.rt.core().capital().allocation("A").is_none());
        assert!(capital::simulate_owner_apply(&mut sim.rt, &row, false, None).is_err());
        assert!(capital::simulate_owner_apply(&mut sim.rt, &row, false, Some(review)).unwrap().is_none());
        assert!(sim.rt.core().pending_capital_receipt().is_some());
        sim.rt.stopped = true; // prevent spawning a Worker in the in-memory harness
        sim.rt.send_control = "PARENT_STOP";
        sim.ack();
        let receipt = capital::simulate_redelivery(&mut sim.rt, &row).unwrap().unwrap();
        assert_eq!(receipt.str_field("status"), Ok("DURABLE"));
        let core = sim.rt.core();
        assert_eq!(core.spendable_cash(&desk).unwrap(), before);
        assert_eq!(core.capital().allocations().count(), 1);
        assert_eq!(core.capital().allocation("A").unwrap().principal, Cash::ZERO);
        assert_eq!(sim.rt.gateway.attempted_count(), 0);
    }
}

#[test]
fn live_desk_contract_needs_a_separate_fresh_review_at_owner_apply() {
    for product in [Product::Spot, Product::PredictionClaim] {
        let mut sim = funded_live_owner(product);
        let refresh = |rt: &mut Runtime| refresh_owner(rt, product);
        let set = |rt: &Runtime, id: &str, revision, value: &str| cmd("RISK_SET")
            .set("command_id", Json::str(id)).set("scope", Json::str("strategy:A"))
            .set("financial_revision", Json::int(rt.core().financial_revision() as i64))
            .set("expected_revision", Json::int(revision)).set("reason", Json::str("bound draw"))
            .set("metric", Json::str("daily_loss")).set("value", Json::str(value));
        let submit = |rt: &mut Runtime, request: &Json| protection::loss::command(rt, "private-operator", None, request);
        let first = set(&sim.rt, "limit-a", 0, "2");
        let receipt = submit(&mut sim.rt, &first).unwrap();
        assert_eq!(receipt.str_field("status"), Ok("AWAITING_JOURNAL"));
        assert_desk_projection(&sim.rt, "DURABLE"); // unrelated risk event
        sim.ack();
        assert_eq!(submit(&mut sim.rt, &first).unwrap().str_field("status"), Ok("DURABLE"));
        // Valuation completion has its own durable journal acknowledgement.
        settle_protected_desk(&mut sim, &mut Vec::new());
        refresh(&mut sim.rt);
        let status = cmd("RISK_STATUS").set("scope", Json::str("strategy:A"));
        let revision = submit(&mut sim.rt, &status).unwrap().int_field("revision").unwrap();
        let loose = set(&sim.rt, "looser-a", revision, "3");
        assert!(protection::loss::command(&mut sim.rt, "local-operator", None, &loose).is_err());
        for field in ["financial_revision", "grant_generation", "expected_revision"] {
            assert!(submit(&mut sim.rt, &loose.clone().set(field, Json::int(999999))).is_err());
        }
        assert_eq!(submit(&mut sim.rt, &loose).unwrap().str_field("status"), Ok("AWAITING_JOURNAL"));
        sim.ack();
        settle_protected_desk(&mut sim, &mut Vec::new());
        refresh(&mut sim.rt);
        assert_eq!(submit(&mut sim.rt, &loose).unwrap().str_field("status"), Ok("DURABLE"));
        assert!(submit(&mut sim.rt, &loose.clone().set("value", Json::str("4"))).is_err());
        let after = submit(&mut sim.rt, &status).unwrap();
        assert_eq!(after.get("policy").unwrap().get("state").unwrap().str_field("daily_loss"), Ok("3"));
        let revision = after.int_field("revision").unwrap();
        let tight = set(&sim.rt, "tighter-a", revision, "1");
        let receipt = submit(&mut sim.rt, &tight).unwrap_or_else(|error|
            panic!("could not tighten {product:?}: {error}, {:?}", submit(&mut sim.rt, &status)));
        assert_eq!(receipt.str_field("status"), Ok("AWAITING_JOURNAL"));
        sim.ack();
        settle_protected_desk(&mut sim, &mut Vec::new());
        refresh(&mut sim.rt);
        let revision = sim.rt.core().financial_revision();
        let projection = |rt: &Runtime| capital::query(rt, "private-operator", &Json::object(), None)
            .get("capital").unwrap().clone();
        sim.rt.idle_revisions = Some((revision - 2, revision - 1));
        assert!(projection(&sim.rt).get("idle_from_revision").is_none());
        sim.rt.idle_revisions = Some((revision - 1, revision));
        let row = projection(&sim.rt);
        assert_eq!(row.int_field("idle_from_revision").unwrap(), (revision - 1) as i64);
        assert!(row.get("source_balance").unwrap().get("idle_from_revision").is_none());
        let command = reviewed_desk_activation(&sim.rt);
        let preview = capital::simulate_owner_apply(&mut sim.rt, &command, true, None).unwrap().unwrap();
        assert_eq!(preview.int_field("idle_from_revision").unwrap(), (revision - 1) as i64);
        sim.rt.idle_revisions = None;
        assert!(capital::simulate_redelivery(&mut sim.rt, &command).is_err());
        let preflight = |rt: &mut Runtime| {
            let result = capital::simulate_owner_apply(rt, &command, true, None).unwrap().unwrap();
            assert_eq!(result.str_field("status"), Ok("PREFLIGHTED"));
            Digest::parse_hex(result.str_field("review_sha256").unwrap()).unwrap()
        };
        let id = StrategyId::new("A").unwrap();
        assert!(sim.rt.config.manual_orders_authorized());
        assert!(sim.rt.config.execution_authorizations.is_empty());
        assert_eq!(sim.rt.config.required_components(), ["journal", "service", "reader"]);
        let domain = trusted_domain_config(&sim.rt.config).unwrap();
        let [manual] = domain.authorizations.as_slice() else { panic!("opening owner changed"); };
        assert_eq!(manual.strategy.as_str(), "desk-tickets");
        assert!(!manual.permits(product, &InstrumentId::new(&sim.rt.config.instrument).unwrap()));
        // A funded account still has no strategy execution grant. Neither
        // a reserved owner nor a scoped restart may borrow the manual grant.
        let changed = |key, value| command.clone().set("contract",
            command.get("contract").unwrap().clone().set(key, value));
        let spoof = changed("strategy_id", Json::str("desk-tickets"));
        assert!(capital::simulate_owner_apply(&mut sim.rt, &spoof, true, None).is_err());
        sim.rt.send_control = "SCOPED_RESTART_AUTHORIZED";
        assert!(capital::simulate_owner_apply(&mut sim.rt, &command, true, None).is_err());
        sim.rt.send_control = "AUTHORIZED";
        let expired = preflight(&mut sim.rt);
        capital::expire_test_preflights(&mut sim.rt);
        assert!(capital::simulate_owner_apply(&mut sim.rt, &command, false, Some(expired)).is_err());
        let stale = preflight(&mut sim.rt);
        let latest = preflight(&mut sim.rt);
        let later = changed("expires_at_ms", Json::int(command.get("contract").unwrap()
            .int_field("expires_at_ms").unwrap() + 1));
        assert!(capital::simulate_owner_apply(&mut sim.rt, &later, false, Some(latest)).is_err());
        assert!(capital::simulate_owner_apply(&mut sim.rt, &command, false, Some(stale)).is_err());
        assert!(sim.rt.core().capital().contracts().next().is_none());
        assert!(capital::simulate_owner_apply(&mut sim.rt, &command, false, Some(latest)).unwrap().is_none());
        assert!(sim.rt.core().pending_capital_receipt().is_some());
        let attempts = capital::WORKER_LAUNCH_ATTEMPTS.get();
        sim.rt.stopped = true;
        sim.rt.send_control = "PARENT_STOP";
        sim.ack();
        assert!(sim.rt.core().capital().confirmed_contract(&id).is_some());
        assert!(sim.rt.core().pending_capital_receipt().is_none());
        sim.rt.restore.epoch = 2;
        capital::restore_workers(&mut sim.rt);
        let receipt = capital::simulate_redelivery(&mut sim.rt, &command).unwrap().unwrap();
        assert_eq!(receipt.str_field("status"), Ok("DURABLE"));
        assert!(sim.wire.try_recv().is_err());
        assert_eq!(capital::WORKER_LAUNCH_ATTEMPTS.get(), attempts);
        assert_eq!(capital::worker_status(&sim.rt), Json::array(vec![]));
        assert!(!sim.rt.gateway.capital_lease_active(&id));
        assert_eq!(sim.rt.gateway.attempted_count(), 0);
    }
}

fn assert_desk_projection(rt: &Runtime, expected: &str) {
    let reply = capital::query(rt, "private-operator", &cmd("STATUS"), None);
    assert_eq!(reply.get("capital").unwrap().str_field("projection"), Ok(expected));
}

#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn expired_desk_worker_retires_without_erasing_history() {
    let (mut sim, _, _) = funded_desk();
    let row = desk_activation("A", "expiring");
    let definition = Json::object().set("instrument", Json::str(&sim.rt.config.instrument))
        .set("manifest", myrmeon_core::strategy::StrategyManifest::with_defaults("A").unwrap().to_json())
        .set("program", Json::object())
        .set("desk_limits_v2", Json::object().set("max_order", Json::str("10")));
    let contract = row.get("contract").unwrap().clone()
        .set("config_digest", Json::str(Digest::of_json(&definition).hex())).set("definition", definition);
    propose(&mut sim.rt, row.set("contract", contract));
    sim.ack();
    let id = StrategyId::new("A").unwrap();
    let expiry = sim.rt.core().capital().contract(&id).unwrap().expires_at_ms;
    capital::simulate_worker_row(&mut sim.rt, id.clone());
    capital::retire_expired_desk_workers(&mut sim.rt, expiry-1);
    assert_eq!(capital::worker_status(&sim.rt).as_array().unwrap().len(), 1);
    capital::retire_expired_desk_workers(&mut sim.rt, expiry);
    assert_eq!(capital::worker_status(&sim.rt), Json::array(vec![]));
    assert_eq!(sim.rt.core().capital().contract(&id).unwrap().contract_id, "expiring");
    assert!(sim.rt.core().capital().active_contract(&id, expiry - 1).is_none());
    assert_desk_projection(&sim.rt, "AWAITING_JOURNAL");
    let events = sim.ack_events();
    assert_desk_projection(&sim.rt, "DURABLE");
    assert_eq!(events.iter().filter(|e| e.payload.str_field("schema") == Ok("myrmeon-desk-contract-expired/1")).count(), 1);
    capital::retire_expired_desk_workers(&mut sim.rt, expiry + 1);
    assert_eq!(sim.rt.core().pending_event_count(), 0);
}

#[test]
fn grant_expiry_without_worker_or_contract_survives_rollback_replay_and_restart() {
    use myrmeon_core::capital::CapitalCommand;
    for product in [Product::Spot, Product::PredictionClaim] {
        for allocated in [false, true] {
            let (mut sim, opening, grant) = desk_setup_product(Mode::LiveControlled, product);
            propose(&mut sim.rt, grant);
            let mut log = sim.ack_events();
            if allocated {
                propose(&mut sim.rt, desk_allocation("80"));
                log.extend(sim.ack_events());
            }
            let expiry = sim.rt.core().capital().grant().unwrap().expires_at_ms.unwrap();
            let draw = if allocated {
                cmd("ADD_PRINCIPAL").set("allocation_id", Json::str("A")).set("amount", Json::str("1"))
            } else { desk_allocation("1") };
            let draw = CapitalCommand::from_json(&draw).unwrap();
            let wall = expiry - 1;
            sim.rt.core().preflight_capital_command(&draw, wall).unwrap();
            capital::retire_expired_desk_workers(&mut sim.rt, wall);
            assert!(sim.wire.try_recv().is_err());
            let checkpoint = sim.rt.core().to_state_json();
            capital::retire_expired_desk_workers(&mut sim.rt, expiry);
            assert_desk_projection(&sim.rt, "AWAITING_JOURNAL");
            let closed = sim.ack_events();
            assert_desk_projection(&sim.rt, "DURABLE");
            assert_eq!(closed.len(), 1);
            assert_eq!(closed[0].payload.str_field("schema"), Ok("myrmeon-grant-expired/1"));
            let mut resumed = EconomicCore::from_state_json(&checkpoint).unwrap();
            resumed.replay_events(&closed).unwrap();
            log.extend(closed);
            let mut replay = opening.clone();
            replay.replay_events(&log).unwrap();
            let restart = EconomicCore::from_state_json(&sim.rt.core().to_state_json()).unwrap();
            for state in [sim.rt.core(), &resumed, &replay, &restart] {
                assert_eq!(state.semantic_digest(), sim.rt.core().semantic_digest());
                assert!(state.capital().grant_expired());
                assert!(!state.capital().grant().unwrap().revoked);
                assert!(state.capital().confirmed_grant().is_none());
                assert!(state.preflight_capital_command(&draw, wall).is_err());
                if allocated {
                    let exit = cmd("EXIT_PRINCIPAL").set("allocation_id", Json::str("A"))
                        .set("amount", Json::str("80")).set("other_cash", Json::str("0"))
                        .set("financial_revision", Json::int(state.financial_revision() as i64))
                        .set("expires_at_ms", Json::int((wall + 1_000) as i64));
                    state.preflight_capital_command(&CapitalCommand::from_json(&exit).unwrap(), wall).unwrap();
                }
            }
            capital::retire_expired_desk_workers(&mut sim.rt, expiry + 1);
            assert!(sim.wire.try_recv().is_err());
        }
    }
}

#[test]
fn grant_renewal_retires_the_previous_worker_and_cannot_reuse_an_old_review() {
    use myrmeon_core::capital::{CapitalAction, CapitalCommand};
    let (mut sim, opening, mut log) = funded_desk();
    let strategy = StrategyId::new("A").unwrap();
    propose(&mut sim.rt, desk_activation("A", "before-renewal"));
    log.extend(sim.ack_events());
    capital::simulate_worker_row(&mut sim.rt, strategy.clone());
    let attempts = capital::WORKER_LAUNCH_ATTEMPTS.get();
    let now = capital::contract_now_ms(&sim.rt);
    let mut grant = sim.rt.core().capital().grant().unwrap().clone();
    grant.grant.generation += 1;
    *grant.expires_at_ms.as_mut().unwrap() += 10_000;
    let renewal = CapitalCommand { reviewed_replacement_digest: None, command_id: "renew-only".into(), action: CapitalAction::Authorize(grant) };
    propose(&mut sim.rt, renewal.to_json());
    log.extend(sim.ack_events());
    capital::retire_expired_desk_workers(&mut sim.rt, now);
    assert!(sim.rt.core().capital().active_contract(&strategy, now).is_none());
    assert_eq!(capital::worker_status(&sim.rt), Json::array(vec![]));
    let mut replay = opening;
    replay.replay_events(&log).unwrap();
    assert!(replay.capital().confirmed_contract(&strategy).is_none());
    assert!(replay.capital_command_receipt(&renewal).unwrap().is_some());
    assert_eq!(capital::WORKER_LAUNCH_ATTEMPTS.get(), attempts);
    assert!(!sim.rt.gateway.capital_lease_active(&strategy));
}

#[test]
fn desk_grant_clock_rollback_rejects_draw_but_preserves_reviewed_exit() {
    use myrmeon_core::capital::CapitalCommand;
    let (sim, _, _) = funded_desk();
    let core = sim.rt.core();
    let expiry = core.capital().grant().unwrap().expires_at_ms.unwrap();
    let wall = expiry - 1;
    let check = |row: Json, observed: u64| {
        let request = CapitalCommand::from_json(&row).unwrap();
        let now = capital::command_time_ms(&request, true, observed, wall);
        core.preflight_capital_command(&request, now)
    };
    let draw = cmd("ADD_PRINCIPAL").set("allocation_id", Json::str("A")).set("amount", Json::str("1"));
    check(draw.clone(), wall).unwrap();
    assert!(matches!(check(draw, expiry), Err(EconError::Conflict { what })
        if what.contains("capital grant expired")));
    let exit = cmd("EXIT_PRINCIPAL").set("allocation_id", Json::str("A")).set("amount", Json::str("80"))
        .set("other_cash", Json::str("0"))
        .set("financial_revision", Json::int(core.financial_revision() as i64))
        .set("expires_at_ms", Json::int((expiry + 1000) as i64));
    assert!(check(exit.clone(), wall).is_err());
    check(exit.clone(), expiry).unwrap();
    assert!(check(exit, expiry + 1000).is_err());
}

#[test]
fn live_desk_status_and_principal_only_require_the_original_verified_owner() {
    // Same in-memory gateway and verified-event boundary as the controlled
    // tests. No production adapter, credential store or socket is opened.
    let (mut sim, _, grant) = desk_setup(Mode::Live);
    let config = &mut sim.rt.config;
    config.execution_risk = Some(Json::object()
        .set("manual_operator", Json::str("private-operator"))
        .set("account_watch", Json::Bool(true)));
    config.recovery = Some(Json::object());
    config.opening_book = config.desktop_opening();
    config.live_config_digest = Some(Digest::of(b"service"));
    config.live_opening_digest = Some(Digest::of(b"opening"));
    config.binance.as_mut().unwrap().credential = crate::credentials::Reference::parse(
        &Json::object().set("credential_ref", Json::str("synthetic")).set("credential_revision", Json::int(1))
    ).unwrap();
    let binding = Digest::of(b"test credential revision");
    let status = |rt: &Runtime| capital::query(rt, "private-operator", &cmd("STATUS"), None);
    assert!(capital::query(&sim.rt, "other", &cmd("STATUS"), None).get("desk_binding").is_none());
    assert!(capital::simulate_redelivery(&mut sim.rt, &grant).is_err());
    observe(&mut sim.rt, "10000", Cash::ZERO);
    await_match(&mut sim.rt);
    let initial = status(&sim.rt);
    assert_eq!(initial.str_field("status"), Ok("UNBOUND"));
    assert_eq!(initial.str_field("desk_binding").unwrap(), binding.hex());
    let balance = initial.get("source_balance").unwrap();
    assert_eq!(balance.str_field("free"), Ok("5000"));
    assert_eq!(balance.bool_field("funding_evidence_ready"), Ok(true));
    assert_eq!(balance.bool_field("exit_evidence_ready"), Ok(false));
    let verified_owner = sim.rt.capital_owner.take();
    sim.rt.capital_owner = Some(capital::Owner::new(String::new(), mpsc::channel().0, false, None,
        Some(binding), None));
    assert_eq!(status(&sim.rt).get("source_balance").unwrap()
        .bool_field("funding_evidence_ready"), Ok(false));
    assert!(capital::simulate_redelivery(&mut sim.rt, &grant).is_err());
    sim.rt.capital_owner = verified_owner;
    assert!(capital::simulate_redelivery(&mut sim.rt, &grant.clone().set("max_reinvest_bps", Json::int(1))).is_err());
    assert!(capital::simulate_redelivery(&mut sim.rt, &grant).unwrap().is_none());
    sim.ack();
    observe(&mut sim.rt, "10000", Cash::ZERO);
    await_match(&mut sim.rt);
    let draw = desk_allocation("80").set("allow_additional_principal", Json::Bool(false));
    assert!(capital::simulate_redelivery(&mut sim.rt, &draw).is_err());
    assert!(capital::simulate_verified(&mut sim.rt, &draw, Some(&draw)).unwrap().is_none());
    sim.ack();
    let query = cmd("STATUS").set("desktop_commands", Json::array(vec![draw]));
    let reply = capital::query(&sim.rt, "private-operator", &query, None);
    assert_eq!(reply.str_field("desk_binding").unwrap(), binding.hex());
    assert_eq!(reply.get("receipts").unwrap().as_array().unwrap()[0].str_field("status"), Ok("DURABLE"));
    // A cannot receive later principal. Its outbound transfer does not
    // impose that restriction on B, which the task allows to receive more.
    for id in ["create-b", "top-up-b"] {
        observe(&mut sim.rt, "10000", Cash::ZERO);
        await_match(&mut sim.rt);
        let target = Json::object().set("allocation_id", Json::str("B"))
            .set("strategy_id", Json::str("B")).set("amount", Json::str("5"))
            .set("allow_additional_principal", Json::Bool(true));
        let split = cmd("SPLIT").set("command_id", Json::str(id))
            .set("source_allocation_id", Json::str("A")).set("allocations", Json::array(vec![target]));
        assert!(capital::simulate_verified(&mut sim.rt, &split, Some(&split)).unwrap().is_none());
        sim.ack();
    }
    let a = sim.rt.core().capital().allocation("A").unwrap();
    let b = sim.rt.core().capital().allocation("B").unwrap();
    assert!(!a.allow_additional_principal && b.allow_additional_principal);
    assert_eq!(a.principal, Cash::parse("70").unwrap());
    assert_eq!(b.principal, Cash::parse("10").unwrap());
    assert_eq!(sim.rt.core().capital().remaining_principal(), Some(Cash::parse("20").unwrap()));
    assert!(capital::simulate_redelivery(&mut sim.rt, &desk_activation("A", "denied")).unwrap_err().to_string()
        .contains("DESK_CAPITAL_ACTION_NOT_ENABLED"));
    for (actor, action) in [("other", "RISK_SET"), ("private-operator", "RISK_DELEGATE"),
        ("private-operator", "RISK_SELECT"), ("private-operator", "RISK_SET")] {
        let request = cmd(action).set("scope", Json::str("strategy:A"))
            .set("expected_revision", Json::int(0)).set("reason", Json::str("test"))
            .set("financial_revision", Json::int(sim.rt.core().financial_revision() as i64 + 1))
            .set("metric", Json::str("daily_loss")).set("value", Json::str("1"));
        assert!(protection::loss::command(&mut sim.rt, actor, None, &request)
            .unwrap_err().to_string().contains("RISK_AUTHORITY_OR_SCOPE"));
    }
    sim.rt.capital_owner = Some(capital::Owner::new(String::new(), mpsc::channel().0, true, None,
        Some(Digest::of(b"wrong revision")), None));
    assert!(status(&sim.rt).get("desk_binding").is_none());
    assert!(capital::simulate_redelivery(&mut sim.rt, &cmd("REVOKE")).is_err());
    assert!(sim.rt.core().capital().contracts().next().is_none());
    assert!(sim.wire.try_recv().is_err());
}

#[test]
fn retired_profit_commands_cannot_change_a_book_or_schedule_work() {
    let (mut sim, _, _) = funded_desk();
    let before = sim.rt.core().semantic_digest();
    for row in [
        cmd("SET_PROFIT_POLICY").set("allocation_id", Json::str("A"))
            .set("reinvest_bps", Json::int(10000)).set("period_ms", Json::int(1)),
        cmd("SETTLE_PROFIT").set("allocation_id", Json::str("A")),
    ] {
        assert!(capital::simulate_verified(&mut sim.rt, &row, Some(&row)).is_err());
    }
    capital::maintenance(&mut sim.rt);
    assert_eq!(sim.rt.core().semantic_digest(), before);
    assert!(sim.rt.core().pending_capital_receipt().is_none());
}

fn desk_return_replay(redeploy: bool) {
    use protection::loss::cash_reading;
    let (mut sim, opening, mut log) = funded_desk();
    let a = Some(StrategyId::new("A").unwrap());
    let (initial, reading) = cash_reading(&sim.rt, a.clone(), None).unwrap();
    assert_eq!(reading.str_field("equity"), Ok("80"));
    let (account, _) = cash_reading(&sim.rt, None, None).unwrap();
    propose(&mut sim.rt, cmd("RETURN_PRINCIPAL").set("allocation_id", Json::str("A"))
        .set("amount", Json::str("80")).set("other_cash", Json::str("0")));
    assert!(cash_reading(&sim.rt, a.clone(), Some(&initial)).is_err());
    log.extend(sim.ack_events());
    let (closed, empty) = cash_reading(&sim.rt, a.clone(), Some(&initial)).unwrap();
    assert_eq!(closed.bool_field("dormant"), Ok(true));
    assert_eq!(empty.str_field("equity"), Ok("0"));
    if redeploy {
        let checkpoint = sim.rt.core().to_state_json();
        let cut = log.len();
        let b = StrategyId::new("B").unwrap();
        propose(&mut sim.rt, desk_allocation("40").set("command_id", Json::str("allocate-b"))
            .set("strategy_id", Json::str("B")).set("allocation_id", Json::str("B")));
        log.extend(sim.ack_events());
        let (b_start, _) = cash_reading(&sim.rt, Some(b.clone()), None).unwrap();
        // Synthetic Core execution only, never route a Worker or an order.
        propose(&mut sim.rt, b_activation("after-return"));
        log.extend(sim.ack_events());
        log.extend(fill_b(&mut sim, 0, Side::Buy, "501"));
        let check_a = |rt: &Runtime| {
            let (state, reading) = cash_reading(rt, a.clone(), Some(&closed)).unwrap();
            assert_eq!(state.bool_field("dormant"), Ok(true));
            assert_eq!(reading.str_field("equity"), Ok("0"));
            assert_eq!(reading.str_field("net_daily_loss"), Ok("0"));
        };
        check_a(&sim.rt);
        log.extend(fill_b(&mut sim, 1, Side::Sell, "502"));
        let original = sim.rt.core().semantic_digest();
        let live = sim.rt.core().clone();
        for (mut restart, events) in [
            (opening.clone(), &log[..]),
            (EconomicCore::from_state_json(&checkpoint).unwrap(), &log[cut..]),
        ] {
            restart.replay_events(events).unwrap();
            assert_eq!(restart.semantic_digest(), original);
            *sim.rt.core_mut() = restart;
            check_a(&sim.rt);
            let (_, read_b) = cash_reading(&sim.rt, Some(b.clone()), Some(&b_start)).unwrap();
            assert_eq!(read_b.str_field("equity"), Ok("40"));
            let (_, total) = cash_reading(&sim.rt, None, Some(&account)).unwrap();
            assert_eq!(total.str_field("equity"), Ok("10000"));
            assert_eq!(total.str_field("net_daily_loss"), Ok("0"));
        }
        *sim.rt.core_mut() = live;
    }
    propose(&mut sim.rt, cmd("ADD_PRINCIPAL").set("allocation_id", Json::str("A")).set("amount", Json::str("20")));
    assert!(cash_reading(&sim.rt, a.clone(), Some(&closed)).is_err());
    log.extend(sim.ack_events());
    for _ in 0..2 {
        *sim.rt.core_mut() = opening.clone();
        sim.rt.core_mut().replay_events(&log).unwrap();
        let (active, read) = cash_reading(&sim.rt, a.clone(), Some(&closed)).unwrap();
        assert!(active.get("dormant").is_none());
        assert_eq!(read.str_field("equity"), Ok("20"));
        assert_eq!(read.str_field("unit_nav"), reading.str_field("unit_nav"));
        let (_, total) = cash_reading(&sim.rt, None, Some(&account)).unwrap();
        assert_eq!(total.str_field("equity"), Ok("10000"));
        assert_eq!(total.str_field("net_daily_loss"), Ok("0"));
    }
}

fn install_desk_bid(rt: &mut Runtime) {
    use myrmeon_core::event::{Level, MarketCut};
    let mono = rt.authority.now();
    let time = rt.visible_time(&mono, None);
    let instrument = InstrumentId::new("BTCUSDT").unwrap();
    let cut_ref = myrmeon_core::core::cut_ref("desk-price", time.ticks_ns as u64, &rt.timeline).unwrap();
    rt.execution_books.insert(instrument.clone(), MarketCut {
        venue: VenueId::new(&rt.config.venue_name).unwrap(),
        instrument,
        cut_ref,
        bids: vec![Level { price: Price::parse("100").unwrap(), qty: Qty::parse("1").unwrap() }],
        asks: vec![Level { price: Price::parse("101").unwrap(), qty: Qty::parse("1").unwrap() }],
        last_price: Some(Price::parse("100").unwrap()),
    });
}

fn settle_protected_desk(sim: &mut Sim, log: &mut Vec<DomainEvent>) {
    // A confirmed capital posting may itself cause a valuation journal append.
    for _ in 0..4 {
        if sim.rt.journal.pending_events() == 0 {
            protection::tick(&mut sim.rt);
            if sim.rt.journal.pending_events() == 0 {
                return;
            }
        }
        log.extend(sim.ack_events());
    }
    panic!("desk journal did not settle");
}

fn replay_protected_desk(previous: &Sim, opening: &EconomicCore, log: &[DomainEvent]) -> Sim {
    let mut replay = opening.clone();
    replay.replay_events(log).unwrap();
    assert_eq!(replay.semantic_digest(), previous.rt.core().semantic_digest());
    assert_eq!(replay.desk_evidence_clear(), previous.rt.core().desk_evidence_clear());
    restart_protected_desk(previous, &replay, log.last().unwrap())
}

fn restart_protected_desk(previous: &Sim, replay: &EconomicCore, last: &DomainEvent) -> Sim {
    restart_protected_at(previous, replay, last, "100")
}

fn restart_protected_at(previous: &Sim, replay: &EconomicCore, last: &DomainEvent, bid: &str) -> Sim {
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    sim.rt.config.allocations = previous.rt.config.allocations.clone();
    sim.rt.config.execution_authorizations.clear();
    sim.rt.config.execution_risk = previous.rt.config.execution_risk.clone();
    sim.rt.capital_owner = Some(capital::Owner::new(String::new(), mpsc::channel().0, true, None,
        Some(Digest::of(b"test credential revision")), None));
    // Rebuild derived evidence from persisted rows on cold start.
    let restored = EconomicCore::from_state_json(&replay.to_state_json()).unwrap();
    assert_eq!(restored.semantic_digest(), replay.semantic_digest());
    assert_eq!(restored.desk_evidence_clear(), replay.desk_evidence_clear());
    *sim.rt.core_mut() = restored;
    sim.rt.journal.resume_from_durable(last.sequence, last.event_id).unwrap();
    install_desk_bid(&mut sim.rt);
    sim.rt.execution_books.get_mut(&InstrumentId::new("BTCUSDT").unwrap()).unwrap()
        .bids[0].price = Price::parse(bid).unwrap();
    protection::init(&mut sim.rt, None).unwrap();
    sim
}

fn desk_exit_request(split: bool, amount: &str, half: &str) -> Json {
    let leg = |id| Json::object().set("allocation_id", Json::str(id))
        .set("strategy_id", Json::str(id)).set("amount", Json::str(half))
        .set("allow_additional_principal", Json::Bool(true));
    if split {
        cmd("SPLIT").set("source_allocation_id", Json::str("A"))
            .set("allocations", Json::array(vec![leg("B"), leg("C")]))
    } else {
        cmd("RETURN_PRINCIPAL").set("allocation_id", Json::str("A"))
            .set("amount", Json::str(amount)).set("other_cash", Json::str("0"))
    }
}

fn protected_desk_status(rt: &mut Runtime, scope: &str) -> Json {
    protection::loss::command(rt, "operator", None, &Json::object()
        .set("action", Json::str("RISK_STATUS")).set("scope", Json::str(scope))).unwrap()
}

fn check_desk_loss(rt: &mut Runtime, equity: &str, locked: bool) {
    let account = protected_desk_status(rt, "account");
    let total = account.get("policy").unwrap().get("valuation").unwrap();
    assert_eq!(total.str_field("equity"), Ok("9999.992"));
    assert_eq!(total.str_field("net_daily_loss"), Ok("0.008"));
    let status = protected_desk_status(rt, "strategy:A");
    let policy = status.get("policy").unwrap();
    assert_eq!(policy.bool_field("valuation_fresh"), Ok(true), "{policy:?}");
    assert_eq!(policy.bool_field("durable"), Ok(true));
    assert_eq!(policy.bool_field("loss_latched"), Ok(locked));
    assert_eq!(policy.bool_field("restricted"), Ok(locked));
    let reading = policy.get("valuation").unwrap();
    assert_eq!(reading.str_field("equity"), Ok(equity));
    assert_eq!(reading.str_field("net_daily_loss"), Ok("0.008"));
    assert_eq!(reading.int_field("drawdown_bps"), Ok(1));
    assert_eq!(reading.str_field("unit_nav"), Ok("0.9999"));
    let record = rt.core().risk_record("loss/strategy:A").unwrap().get("value").unwrap();
    assert_eq!(record.get("dormant").is_some(), equity == "0");
    assert_eq!(record.get("trigger").is_some(), locked);
    assert!(rt.core().risk_record("valuation-complete").unwrap().uint_field::<u64>("sequence").unwrap()
        >= rt.core().pnl_cut());
    assert_eq!(protection::loss::funding_allowed(rt, &StrategyId::new("A").unwrap()), !locked);
}

#[test]
fn revolving_exit_with_loss_replays_protection_and_requires_flat_inventory() {
    exercise_protected_exit(false, None);
    exercise_protected_exit(true, None);
}

#[test]
fn desk_exit_stays_restricted_at_daily_or_drawdown_threshold_after_replay() {
    for trigger in ["DAILY_LOSS", "DRAWDOWN"] {
        exercise_protected_exit(false, Some(trigger));
        exercise_protected_exit(true, Some(trigger));
    }
}

fn exercise_protected_exit(split: bool, trigger: Option<&str>) {
    use myrmeon_core::capital::{CapitalCommand, CapitalSubmission};
    let locked = trigger.is_some();
    let (mut sim, opening, mut log) = funded_desk();
    sim.rt.config.execution_risk = Some(Json::object().set("policies", Json::array(vec![Json::object()
        .set("scope", Json::str("strategy:A"))
        .set("daily_loss", Json::str(if trigger == Some("DAILY_LOSS") { "0.008" } else { "1" }))
        .set("drawdown_bps", Json::int(if trigger == Some("DRAWDOWN") { 1 } else { 2 })),
        Json::object().set("scope", Json::str("account")).set("daily_loss", Json::str("1"))])));
    install_desk_bid(&mut sim.rt);
    protection::init(&mut sim.rt, None).unwrap();
    settle_protected_desk(&mut sim, &mut log);
    propose(&mut sim.rt, desk_activation("A", "before-exit").set("command_id", Json::str("activate-a")));
    settle_protected_desk(&mut sim, &mut log);
    log.extend(desk_fill(&mut sim, "A", 0, Side::Buy, "701", "0"));
    settle_protected_desk(&mut sim, &mut log);
    let status = protected_desk_status(&mut sim.rt, "strategy:A");
    assert_eq!(status.get("policy").unwrap().bool_field("valuation_fresh"), Ok(true));
    let row = desk_exit_request(split, "79.992", "39.996");
    // Use the same post-contract timestamp before and after settling the inventory.
    let after = (jsonutil::now_ns() / 1_000_000 + 31000) as u64;
    let exit = |rt: &mut Runtime| {
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        rt.core_mut().propose_capital_command(&CapitalCommand::from_json(&row).unwrap(),
            after, &logical, &mono)
    };
    let before = sim.rt.core().semantic_digest();
    assert!(matches!(exit(&mut sim.rt), Err(EconError::Conflict { what })
        if what.contains("settlement responsibility")));
    assert_eq!(sim.rt.core().semantic_digest(), before);
    log.extend(desk_fill(&mut sim, "A", 1, Side::Sell, "702", "0.008"));
    settle_protected_desk(&mut sim, &mut log);
    check_desk_loss(&mut sim.rt, "79.992", locked);
    if locked {
        let mut restart = replay_protected_desk(&sim, &opening, &log);
        for rt in [&mut sim.rt, &mut restart.rt] {
            check_desk_loss(rt, "79.992", true);
            assert_eq!(rt.core().risk_record("loss/strategy:A").unwrap()
                .get("value").unwrap().str_field("trigger").ok(), trigger);
            let before = rt.core().semantic_digest();
            assert!(exit(rt).is_err());
            assert_eq!(rt.core().semantic_digest(), before);
        }
        let metric = if trigger == Some("DAILY_LOSS") { "daily_loss" } else { "drawdown_bps" };
        for action in ["RISK_SET", "RISK_DISABLE", "RISK_RESUME"] {
            let prior = protected_desk_status(&mut sim.rt, "strategy:A");
            let mut request = cmd(action).set("scope", Json::str("strategy:A"))
                .set("reason", Json::str("operator review"))
                .set("financial_revision", Json::int(sim.rt.core().financial_revision() as i64))
                .set("expected_revision", prior.get("revision").unwrap().clone());
            if action != "RISK_RESUME" { request = request.set("metric", Json::str(metric)); }
            if action == "RISK_SET" { request = request.set("value", Json::str("3")); }
            let receipt = protection::loss::command(&mut sim.rt, "private-operator", None, &request).unwrap();
            assert_eq!(receipt.str_field("status"), Ok("AWAITING_JOURNAL"));
            settle_protected_desk(&mut sim, &mut log);
            check_desk_loss(&mut sim.rt, "79.992", action != "RISK_RESUME");
            let mut restored = replay_protected_desk(&sim, &opening, &log);
            check_desk_loss(&mut restored.rt, "79.992", action != "RISK_RESUME");
        }
        return;
    }
    assert!(matches!(exit(&mut sim.rt).unwrap(), CapitalSubmission::Pending(_)));
    flush_core_events(&mut sim.rt);
    assert!(sim.rt.core().pending_capital_receipt().is_some());
    assert!(!sim.rt.core().verified_revolving_cash(&StrategyId::new("A").unwrap()).unwrap());
    // The exit itself is durable. Its valuation is still in flight. B has no
    // local policy, so this check specifically exercises the global cut.
    log.extend(sim.ack_events());
    assert!(sim.rt.core().pending_capital_receipt().is_none());
    let marker = sim.rt.core().risk_record("valuation-complete").unwrap()
        .uint_field::<u64>("sequence").unwrap();
    assert!(marker > sim.rt.journal.durable_prefix());
    let b = StrategyId::new("B").unwrap();
    assert!(!protection::loss::funding_allowed(&sim.rt, &b));
    // Crash after only the capital event made it to disk. A fresh price
    // on restart cannot replace the missing pre-crash valuation.
    let mut prefix = opening.clone();
    prefix.replay_events(&log).unwrap();
    assert!(!prefix.desk_evidence_clear());
    let mut crashed = restart_protected_desk(&sim, &prefix, log.last().unwrap());
    settle_protected_desk(&mut crashed, &mut log.clone());
    assert!(!crashed.rt.core().desk_evidence_clear());
    assert!(!protection::loss::funding_allowed(&crashed.rt, &b));
    let lost = crashed.rt.core().risk_record("loss/strategy:A").unwrap().get("value").unwrap();
    assert_eq!(lost.str_field("trigger"), Ok("INCOMPLETE_RISK_PREFIX"));
    settle_protected_desk(&mut sim, &mut log);
    assert!(marker <= sim.rt.journal.durable_prefix());
    assert!(protection::loss::funding_allowed(&sim.rt, &b));
    check_desk_loss(&mut sim.rt, "0", false);
    if !split {
        propose(&mut sim.rt, cmd("ALLOCATE").set("command_id", Json::str("allocate-b"))
            .set("task_id", Json::str("desktop")).set("strategy_id", Json::str("B"))
            .set("allocation_id", Json::str("B")).set("amount", Json::str("40"))
            .set("allow_additional_principal", Json::Bool(true)));
        settle_protected_desk(&mut sim, &mut log);
    }
    // Add B through the normal operator command, including its durable receipt.
    let set_b = Json::object().set("action", Json::str("RISK_SET"))
        .set("command_id", Json::str("protect-b")).set("scope", Json::str("strategy:B"))
        .set("expected_revision", Json::int(0)).set("reason", Json::str("rotation"))
        .set("metric", Json::str("daily_loss")).set("value", Json::str("1"));
    protection::loss::command(&mut sim.rt, "operator", None, &set_b).unwrap();
    settle_protected_desk(&mut sim, &mut log);
    let verify_b = |rt: &mut Runtime| {
        let status = protected_desk_status(rt, "strategy:B");
        let policy = status.get("policy").unwrap();
        assert_eq!(policy.bool_field("valuation_fresh"), Ok(true));
        assert_eq!(policy.bool_field("restricted"), Ok(false));
        let mark = policy.get("valuation").unwrap();
        assert_eq!(mark.str_field("equity"), Ok(if split { "39.996" } else { "40" }));
        assert_eq!(mark.str_field("net_daily_loss"), Ok("0"));
    };
    verify_b(&mut sim.rt);
    propose(&mut sim.rt, b_activation("after-exit"));
    settle_protected_desk(&mut sim, &mut log);
    let before_fill = sim.rt.core().pnl_cut();
    log.extend(fill_b(&mut sim, 2, Side::Buy, "703"));
    settle_protected_desk(&mut sim, &mut log);
    assert!(sim.rt.core().pnl_cut() > before_fill);
    verify_b(&mut sim.rt);
    check_desk_loss(&mut sim.rt, "0", false);
    let mut restart = replay_protected_desk(&sim, &opening, &log);
    check_desk_loss(&mut restart.rt, "0", false);
    verify_b(&mut restart.rt);
    let retry = protection::loss::command(&mut restart.rt, "operator", None, &set_b).unwrap();
    assert_eq!(retry.str_field("status"), Ok("DURABLE"));
    assert_eq!(restart.rt.core().ledger().strategy(&StrategyId::new("B").unwrap()).unwrap()
        .assets.balance(&AssetId::new("USDT").unwrap()).free,
        Cash::parse(if split { "29.996" } else { "30" }).unwrap());
    propose(&mut restart.rt, cmd("ADD_PRINCIPAL").set("allocation_id", Json::str("A"))
        .set("amount", Json::str("19.998")));
    settle_protected_desk(&mut restart, &mut log);
    check_desk_loss(&mut restart.rt, "19.998", false);
    let mut again = replay_protected_desk(&restart, &opening, &log);
    check_desk_loss(&mut again.rt, "19.998", false);
    verify_b(&mut again.rt);
}

#[test]
fn desk_exit_stays_available_with_statistics_only_and_no_unsettled_inventory() {
    for split in [false, true] {
        let (mut sim, opening, mut log) = funded_desk();
        sim.rt.config.execution_risk = Some(Json::object().set("statistics", Json::Bool(true)));
        protection::init(&mut sim.rt, None).unwrap();
        settle_protected_desk(&mut sim, &mut log);
        assert!(sim.rt.core().risk_record("loss/account").is_some());
        let mut restart = replay_protected_desk(&sim, &opening, &log);
        let excess = myrmeon_core::capital::CapitalCommand::from_json(
            &desk_exit_request(split, "82", "41")).unwrap();
        let mono = restart.rt.authority.now();
        let logical = restart.rt.visible_time(&mono, None);
        let before = restart.rt.core().semantic_digest();
        assert!(restart.rt.core_mut().propose_capital_command(&excess,
            (jsonutil::now_ns() / 1_000_000) as u64, &logical, &mono).is_err());
        assert_eq!(restart.rt.core().semantic_digest(), before);
        propose(&mut restart.rt, desk_exit_request(split, "80", "40"));
        settle_protected_desk(&mut restart, &mut log);
        let mut again = replay_protected_desk(&restart, &opening, &log);
        let status = protected_desk_status(&mut again.rt, "account");
        let policy = status.get("policy").unwrap();
        assert_eq!(policy.bool_field("loss_latched"), Ok(false));
        let reading = policy.get("valuation").unwrap();
        assert_eq!(reading.str_field("equity"), Ok("10000"));
        assert_eq!(reading.str_field("net_daily_loss"), Ok("0"));
        assert!(again.rt.core().verified_revolving_cash(&StrategyId::new("A").unwrap()).unwrap());
    }
}

#[test]
fn desk_exit_after_enabling_protection_over_statistics_uses_existing_basis() {
    let (mut sim, opening, mut log) = funded_desk();
    sim.rt.config.execution_risk = Some(Json::object().set("statistics", Json::Bool(true)));
    protection::init(&mut sim.rt, None).unwrap();
    settle_protected_desk(&mut sim, &mut log);
    let prior = sim.rt.core().risk_record("loss/account").unwrap().get("value").unwrap().clone();
    sim.rt.config.execution_risk = Some(Json::object().set("policies", Json::array(vec![
        Json::object().set("scope", Json::str("account")).set("daily_loss", Json::str("1"))
    ])));
    let mut restart = replay_protected_desk(&sim, &opening, &log);
    settle_protected_desk(&mut restart, &mut log);
    let current = restart.rt.core().risk_record("loss/account").unwrap().get("value").unwrap();
    for key in ["start_ns", "flow", "high_water", "units", "day_open", "time_ns"] {
        assert_eq!(current.get(key), prior.get(key));
    }
    assert_eq!(current.str_field("daily_loss"), Ok("1"));
    assert!(current.get("reading").is_some());
    assert!(restart.rt.core().desk_evidence_clear());
    propose(&mut restart.rt, desk_exit_request(false, "80", "40"));
    settle_protected_desk(&mut restart, &mut log);
    let again = replay_protected_desk(&restart, &opening, &log);
    assert!(again.rt.core().verified_revolving_cash(&StrategyId::new("A").unwrap()).unwrap());
}

#[test]
fn full_split_zero_source_does_not_stall_valuation_after_replay() {
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    let mut log = sim_grant(&mut sim, true);
    let book = |id: &str, amount: &str| Json::object().set("allocation_id", Json::str(id))
        .set("strategy_id", Json::str(id)).set("amount", Json::str(amount))
        .set("allow_additional_principal", Json::Bool(true));
    propose(&mut sim.rt, cmd("ALLOCATE").set("strategy_id", Json::str("A"))
        .set("allocation_id", Json::str("A")).set("task_id", Json::str("desktop"))
        .set("amount", Json::str("80")).set("allow_additional_principal", Json::Bool(true)));
    log.extend(sim.ack_events());
    let policies = Json::object().set("policies", Json::array(vec![Json::object()
        .set("scope", Json::str("strategy:A")).set("daily_loss", Json::str("10"))]));
    sim.rt.config.execution_risk = Some(policies.clone());
    protection::init(&mut sim.rt, None).unwrap();
    let a = StrategyId::new("A").unwrap();
    assert!(!protection::loss::funding_allowed(&sim.rt, &a));
    log.extend(sim.ack_events());
    protection::tick(&mut sim.rt);
    assert!(protection::loss::funding_allowed(&sim.rt, &a));
    propose(&mut sim.rt, cmd("SPLIT").set("source_allocation_id", Json::str("A"))
        .set("allocations", Json::array(vec![book("B", "40"), book("C", "40")])));
    log.extend(sim.ack_events());
    let check = |rt: &mut Runtime, equity: &str| {
        let status = protection::loss::command(rt, "operator", None, &Json::object()
            .set("action", Json::str("RISK_STATUS")).set("scope", Json::str("strategy:A"))).unwrap();
        let policy = status.get("policy").unwrap();
        assert_eq!(policy.bool_field("valuation_fresh"), Ok(true));
        assert_eq!(policy.bool_field("loss_latched"), Ok(false));
        assert_eq!(policy.get("valuation").unwrap().str_field("equity"), Ok(equity));
        assert!(rt.core().risk_record("valuation-complete").unwrap().uint_field::<u64>("sequence").unwrap()
            >= rt.core().pnl_cut());
    };
    check(&mut sim.rt, "0");
    let activation = b_activation("after-split");
    propose(&mut sim.rt, activation.clone());
    log.extend(sim.ack_events());
    let before = sim.rt.core().semantic_digest();
    let launches = capital::WORKER_LAUNCH_ATTEMPTS.get();
    for _ in 0..2 {
        let result = capital::simulate_redelivery(&mut sim.rt, &activation).unwrap().unwrap();
        assert_eq!(result.str_field("status"), Ok("DURABLE"));
        assert_eq!(sim.rt.core().semantic_digest(), before);
        assert!(capital::worker_pid(&sim.rt, &StrategyId::new("B").unwrap()).is_none());
        assert_eq!(capital::WORKER_LAUNCH_ATTEMPTS.get(), launches);
        assert!(sim.wire.try_recv().is_err());
    }
    log.extend(fill_b(&mut sim, 0, Side::Buy, "482"));
    check(&mut sim.rt, "0");
    let mut restart = Sim::product_fixture(Product::Spot, false, None, false);
    restart.rt.core_mut().replay_events(&log).unwrap();
    assert_eq!(restart.rt.core().ledger().strategy(&StrategyId::new("B").unwrap()).unwrap().assets
        .balance(&AssetId::new("USDT").unwrap()).free, Cash::parse("30").unwrap());
    restart.rt.config.execution_risk = Some(policies);
    protection::init(&mut restart.rt, None).unwrap();
    check(&mut restart.rt, "0");
    propose(&mut sim.rt, cmd("ADD_PRINCIPAL").set("allocation_id", Json::str("A"))
        .set("amount", Json::str("20")));
    sim.ack();
    check(&mut sim.rt, "20");
}

#[test]
fn offline_close_recovery_installs_activation_before_trade_once_across_restart() {
    use crate::recovery::{RecoveryKernel, reconcile_observed_evidence};
    use myrmeon_core::perp::PositionSide;
    use myrmeon_core::perp_execution::PerpExecutionPolicy;
    use myrmeon_core::simulation::VenueTrade;
    let mut sim = Sim::product_fixture(Product::Perpetual, false, None, true);
    let strategy = strategy_of(&sim.rt.config);
    let instrument = InstrumentId::new("BTCUSDT").unwrap();
    sim.rt.core_mut().install_perp_execution_policies(vec![PerpExecutionPolicy {
        strategy: strategy.clone(), instrument: instrument.clone(), authority_ref: "sim-long-only".into(),
        estimate_opening: false, close_sides: vec![PositionSide::Long],
    }]).unwrap();
    let opening = binance_limit(&sim.rt, 0, Side::Buy, "1", false);
    let entry = admit_exit(&mut sim.rt, &opening);
    binance_fill(&mut sim, &entry.submission_refs()[0], "120");
    let mut stop = binance_limit(&sim.rt, 1, Side::Sell, "1", false);
    let Action::PlaceNative { qty, native_order, .. } = &mut stop.actions[0] else { unreachable!() };
    *qty = Qty::ZERO;
    *native_order = NativeOrder { order_type: "STOP_MARKET".into(), close_position: Some(true),
        trigger_price: Some(Price::parse("97").unwrap()), ..Default::default() };
    let admitted = admit_exit(&mut sim.rt, &stop);
    assert_eq!(admitted.receipt.disposition, Disposition::Accepted, "{:?}", admitted.receipt);
    let parent = accept_identified(&mut sim.rt, &admitted.submission_refs()[0], "algo:88");
    let image = sim.rt.core().to_state_json();
    let mut core = EconomicCore::from_state_json(&image).unwrap();
    let qty = Qty::parse("1").unwrap();
    let child = VenueReport { qty, price: Price::ZERO, provenance: "binance:close-child".into(), ..parent.clone() };
    let mono = sim.rt.authority.now();
    let logical = sim.rt.visible_time(&mono, None);
    let mut wrong = child.clone();
    wrong.venue_order_id = "algo:89".into();
    assert!(core.reconcile_close_activation(&wrong, &logical, &mono).is_err());
    assert_eq!(core.to_state_json(), image);
    let trade = VenueTrade {
        claim_position: None,
        gross_quote: None, instrument: Some(instrument.clone()), fee_asset: Some(child.fee_asset.clone()),
        venue_order_id: child.venue_order_id.clone(), client_order_id: child.client_order_id.clone(),
        native_trade_id: "121".into(), side: Side::Sell, qty, price: Price::parse("96").unwrap(),
        fee: Cash::parse("0.07").unwrap(), at_ns: logical.ticks_ns,
    };
    for expected in [1, 0] {
        core.reconcile_close_activation(&child, &logical, &mono).unwrap();
        let outcome = reconcile_observed_evidence(&mut core, std::slice::from_ref(&trade), &[],
            &logical.timeline_id, &mono.boot_namespace, logical.ticks_ns, mono.ticks_ns).unwrap();
        assert_eq!(outcome.installed_fills.len(), expected);
        assert!(outcome.unresolved_fills.is_empty());
        assert!(core.perp().position(&strategy, &instrument).unwrap().is_flat());
        assert_eq!(core.ledger().strategy(&strategy).unwrap().fees_paid, trade.fee);
        core = EconomicCore::from_state_json(&core.to_state_json()).unwrap();
    }
}

#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn protected_personal_sale_requires_available_inventory_and_durable_reduction() {
    let held = Cash::parse("6").unwrap();
    let mut sim = Sim::fixture(false, Some((held, held)), true);
    let rt = &mut sim.rt;
    rt.config.allocations[0].0 = "desk-tickets".into();
    rt.config.inventory[0].0 = "desk-tickets".into();
    rt.config.execution_authorizations.clear();
    rt.config.execution_risk = Some(Json::object()
        .set("manual_operator", Json::str("private-operator"))
        .set("account_watch", Json::Bool(true)));
    rt.config.recovery = Some(Json::object());
    rt.config.capital_fixture = Some((Digest::of(b"personal-reduction"), sim._scratch.0.clone()));
    rt.config.opening_book = rt.config.desktop_opening();
    let (domains, mut lanes, _) = install_lanes(std::slice::from_ref(&rt.config)).unwrap();
    rt.domains = domains;
    rt.risk_domain = lanes.pop().unwrap();
    rt.gateway.authorize_strategy("desk-tickets");
    observe_with_cut(rt, "10000", held);
    await_match(rt);
    let owner = strategy_of(&rt.config);
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let id = "personal-reduction";
    let request = Json::parse(r#"{"schema":"myrmeon-order-request/2","request_id":"personal-reduction","account_scope":"synthetic","book":"personal","origin":"PERSONAL","authorization_generation":1,"policy_version":1,"wait_policy":"UNTIL_DEADLINE","order":{"venue":"polymarket","product":"PREDICTION_CLAIM","instrument":"synthetic-outcome","side":"SELL","order_type":"GTC","quantity_kind":"SHARES","quantity":"6","price":"0.5","fee_upper_bps":1000}}"#).unwrap()
        .set("deadline_ns", Json::str((logical.ticks_ns+30_000_000_000).to_string()));
    rt.protection.restrict_to_reductions(&rt.gateway, owner.clone());
    let row = Json::object().set("state", Json::str("REDUCING")).set("strategy", Json::str(owner.as_str()));
    rt.core_mut().change_risk("manual-reducing", 0, "local-operator", "REDUCE_ONLY", None, row, &logical, &mono).unwrap();
    flush_core_events(rt);
    assert_eq!(protection::inventory_terms_deny(rt, &request), Some("REDUCTION_NOT_RELEASED"));
    sim.ack();
    let rt = &mut sim.rt;
    assert_eq!(protection::inventory_terms_deny(rt, &request), None);
    for (key, value) in [("quantity", "7"), ("side", "BUY")] {
        let other = request.clone().set("order", request.get("order").unwrap().clone().set(key, Json::str(value)));
        assert_eq!(protection::inventory_terms_deny(rt, &other), Some("REDUCE_ONLY"));
    }
    let confirmation = Json::object().set("request_id", Json::str(id))
        .set("terms_sha256", Json::str(Digest::of_json(&request).hex()));
    rt.core_mut().submit_personal_request(&request, &confirmation, &logical, &mono).unwrap();
    let order = rt.core_mut().admit_personal_request(id, &owner, 1, Price::parse("0.5").unwrap(),
        &BTreeMap::new(), &logical, &mono).unwrap().unwrap();
    assert_eq!(protection::inventory_terms_deny(rt, &request), Some("REDUCE_ONLY"));
    personal_gateway::enqueue(rt, id, order.clone(), None).unwrap();
    flush_core_events(rt);
    personal_gateway::release_confirmed(rt);
    assert_eq!(rt.gateway.attempted_count(), 0);
    sim.ack();
    assert_eq!(sim.cancels.recv_timeout(Duration::from_secs(3)).unwrap(), "simulated-placement");
    personal_gateway::release_confirmed(&mut sim.rt);
    assert!(personal_gateway::enqueue(&mut sim.rt, id, order, None).is_err());
    assert_eq!(sim.rt.gateway.attempted_count(), 1);
}


#[test]
#[cfg(feature = "capital-controlled-fixtures")]
fn g2_bridge_replacement_digest_matches_native_status_and_fences_late_closure() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    use myrmeon_core::capital::CapitalCommand;
    let Some(python) = std::env::var_os("MYRMEON_TEST_PYTHON") else {
        eprintln!("SKIP g2_bridge_replacement requires MYRMEON_TEST_PYTHON");
        return;
    };
    let (mut sim, _, grant) = desk_setup(Mode::LiveControlled);
    propose(&mut sim.rt, grant.clone());
    sim.ack();
    propose(&mut sim.rt, desk_allocation("80"));
    sim.ack();
    propose(&mut sim.rt, desk_allocation("20").set("command_id", Json::str("fund-b"))
        .set("allocation_id", Json::str("B")).set("strategy_id", Json::str("B")));
    sim.ack();
    for owner in ["B", "A"] {
        propose(&mut sim.rt, desk_activation(owner, &format!("active-{owner}"))
            .set("command_id", Json::str(format!("run-{owner}"))));
        sim.ack();
    }
    let rt = &mut sim.rt;
    let status = capital::query(rt, "private-operator", &cmd("STATUS"), None);
    assert_eq!(status.str_field("status"), Ok("OK"));
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/replacement_review.py");
    let mut bridge = Command::new(python).args(["-I", "-B", "-X", "utf8"]).arg(script)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    bridge.stdin.take().unwrap().write_all(&status.canonical_bytes()).unwrap();
    let reply = bridge.wait_with_output().unwrap();
    assert!(reply.status.success(), "{}", String::from_utf8_lossy(&reply.stderr));
    let digest = String::from_utf8(reply.stdout).unwrap();
    assert_eq!(digest.trim(), rt.core().reviewed_replacement_digest().unwrap().hex());
    let query = cmd("STATUS").set("review_command_id", Json::str("replacement"));
    let check = capital::query(rt, "private-operator", &query, None);
    assert_eq!(check.str_field("available_command_id"), Ok("replacement"));
    assert_eq!(check.str_field("reviewed_replacement_digest"), Ok(digest.trim()));
    let new_expiry = grant.int_field("expires_at_ms").unwrap() + 60000;
    let row = grant.set("command_id", Json::str("replacement"))
        .set("grant_generation", Json::int(2))
        .set("expires_at_ms", Json::int(new_expiry))
        .set("reviewed_replacement_digest", Json::str(digest.trim()));
    let request = CapitalCommand::from_json(&row).unwrap();
    let now = (jsonutil::now_ns() / 1_000_000) as u64;
    rt.core().preflight_capital_command(&request, now).unwrap();
    let mut accepted = rt.core().clone();
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    accepted.propose_capital_command(&request, now, &logical, &mono).unwrap();
    let owner = StrategyId::new("B").unwrap();
    let expiry = rt.core().capital().contract(&owner).unwrap().expires_at_ms;
    assert!(rt.core_mut().observe_desk_expiry(&owner, expiry, &logical, &mono).unwrap());
    let changed = capital::query(rt, "private-operator", &query, None);
    assert_ne!(changed.str_field("reviewed_replacement_digest"), Ok(digest.trim()));
    let before = rt.core().semantic_digest();
    let result = rt.core_mut().propose_capital_command(&request, expiry, &logical, &mono);
    assert!(result.unwrap_err().to_string().contains("replacement review is stale"));
    assert_eq!(rt.core().semantic_digest(), before);
}

#[test]
fn n2_desktop_authorization_status_preserves_revisions_after_a_later_draw_and_replay() {
    let (mut sim, mut opening, grant) = desk_setup(Mode::LiveControlled);
    let before = sim.rt.core().financial_revision();
    propose(&mut sim.rt, grant.clone());
    let after = sim.rt.core().financial_revision();
    let mut history = sim.ack_events();
    let Json::Object(mut request) = grant else { unreachable!() };
    request.remove("principal");
    request.remove("credential_binding");
    let request = Json::Object(request);
    let read = |rt: &Runtime, row: Json| {
        let query = cmd("STATUS").set("desktop_commands", Json::array(vec![row]));
        capital::query(rt, "private-operator", &query, None)
    };
    let receipt = |rt: &Runtime| {
        let reply = read(rt, request.clone());
        assert_eq!(reply.str_field("status"), Ok("OK"));
        let rows = reply.get("receipts").unwrap().as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].str_field("status"), Ok("DURABLE"));
        let receipt = rows[0].get("receipt").unwrap();
        assert_eq!(receipt.str_field("command_id"), request.str_field("command_id"));
        let effect = receipt.get("effect").unwrap();
        assert_eq!(effect.uint_field::<u64>("financial_revision_before"), Ok(before));
        assert_eq!(effect.uint_field::<u64>("financial_revision_after"), Ok(after));
        receipt.clone()
    };
    let initial = receipt(&sim.rt);
    propose(&mut sim.rt, desk_allocation("80"));
    history.extend(sim.ack_events());
    assert!(sim.rt.core().financial_revision() > after);
    assert_eq!(receipt(&sim.rt), initial);
    opening.replay_events(&history).unwrap();
    *sim.rt.core_mut() = opening;
    assert_eq!(receipt(&sim.rt), initial);
    let changed = request.clone().set("expires_at_ms", Json::int(1));
    assert_eq!(read(&sim.rt, changed).str_field("status"), Ok("BLOCKED"));
}

#[test]
fn desktop_receipts_are_read_only_and_bound_to_the_current_owner() {
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    let mut log = sim_grant(&mut sim, false);
    let allocation = cmd("ALLOCATE")
        .set("strategy_id", Json::str("A")).set("allocation_id", Json::str("a"))
        .set("task_id", Json::str("desktop")).set("amount", Json::str("10"))
        .set("allow_additional_principal", Json::Bool(false));
    let query = cmd("STATUS").set("desktop_commands", Json::array(vec![allocation.clone()]));
    let read = |rt: &Runtime| capital::query(rt, "private-operator", &query, None);
    propose(&mut sim.rt, allocation.clone());
    assert_eq!(read(&sim.rt).get("receipts").unwrap().as_array().unwrap()[0].str_field("status"), Ok("AWAITING_JOURNAL"));
    log.extend(sim.ack_events());
    let mut restart = Sim::product_fixture(Product::Spot, false, None, false);
    let mismatch = cmd("STATUS").set("desktop_commands", Json::array(vec![allocation.set("amount", Json::str("11"))]));
    assert_eq!(capital::query(&sim.rt, "private-operator", &mismatch, None).str_field("status"), Ok("BLOCKED"));
    restart.rt.capital_owner = sim.rt.capital_owner.take();
    restart.rt.core_mut().replay_events(&log).unwrap();
    let reply = read(&restart.rt);
    assert_eq!(reply.get("receipts").unwrap().as_array().unwrap()[0].str_field("status"), Ok("DURABLE"));
    assert_eq!(read(&restart.rt), reply);
    assert_eq!(capital::query(&restart.rt, "other", &query, None).str_field("status"), Ok("BLOCKED"));
    let stale = query.clone().set("grant_generation", Json::int(2));
    assert_eq!(capital::query(&restart.rt, "private-operator", &stale, None).str_field("status"), Ok("BLOCKED"));
    assert!(restart.wire.try_recv().is_err());
}

#[path = "strategy_addition_tests.rs"]
mod strategy_addition_tests;

#[path = "extension_expiry_tests.rs"]
mod extension_expiry_tests;

#[cfg(feature = "capital-controlled-fixtures")]
#[path = "extension_owner_tests.rs"]
mod extension_owner_tests;

#[cfg(feature = "capital-controlled-fixtures")]
#[path = "grant_switch_tests.rs"]
mod grant_switch_tests;

#[path = "t25_tests.rs"]
mod t25_tests;

#[test]
fn parent_releases_all_orders_settled_by_one_spot_quote() {
    use myrmeon_core::coordination::{BehaviorRule, GroupId, RuleKind};
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    let rt = &mut sim.rt;
    // Exercise native consideration rules with the in-memory venue only.
    rt.config.mode = Mode::Live;
    rt.config.limits.max_open_orders = 2;
    rt.domains = install_lanes(std::slice::from_ref(&rt.config)).unwrap().0;
    let sibling = StrategyId::new("sibling").unwrap();
    let other = RiskDomainId::new("other").unwrap();
    let rules = vec![CrossDomainRule {
        domains: BTreeSet::from([rt.risk_domain.clone(), other.clone()]),
        rule: BehaviorRule {
            id: "flight".into(),
            group: GroupId::new("flight").unwrap(),
            scope: myrmeon_core::ids::ScopeId::new("spot").unwrap(),
            version: 1,
            kind: RuleKind::InFlightExclusive,
            members: BTreeSet::from([strategy_of(&rt.config), sibling.clone()]),
            assets: vec![],
            opportunity: None,
            release_when_settled: false,
        },
    }];
    let mut owner = SharedBehaviorOwner::new();
    owner.install_rules(rules.clone()).unwrap();
    let shared = Arc::new(Mutex::new(GroupState { owner, pending: BTreeSet::new() }));
    rt.groups.push(LiveGroup { rules, shared: shared.clone() });
    let mut fills = Vec::new();
    for slot in 0..2 {
        let proposal = binance_limit(rt, slot, Side::Buy, "0.5", false);
        let admission = admit_exit(rt, &proposal);
        assert_eq!(admission.receipt.disposition, Disposition::Accepted, "{:?}", admission.receipt);
        let order = &admission.submission_refs()[0];
        let report = accept_order(rt, order);
        fills.push(VenueReport {
            kind: VenueReportKind::Filled,
            qty: Qty::parse("0.5").unwrap(),
            native_trade_id: Some((99 + slot).to_string()),
            provenance: "binance:spot-full:order-transact-time".into(),
            ..report
        });
    }
    let id = rt.core().order_by_client_id(&fills[1].client_order_id).unwrap().id;
    let (mut probe, _) = rt.core().order_behavior_claim(id).unwrap();
    probe.strategy = sibling;
    let domain = rt.risk_domain.clone();
    for (index, paid) in [(0, false), (1, false), (1, true), (0, true)] {
        let mut report = fills[index].clone();
        if paid {
            report.provenance = "binance:myTrades:trade-time".into();
            report.gross_quote = Some(Cash::parse("50").unwrap());
        }
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        let result = rt.domains.apply_report(&domain, &report, &logical, &mono);
        rt.core().report_outcome(&report, result).unwrap();
        let reported = rt.core().order_by_client_id(&report.client_order_id).unwrap().id;
        rt.observe_scoped_responsibility(reported);
        flush_core_events_after_observation(rt, Some(reported));
        let settled = paid && index == 0;
        assert_eq!(rt.core().order_behavior_claim(id).unwrap().1, !settled);
        assert_eq!(shared.lock().unwrap().owner.prepare(&other, &[probe.clone()]).is_ok(), settled);
    }
}

#[path = "retired_exit_tests.rs"]
mod retired_exit_tests;

fn scoped_stop_sim(contract_id: &str) -> Sim {
    let (mut sim, _, _) = funded_desk();
    propose(&mut sim.rt, desk_activation("A", contract_id));
    sim.ack();
    sim.rt.gateway.authorize_strategy("A");
    assert!(sim.rt.lifecycle.is_none());
    assert!(capital::managed(&sim.rt, &StrategyId::new("A").unwrap()));
    sim
}

fn retry_scoped_stop(rt: &mut Runtime, reason: &str) -> Json {
    let scope = rt.config.scope.clone();
    let command = ControlCommand::new(
        "private-operator", "scoped-stop-1", rt.config.mode, scope.clone(), 0, None,
        ControlAction::Stop { scope: scope.clone(), reason: reason.into() },
    ).unwrap();
    apply_strategy_stop(rt, &command, scope.as_str(), "A", reason)
}

#[test]
fn e1_scoped_stop_review_rejects_replacement_before_first_delivery() {
    let mut sim = scoped_stop_sim("original");
    let rt = &mut sim.rt;
    let owner = StrategyId::new("A").unwrap();
    let review = Json::object()
        .set("schema", Json::str("myrmeon-capital-stop/1"))
        .set("target_digest", Json::str(capital_stop_target(rt, &owner).unwrap().hex()));
    assert!(strategy_stop_binding_matches(rt, "A", &review));
    assert!(!strategy_stop_binding_matches(rt, "B", &review));
    assert!(!strategy_stop_binding_matches(rt, "A", &review.clone().set("extra", Json::Null)));
    let replacement = scoped_stop_sim("replacement");
    *rt.core_mut() = replacement.rt.core().clone();
    assert!(!strategy_stop_binding_matches(rt, "A", &review));
    assert!(rt.gateway.stop_records().is_empty());
    assert!(!rt.config.status_file.with_extension("strategy-revocations.jsonl").exists());
}

#[test]
fn e1_scoped_stop_restart_finishes_cash_close_once() {
    let mut sim = scoped_stop_sim("original");
    let rt = &mut sim.rt;
    let owner = StrategyId::new("A").unwrap();
    assert_eq!(retry_scoped_stop(rt, "manual strategy stop").bool_field("durable_ack"), Ok(true));
    assert!(rt.core().capital().confirmed_contract(&owner).is_some());
    rt.scoped_stops = Default::default();
    load_strategy_stops(rt, true).unwrap();
    capital::maintenance(rt);
    assert!(rt.core().capital().confirmed_contract(&owner).is_none());
    assert!(rt.scoped_stops.ends.is_empty());
    assert!(!rt.gateway.is_stopped());
}

#[test]
fn e1_scoped_stop_lost_reply_reuses_one_durable_revocation() {
    let mut sim = scoped_stop_sim("original");
    let rt = &mut sim.rt;
    let owner = StrategyId::new("A").unwrap();
    let log = rt.config.status_file.with_extension("strategy-revocations.jsonl");
    let first = retry_scoped_stop(rt, "pause");
    assert_eq!(first.bool_field("durable_ack"), Ok(true));
    assert!(rt.stopped_strategies.contains(&owner) && rt.gateway.is_strategy_stopped(&owner));
    let original = gateway::load_revocations(&log).unwrap();
    assert_eq!(original.len(), 1);
    assert_eq!(original[0].command_id, "scoped-stop-1");
    assert_eq!(original[0].risk_domain, rt.risk_domain);

    // The caller lost the reply and only has the original command.
    let retry = retry_scoped_stop(rt, "pause");
    assert_eq!(gateway::load_revocations(&log).unwrap(), original);
    assert_eq!(retry.bool_field("durable_ack"), Ok(true));
    assert_eq!(retry.get("stop_record"), first.get("stop_record"));
    assert_eq!(retry_scoped_stop(rt, "terminate").str_field("status"), Ok("BLOCKED"));
    assert_eq!(gateway::load_revocations(&log).unwrap(), original);
    assert!(rt.stopped_strategies.contains(&owner) && rt.gateway.is_strategy_stopped(&owner));
    assert!(!rt.gateway.is_stopped());
}

#[test]
fn e2_strategy_stop_bridge_returns_original_receipt_before_refresh() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let Some(python) = std::env::var_os("MYRMEON_TEST_PYTHON") else {
        eprintln!("SKIP e2_strategy_stop_bridge requires MYRMEON_TEST_PYTHON");
        return;
    };
    let (mut sim, _, _) = desk_resting_order(Product::Spot, false);
    let rt = &mut sim.rt;
    rt.gateway.authorize_strategy("A");
    // The simulator overrides the venue after constructing its default scope.
    // Rebuild the scope exactly as the production Service config does.
    rt.config.scope = myrmeon_core::ids::ScopeId::new(
        format!("{}-{}", rt.config.venue_name, rt.config.instrument)).unwrap();
    let status = command(1, request("STATUS").set("contract", Json::str("reviewed")));
    let view = operator::dispatch(rt, &status).unwrap();
    let reason = "manual strategy stop";
    let identity = "1".repeat(32);
    let binding = Json::object()
        .set("schema", Json::str("myrmeon-capital-stop/1"))
        .set("target_digest", Json::str(view.str_field("capital_stop_target").unwrap()));
    assert!(strategy_stop_binding_matches(rt, "A", &binding));
    let id = Digest::of_json(&Json::array(vec![Json::str(&identity), Json::str("reviewed"),
        Json::str("A"), Json::str(reason), binding])).hex();
    let scope = rt.config.scope.clone();
    let stop = ControlCommand::new(
        "private-operator", &id, rt.config.mode, scope.clone(), 0, None,
        ControlAction::Stop { scope: scope.clone(), reason: reason.into() },
    ).unwrap();
    let first = apply_strategy_stop(rt, &stop, scope.as_str(), "A", reason);
    let retry = apply_strategy_stop(rt, &stop, scope.as_str(), "A", reason);
    assert_eq!(first.bool_field("durable_ack"), Ok(true), "{first:?}");
    assert_eq!(retry.bool_field("replayed"), Ok(true), "{retry:?}");
    let inputs = Json::object().set("id", Json::str(identity))
        .set("status", view).set("responses", Json::array(vec![first, retry]))
        .set("domain", Json::object()
            .set("venue", Json::str(&rt.config.venue_name)).set("account", Json::str(&rt.config.account))
            .set("instrument", Json::str(&rt.config.instrument)).set("product", Json::str(rt.config.product.as_str())))
        .set("mode", Json::str(rt.config.mode.as_str()));
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/strategy_stop_receipt.py");
    let mut bridge = Command::new(python).args(["-I", "-B", "-X", "utf8"]).arg(script)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    bridge.stdin.take().unwrap().write_all(&inputs.canonical_bytes()).unwrap();
    let reply = bridge.wait_with_output().unwrap();
    assert!(reply.status.success(), "{}", String::from_utf8_lossy(&reply.stderr));
    assert_eq!(String::from_utf8(reply.stdout).unwrap().trim(), id);
    assert_eq!(gateway::load_revocations(&rt.config.status_file.with_extension("strategy-revocations.jsonl"))
        .unwrap().len(), 1);
}

#[test]
fn e1_scoped_stop_retry_rejects_replaced_contract_under_same_tag() {
    let mut sim = scoped_stop_sim("original");
    let rt = &mut sim.rt;
    let log = rt.config.status_file.with_extension("strategy-revocations.jsonl");
    assert_eq!(retry_scoped_stop(rt, "pause").bool_field("durable_ack"), Ok(true));
    let original = gateway::load_revocations(&log).unwrap();
    let gate = rt.gateway.stop_records();

    // Inject a new confirmed contract at dispatch, retaining the prior STOP evidence.
    // This isolates identity checking from the separate replacement admission rules.
    let replacement = scoped_stop_sim("replacement");
    *rt.core_mut() = replacement.rt.core().clone();
    let owner = StrategyId::new("A").unwrap();
    assert_eq!(rt.core().capital().contract(&owner).unwrap().contract_id, "replacement");
    let retry = retry_scoped_stop(rt, "pause");
    assert_eq!(retry.str_field("status"), Ok("BLOCKED"));
    assert_ne!(retry.bool_field("durable_ack"), Ok(true));
    assert_eq!(rt.gateway.stop_records(), gate);
    assert_eq!(gateway::load_revocations(&log).unwrap(), original);
}

#[test]
fn e1_scoped_stop_reload_repairs_only_missing_confirmed_tags() {
    let mut first = scoped_stop_sim("original");
    let receipt = retry_scoped_stop(&mut first.rt, "pause");
    assert_eq!(receipt.bool_field("durable_ack"), Ok(true));
    let source = first.rt.config.status_file.with_extension("strategy-revocations.jsonl");
    let original = std::fs::read(&source).unwrap();
    for cut in ["before-create", "before-update", "after-update", "extra-tag"] {
        let mut next = scoped_stop_sim("original");
        let rt = &mut next.rt;
        // Reuse the exact confirmed contract, including its original expiry.
        *rt.core_mut() = first.rt.core().clone();
        let log = rt.config.status_file.with_extension("strategy-revocations.jsonl");
        let tags = rt.config.status_file.with_extension("strategy-stops.json");
        std::fs::write(&log, &original).unwrap();
        if cut != "before-create" {
            let values = match cut {
                "before-update" => vec![],
                "after-update" => vec![Json::str("A")],
                _ => vec![Json::str("A"), Json::str("B")],
            };
            jsonutil::save_durable(&tags, &Json::object()
                .set("schema", Json::str("myrmeon-strategy-stops/1"))
                .set("strategies", Json::array(values))).unwrap();
        }
        let loaded = load_strategy_stops(rt, true);
        let owner = StrategyId::new("A").unwrap();
        assert!(rt.gateway.is_strategy_stopped(&owner) && rt.stopped_strategies.contains(&owner));
        let saved = jsonutil::load(&tags).unwrap();
        let retry = retry_scoped_stop(rt, "pause");
        if cut == "extra-tag" {
            assert!(loaded.is_err());
            assert_eq!(saved.get("strategies"), Some(&Json::array(vec![Json::str("A"), Json::str("B")])));
            assert_ne!(retry.bool_field("durable_ack"), Ok(true));
        } else {
            loaded.unwrap();
            assert_eq!(saved.get("strategies"), Some(&Json::array(vec![Json::str("A")])));
            assert_eq!(retry.bool_field("durable_ack"), Ok(true));
            assert_eq!(retry.get("stop_record"), receipt.get("stop_record"));
        }
        assert_eq!(std::fs::read(&log).unwrap(), original);
    }
}

#[test]
fn e1_scoped_stop_foreign_and_legacy_ids_cannot_attest_to_a_contract() {
    let mut first = scoped_stop_sim("original");
    assert_eq!(retry_scoped_stop(&mut first.rt, "pause").bool_field("durable_ack"), Ok(true));
    let source = first.rt.config.status_file.with_extension("strategy-revocations.jsonl");
    for foreign in [false, true] {
        let mut next = scoped_stop_sim("original");
        let rt = &mut next.rt;
        *rt.core_mut() = first.rt.core().clone();
        let log = rt.config.status_file.with_extension("strategy-revocations.jsonl");
        let tags = rt.config.status_file.with_extension("strategy-stops.json");
        let mut row = gateway::load_revocations(&source).unwrap().remove(0);
        if foreign {
            row.risk_domain = RiskDomainId::new("other-domain").unwrap();
        } else {
            row.capital_stop = None;
            assert!(row.to_json().get("capital_stop").is_none());
        }
        gateway::persist_revocation(&log, &row).unwrap();
        jsonutil::save_durable(&tags, &Json::object()
            .set("schema", Json::str("myrmeon-strategy-stops/1"))
            .set("strategies", Json::array(if foreign { vec![] } else { vec![Json::str("A")] }))).unwrap();
        load_strategy_stops(rt, true).unwrap();
        let owner = StrategyId::new("A").unwrap();
        let retry = retry_scoped_stop(rt, "pause");
        assert_eq!(retry.str_field("status"), Ok("BLOCKED"));
        assert_eq!(rt.gateway.is_strategy_stopped(&owner), !foreign);
        assert_eq!(rt.stopped_strategies.contains(&owner), !foreign);
        assert_eq!(gateway::load_revocations(&log).unwrap(), vec![row]);
    }
}

#[test]
fn e1_scoped_stop_failed_persistence_keeps_both_gates_closed() {
    let mut sim = scoped_stop_sim("original");
    let rt = &mut sim.rt;
    let original_path = rt.config.status_file.clone();
    // A regular file where a parent directory is required forces both writes to fail.
    std::fs::write(&rt.config.stop_file, b"fixture").unwrap();
    rt.config.status_file = rt.config.stop_file.join("status.json");
    let owner = StrategyId::new("A").unwrap();
    for _ in 0..2 {
        let reply = retry_scoped_stop(rt, "pause");
        assert_eq!(reply.bool_field("durable_ack"), Ok(false));
        assert!(rt.gateway.is_strategy_stopped(&owner) && rt.stopped_strategies.contains(&owner));
        assert!(!rt.gateway.is_stopped());
    }
    rt.config.status_file = original_path;
    let repaired = retry_scoped_stop(rt, "pause");
    assert_eq!(repaired.bool_field("durable_ack"), Ok(true));
    let log = rt.config.status_file.with_extension("strategy-revocations.jsonl");
    assert_eq!(gateway::load_revocations(&log).unwrap().len(), 1);
    rt.scoped_stops = ScopedStops::default();
    load_strategy_stops(rt, true).unwrap();
    assert_eq!(retry_scoped_stop(rt, "pause").get("stop_record"), repaired.get("stop_record"));
    assert_eq!(gateway::load_revocations(&log).unwrap().len(), 1);
}

#[test]
fn e1_scoped_stop_retry_after_append_does_not_append_twice() {
    let mut sim = scoped_stop_sim("original");
    let rt = &mut sim.rt;
    let tags = rt.config.status_file.with_extension("strategy-stops.json");
    std::fs::create_dir(&tags).unwrap();
    let reply = retry_scoped_stop(rt, "pause");
    assert_eq!(reply.bool_field("durable_ack"), Ok(false));
    let log = rt.config.status_file.with_extension("strategy-revocations.jsonl");
    let original = std::fs::read(&log).unwrap();
    assert_eq!(gateway::load_revocations(&log).unwrap().len(), 1);
    std::fs::remove_dir(&tags).unwrap();
    assert_eq!(retry_scoped_stop(rt, "pause").bool_field("durable_ack"), Ok(true));
    assert_eq!(std::fs::read(&log).unwrap(), original);
    assert_eq!(jsonutil::load(&tags).unwrap().get("strategies"),
        Some(&Json::array(vec![Json::str("A")])));
}

#[test]
fn e1_scoped_stop_repairs_all_missing_rows_before_acknowledging_one() {
    let mut sim = scoped_stop_sim("original");
    propose(&mut sim.rt, desk_allocation("20").set("command_id", Json::str("fund-b"))
        .set("allocation_id", Json::str("B")).set("strategy_id", Json::str("B")));
    sim.ack();
    propose(&mut sim.rt, desk_activation("B", "other").set("command_id", Json::str("activate-b")));
    sim.ack();
    let rt = &mut sim.rt;
    rt.gateway.authorize_strategy("B");
    let original_path = rt.config.status_file.clone();
    std::fs::write(&rt.config.stop_file, b"fixture").unwrap();
    rt.config.status_file = rt.config.stop_file.join("status.json");
    let scope = rt.config.scope.clone();
    let other = ControlCommand::new(
        "private-operator", "another-stop", rt.config.mode, scope.clone(), 0, None,
        ControlAction::Stop { scope: scope.clone(), reason: "pause".into() },
    ).unwrap();
    assert_eq!(retry_scoped_stop(rt, "pause").bool_field("durable_ack"), Ok(false));
    let second = apply_strategy_stop(rt, &other, scope.as_str(), "B", "pause");
    assert_eq!(second.bool_field("durable_ack"), Ok(false));
    rt.config.status_file = original_path;
    assert_eq!(retry_scoped_stop(rt, "pause").bool_field("durable_ack"), Ok(true));
    let log = rt.config.status_file.with_extension("strategy-revocations.jsonl");
    let rows = gateway::load_revocations(&log).unwrap();
    assert_eq!(rows.iter().map(|r| r.strategy_tag.as_str()).collect::<Vec<_>>(), ["A", "B"]);
    rt.scoped_stops = ScopedStops::default();
    load_strategy_stops(rt, true).unwrap();
    assert!(!rt.gateway.is_stopped());
    let second = apply_strategy_stop(rt, &other, scope.as_str(), "B", "pause");
    assert_eq!(second.bool_field("durable_ack"), Ok(true));
    assert_eq!(gateway::load_revocations(&log).unwrap(), rows);
}

#[test]
fn e1_scoped_stop_valid_final_object_needs_a_separator_before_next_append() {
    let mut sim = scoped_stop_sim("original");
    let rt = &mut sim.rt;
    assert_eq!(retry_scoped_stop(rt, "pause").bool_field("durable_ack"), Ok(true));
    let log = rt.config.status_file.with_extension("strategy-revocations.jsonl");
    let mut bytes = std::fs::read(&log).unwrap();
    assert_eq!(bytes.pop(), Some(b'\n'));
    std::fs::write(&log, &bytes).unwrap();
    rt.scoped_stops = ScopedStops::default();
    load_strategy_stops(rt, true).unwrap();
    let scope = rt.config.scope.clone();
    let later = ControlCommand::new(
        "private-operator", "next-stop", rt.config.mode, scope.clone(), 0, None,
        ControlAction::Stop { scope: scope.clone(), reason: "pause".into() },
    ).unwrap();
    let second = apply_strategy_stop(rt, &later, scope.as_str(), "A", "pause");
    assert_eq!(second.bool_field("durable_ack"), Ok(true));
    let rows = gateway::load_revocations(&log).unwrap();
    assert_eq!(rows.len(), 2);
    bytes.pop();
    std::fs::write(&log, &bytes).unwrap();
    assert!(gateway::persist_revocation(&log, &rows[1]).is_err());
    assert_eq!(std::fs::read(&log).unwrap(), bytes);
}

#[test]
fn e1_scoped_stop_dispatch_distinguishes_a_bare_tag_from_a_contract() {
    for binding in ["original", "stale", "bare"] {
        let mut sim = scoped_stop_sim("original");
        let rt = &mut sim.rt;
        let strategy = StrategyId::new("A").unwrap();
        let target = capital_stop_target(rt, &strategy).unwrap();
        let scope = rt.config.scope.clone();
        let command = ControlCommand::new(
            "control-client", "scoped-stop-1", rt.config.mode, scope.clone(), 0, None,
            ControlAction::Stop { scope, reason: "pause".into() },
        ).unwrap();
        let mut msg = protocol::control_message(&command)
            .set("control_token", Json::str(&rt.config.control_token))
            .set("strategy", Json::str("A"));
        if binding != "bare" {
            msg = msg.set("run", Json::object()
                .set("schema", Json::str("myrmeon-capital-stop/1"))
                .set("target_digest", Json::str(target.hex())));
        }
        if binding != "original" {
            *rt.core_mut() = scoped_stop_sim("replacement").rt.core().clone();
        }
        handle_control(rt, 0, &msg);
        let log = rt.config.status_file.with_extension("strategy-revocations.jsonl");
        let rows = gateway::load_revocations(&log).unwrap();
        if binding == "stale" {
            assert!(rows.is_empty() && !rt.gateway.is_strategy_stopped(&strategy));
        } else {
            assert_eq!(rows.len(), 1);
            assert!(rt.gateway.is_strategy_stopped(&strategy));
            assert_eq!(rows[0].capital_stop.map(|pair| pair.0), (binding == "original").then_some(target));
        }
    }
}

fn shutdown_stop(rt: &mut Runtime, id: &str, reason: &str) -> Json {
    let scope = rt.config.scope.clone();
    let command = ControlCommand::new("test", id, rt.config.mode, scope.clone(), 0, None,
        ControlAction::Stop { scope: scope.clone(), reason: reason.into() }).unwrap();
    stop_sending(rt, &command, scope.as_str(), reason)
}

fn shutdown_sim() -> (Sim, mpsc::Receiver<Event>, Json) {
    let mut sim = Sim::new(false);
    sim.rt.writer_instance_id = Digest::of(b"operator-sim-writer").hex();
    let (tx, rx) = mpsc::channel();
    let (normal, _wake) = mpsc::channel();
    let fast = UrgentIngress { tx, normal, armed: Arc::default() };
    let lane = order_archive::Lane::new(fast, None, None).unwrap();
    sim.rt.shutdown = shutdown::State::new(lane.sender, Arc::default());
    let ack = shutdown_stop(&mut sim.rt, "stop", "maintenance-upgrade-test");
    assert_eq!(ack.bool_field("durable_ack"), Ok(true));
    assert_eq!(ack.bool_field("journal_stop_durable"), Ok(false));
    let request = protocol::message("SHUTDOWN_DRAIN")
        .set("scope", Json::str(sim.rt.config.scope.as_str()))
        .set("mode", Json::str(sim.rt.config.mode.as_str()))
        .set("control_token", Json::str(&sim.rt.config.control_token))
        .set("command_id", Json::str("drain"))
        .set("stop", sim.rt.shutdown.stop_record.clone().unwrap());
    assert_eq!(shutdown::request(&mut sim.rt, &request).str_field("status"), Ok("DRAINING"));
    (sim, rx, request)
}

#[test]
fn shutdown_local_exit_waits_for_application_historical_input_and_close_ack() {
    let (mut sim, rx, request) = shutdown_sim();
    let phase = |rt: &Runtime| rt.shutdown.status(rt).str_field("phase").unwrap().to_owned();
    let timeout = Duration::from_secs(2);
    assert!(matches!(rx.recv_timeout(timeout), Ok(Event::WritersDrained)));
    sim.rt.shutdown.writers_drained();
    shutdown::advance(&mut sim.rt);
    assert_eq!(phase(&sim.rt), "DRAINING");
    let Ok(Event::ReportsDrained(result)) = rx.recv_timeout(timeout) else { panic!("report marker"); };
    sim.rt.shutdown.reports_drained(result);
    shutdown::advance(&mut sim.rt);
    assert_eq!(phase(&sim.rt), "DRAINING");
    sim.rt.historical_read_pending = true;
    sim.ack();
    shutdown::advance(&mut sim.rt);
    assert_eq!(phase(&sim.rt), "DRAINING");
    sim.rt.historical_read_pending = false;
    sim.rt.journal_deferred.push(vec![]);
    shutdown::advance(&mut sim.rt);
    assert_eq!(phase(&sim.rt), "DRAINING");
    sim.rt.journal_deferred.clear();
    let through = sim.rt.journal.durable_prefix();
    let digest = sim.rt.journal.durable_digest().hex();
    shutdown::advance(&mut sim.rt);
    assert_eq!(phase(&sim.rt), "AWAITING_DURABILITY");
    let early = request.clone().set("type", Json::str("SHUTDOWN_COMMIT"))
        .set("proof", sim.rt.shutdown.status(&sim.rt));
    assert_eq!(shutdown::request(&mut sim.rt, &early).str_field("status"), Ok("BLOCKED"));
    let events = sim.ack_events();
    assert_eq!(events.len(), 1);
    let close = &events[0];
    assert_eq!(close.sequence, through + 1);
    assert_eq!(close.payload.str_field("through_digest"), Ok(digest.as_str()));
    assert_eq!(close.payload.str_field("stop_command_id"), Ok("stop"));
    assert_eq!(close.payload.str_field("shutdown_command_id"), Ok("drain"));
    assert!(sim.rt.core().at_shutdown_boundary());
    let proof = sim.rt.shutdown.status(&sim.rt);
    assert_eq!(proof.str_field("phase"), Ok("SEALED"));
    assert_eq!(proof.str_field("proof"), Ok("JOURNAL_BOUNDARY"));
    let commit = request.set("type", Json::str("SHUTDOWN_COMMIT")).set("proof", proof);
    let stale = commit.clone().set("command_id", Json::str("other"));
    assert_eq!(shutdown::request(&mut sim.rt, &stale).str_field("status"), Ok("BLOCKED"));
    assert_eq!(shutdown::request(&mut sim.rt, &commit).str_field("status"), Ok("COMMITTED"));
}

#[test]
fn shutdown_forced_timeout_or_escalation_cannot_use_stale_proof() {
    for escalate in [false, true] {
        let (mut sim, _rx, request) = shutdown_sim();
        sim.ack();
        sim.rt.shutdown.writers_drained();
        sim.rt.shutdown.reports_drained(Ok(vec![]));
        shutdown::advance(&mut sim.rt);
        sim.ack();
        let proof = sim.rt.shutdown.status(&sim.rt);
        assert_eq!(proof.str_field("phase"), Ok("SEALED"));
        if escalate {
            let urgent = shutdown_stop(&mut sim.rt, "emergency", "emergency");
            assert_eq!(urgent.bool_field("gateway_stopped"), Ok(true));
        } else {
            sim.rt.shutdown.expire();
        }
        shutdown::advance(&mut sim.rt);
        assert_eq!(sim.rt.shutdown.status(&sim.rt).str_field("phase"), Ok("UNCLEAN"));
        let commit = request.set("type", Json::str("SHUTDOWN_COMMIT")).set("proof", proof);
        assert_eq!(shutdown::request(&mut sim.rt, &commit).str_field("status"), Ok("BLOCKED"));
    }
}

#[test]
fn shutdown_stop_rejection_and_durability_do_not_override_emergency() {
    let mut sim = Sim::new(false);
    let first = shutdown_stop(&mut sim.rt, "urgent", "emergency");
    assert_eq!(first.bool_field("durable_ack"), Ok(true));
    let record = jsonutil::load(&sim.rt.config.stop_file).unwrap();
    for (id, reason) in [("new", "maintenance-upgrade-after"), ("urgent", "different")] {
        assert_eq!(shutdown_stop(&mut sim.rt, id, reason).str_field("status"), Ok("BLOCKED"));
    }
    assert_eq!(jsonutil::load(&sim.rt.config.stop_file).unwrap(), record);
    for field in ["account_id", "writer_epoch", "boot_namespace", "writer_instance_id", "risk_domain"] {
        assert!(!shutdown::target_matches(&sim.rt, &record.clone().set(field, Json::Null)));
    }
    let other = record.clone().set("command_id", Json::str("unrelated"));
    jsonutil::save_durable(&sim.rt.config.stop_file, &other).unwrap();
    let retry = shutdown_stop(&mut sim.rt, "urgent", "emergency");
    assert_eq!(retry.bool_field("durable_ack"), Ok(false));
    assert_eq!(shutdown_stop(&mut sim.rt, "urgent", "emergency").str_field("status"), Ok("BLOCKED"));
    assert_eq!(jsonutil::load(&sim.rt.config.stop_file).unwrap(), other);
}

#[test]
fn shutdown_degraded_emergency_retry_retains_original_id_and_replays_without_prior_stop() {
    let mut sim = Sim::new(false);
    let mut original = sim.rt.core().clone();
    let path = sim.rt.config.stop_file.clone();
    std::fs::create_dir(&path).unwrap();
    let first = shutdown_stop(&mut sim.rt, "original", "emergency");
    assert_eq!(first.bool_field("durable_ack"), Ok(false));
    assert!(sim.rt.stopped && sim.rt.gateway.is_stopped());
    let sequence = sim.rt.core().seq();
    std::fs::remove_dir(&path).unwrap();
    let second = shutdown_stop(&mut sim.rt, "fresh", "emergency");
    assert_eq!(second.str_field("status"), Ok("BLOCKED"));
    assert_eq!(second.str_field("effective_stop_command_id"), Ok("original"));
    assert_eq!(second.bool_field("stop_durability"), Ok(true));
    assert_eq!(sim.rt.core().seq(), sequence);
    assert_eq!(jsonutil::load(&path).unwrap().str_field("command_id"), Ok("original"));
    let mono = sim.rt.authority.now();
    let logical = sim.rt.visible_time(&mono, None);
    assert!(shutdown::replay_local_emergency(&sim.rt.config, &mut original, &logical, &mono));
    assert_eq!(original.active_stop_command_id(), Some("original"));
    assert_eq!(original.stop_reason(), Some("emergency"));
    assert!(original.stop_for_command("lane", "late", "maintenance-upgrade-old", &logical, &mono).is_err());
}

#[test]
fn shutdown_durable_emergency_repairs_missing_file_without_granting_new_writer_authority() {
    let mut sim = Sim::new(false);
    let first = shutdown_stop(&mut sim.rt, "original", "emergency");
    assert_eq!(first.bool_field("durable_ack"), Ok(true));
    sim.ack();
    let sequence = sim.rt.core().seq();
    sim.rt.shutdown.stop_record = None;
    sim.rt.stop_durability = None;
    std::fs::remove_file(&sim.rt.config.stop_file).unwrap();
    let result = shutdown_stop(&mut sim.rt, "fresh", "emergency");
    assert_eq!(result.str_field("status"), Ok("BLOCKED"));
    assert_eq!(result.str_field("effective_stop_command_id"), Ok("original"));
    assert_eq!(result.bool_field("stop_durability"), Ok(true));
    assert_eq!(sim.rt.core().seq(), sequence);
    let row = jsonutil::load(&sim.rt.config.stop_file).unwrap();
    assert_eq!(row.str_field("command_id"), Ok("original"));
    assert!(row.get("writer_instance_id").is_none());
    assert_eq!(shutdown_stop(&mut sim.rt, "original", "emergency").str_field("status"), Ok("BLOCKED"));
    assert_eq!(shutdown_stop(&mut sim.rt, "third", "emergency").str_field("status"), Ok("BLOCKED"));
    assert_eq!(jsonutil::load(&sim.rt.config.stop_file).unwrap(), row);
}

#[test]
fn position_transfer_neutralizes_each_owner_before_sale_repricing_and_recovery() {
    let (mut sim, opening, mut log) = funded_desk();
    propose(&mut sim.rt, desk_allocation("20").set("command_id", Json::str("fund-b"))
        .set("allocation_id", Json::str("B")).set("strategy_id", Json::str("B")));
    log.extend(sim.ack_events());
    let instrument = InstrumentId::new("BTCUSDT").unwrap();
    let mark = |rt: &mut Runtime, value: &str| {
        install_desk_bid(rt);
        rt.execution_books.get_mut(&instrument).unwrap().bids[0].price = Price::parse(value).unwrap();
        protection::loss::price(rt, &instrument);
    };
    let policy = |scope, limit| Json::object().set("scope", Json::str(scope))
        .set("daily_loss", Json::str(limit)).set("drawdown_bps", Json::int(1000));
    sim.rt.config.execution_risk = Some(Json::object().set("policies", Json::array(vec![
        policy("strategy:A", "0.25"), policy("strategy:B", "0.25"), policy("account", "1"),
    ])));
    mark(&mut sim.rt, "0.4");
    protection::init(&mut sim.rt, None).unwrap();
    settle_protected_desk(&mut sim, &mut log);
    for owner in ["A", "B"] {
        propose(&mut sim.rt, desk_activation(owner, &format!("active-{owner}"))
            .set("command_id", Json::str(format!("on-{owner}"))));
        settle_protected_desk(&mut sim, &mut log);
    }
    let trade = |sim: &mut Sim, owner: &str, slot, side, qty: &str, fee: &str| {
        let price = Price::parse("0.4").unwrap();
        let mut proposal = binance_limit(&sim.rt, slot, side, qty, false);
        if let Action::PlaceNative { price: limit, .. } = &mut proposal.actions[0] { *limit = price; }
        proposal.strategy_instance = StrategyId::new(owner).unwrap();
        proposal.decision_key.strategy_id = proposal.strategy_instance.clone();
        let mono = sim.rt.authority.now();
        let logical = sim.rt.visible_time(&mono, None);
        let deadline = mono.ticks_ns + sim.rt.config.order_deadline_ns;
        let receipt = sim.rt.core_mut().admit_at_trigger_deadline(
            &proposal, &logical, &mono, Some(price), deadline).unwrap();
        assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
        let report = accept_order(&mut sim.rt, &receipt.order_refs[0]);
        let qty = Qty::parse(qty).unwrap();
        apply_sale_report(&mut sim.rt, VenueReport {
            kind: VenueReportKind::Filled, qty, fee: Cash::parse(fee).unwrap(),
            native_trade_id: Some(format!("80{slot}")),
            gross_quote: receipt.order_refs[0].mode.requires_native_consideration(Product::Spot)
                .then(|| price.mul_qty_floor(qty).unwrap()),
            ..report
        });
        flush_core_events(&mut sim.rt);
    };
    let status = |rt: &mut Runtime, scope| protected_desk_status(rt, scope).get("policy").unwrap().clone();
    let check = |rt: &mut Runtime, scope, equity: &str, daily: &str, locked| {
        let p = status(rt, scope);
        assert_eq!(p.bool_field("valuation_fresh"), Ok(true), "{p:?}");
        assert_eq!(p.bool_field("restricted"), Ok(locked), "{p:?}");
        let r = p.get("valuation").unwrap();
        assert_eq!(r.str_field("equity"), Ok(equity));
        assert_eq!(r.str_field("net_daily_loss"), Ok(daily));
    };
    trade(&mut sim, "A", 1, Side::Buy, "10", "0.01");
    settle_protected_desk(&mut sim, &mut log);
    mark(&mut sim.rt, "0.45");
    settle_protected_desk(&mut sim, &mut log);
    let peak = status(&mut sim.rt, "strategy:A").get("state").unwrap().get("high_water").unwrap().clone();
    mark(&mut sim.rt, "0.4");
    settle_protected_desk(&mut sim, &mut log);
    check(&mut sim.rt, "strategy:A", "79.99", "0.01", false);
    let movement = cmd("TRANSFER_POSITION")
        .set("allocation_id", Json::str("B")).set("strategy_id", Json::str("B"))
        .set("task_id", Json::str("desktop")).set("instrument", Json::str("BTCUSDT"))
        .set("asset", Json::str("BTC")).set("financial_revision", Json::int(sim.rt.core().financial_revision() as i64))
        .set("sources", Json::array(vec![Json::object().set("source_strategy", Json::str("A"))
            .set("quantity", Json::str("4"))]));
    let recipient = StrategyId::new("B").unwrap();
    let source = [myrmeon_core::capital::PositionTransferSource {
        source_strategy: StrategyId::new("A").unwrap(), quantity: Cash::parse("4").unwrap(),
    }];
    let first = sim.rt.execution_books.remove(&instrument).unwrap();
    assert!(!protection::loss::position_priced(&sim.rt, &instrument, &recipient, &source));
    sim.rt.execution_books.insert(instrument.clone(), first);
    assert!(protection::loss::position_priced(&sim.rt, &instrument, &recipient, &source));
    let prefix = log.len();
    let checkpoint = sim.rt.core().compact_recovery_image().unwrap();
    propose(&mut sim.rt, movement);
    settle_protected_desk(&mut sim, &mut log);
    let event = log[prefix..].iter().find(|e| e.payload.get("effect")
        .is_some_and(|effect| effect.get("position_transfer").is_some())).unwrap();
    protection::loss::capital_acknowledged(&mut sim.rt, event);
    settle_protected_desk(&mut sim, &mut log);
    check(&mut sim.rt, "strategy:A", "78.39", "0.01", false);
    check(&mut sim.rt, "strategy:B", "21.6", "0", false);
    assert_eq!(status(&mut sim.rt, "strategy:A").get("state").unwrap().get("high_water"), Some(&peak));
    check(&mut sim.rt, "account", "9999.99", "0.01", false);
    let origin = |sim: &Sim, log: &[DomainEvent], contract: &str| {
        crate::history::project_test_inventory(sim.rt.core(), log, contract).unwrap()
    };
    let inventory = origin(&sim, &log, "active-A");
    let rows = inventory.as_array().unwrap();
    assert_eq!(rows.len(), 1);
    for (key, expected) in [
        ("asset", "BTC"), ("quote", "USDT"), ("held", "6"), ("held_cost", "2.4"),
        ("held_entry_fee", "0.006"), ("elsewhere", "4"), ("elsewhere_cost", "1.6"),
        ("elsewhere_entry_fee", "0.004"), ("transferred_out", "4"), ("returned", "0"),
    ] {
        assert_eq!(rows[0].str_field(key), Ok(expected), "{key}");
    }
    trade(&mut sim, "B", 2, Side::Sell, "4", "0");
    settle_protected_desk(&mut sim, &mut log);
    assert_eq!(origin(&sim, &log, "active-B"), Json::array(vec![]));
    let after = origin(&sim, &log, "active-A");
    let row = &after.as_array().unwrap()[0];
    assert_eq!(row.str_field("elsewhere"), Ok("0"));
    assert_eq!(row.str_field("elsewhere_entry_fee"), Ok("0"));
    assert_eq!(row.str_field("transferred_out"), Ok("4"));
    let ledger = sim.rt.core().ledger();
    assert_eq!(ledger.total(&AssetId::new("BTC").unwrap()).unwrap(), Cash::parse("6").unwrap());
    assert_eq!(ledger.strategy(&recipient).unwrap().assets.balance(&AssetId::new("USDT").unwrap()).free,
        Cash::parse("21.6").unwrap());
    let mut cold = opening;
    cold.replay_events(&log).unwrap();
    let mut restored = EconomicCore::from_recovery_image(checkpoint).unwrap();
    restored.replay_events(&log[prefix..]).unwrap();
    assert_eq!(cold.semantic_digest(), sim.rt.core().semantic_digest());
    assert_eq!(restored.semantic_digest(), cold.semantic_digest());
    let mut restart = restart_protected_at(&sim, &restored, log.last().unwrap(), "0.4");
    for current in [&mut sim, &mut restart] {
        check(&mut current.rt, "account", "9999.99", "0.01", false);
        check(&mut current.rt, "strategy:B", "21.6", "0", false);
        mark(&mut current.rt, "0.35");
        settle_protected_desk(current, &mut Vec::new());
        check(&mut current.rt, "account", "9999.69", "0.31", false);
        check(&mut current.rt, "strategy:A", "78.09", "0.31", true);
        check(&mut current.rt, "strategy:B", "21.6", "0", false);
    }
}

#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn c5_registered_claim_prices_after_first_fill_on_both_sides_of_policy_start() {
    use myrmeon_core::event::{Level, MarketCut};
    for hot in [false, true] {
        let (mut sim, _, grant) = desk_setup_product(Mode::LiveControlled, Product::PredictionClaim);
        propose(&mut sim.rt, grant);
        let mut log = sim.ack_events();
        let scopes = ["account", "strategy:desk-tickets"];
        sim.rt.config.execution_risk = Some(Json::object().set("policies", Json::array(
            scopes.iter().map(|s| Json::object().set("scope", Json::str(*s))
                .set("daily_loss", Json::str("1"))).collect()
        )));
        if hot {
            protection::init(&mut sim.rt, None).unwrap();
            settle_protected_desk(&mut sim, &mut log);
        }
        let id = InstrumentId::new("pm.extra").unwrap();
        let mono = sim.rt.authority.now();
        let logical = sim.rt.visible_time(&mono, None);
        let spec = Json::object().set("market", Json::object()).set("asset_id", Json::str("512"))
            .set("tick_size", Json::str("0.001")).set("fee_upper_bps", Json::int(100));
        sim.rt.core_mut().register_personal_market(&id, &spec, &logical, &mono).unwrap();
        protection::registered_pair(&mut sim.rt);
        sim.rt.config.spot_instruments.insert(id.as_str().into(), (id.as_str().into(), Default::default()));
        if hot {
            protection::loss::published(&mut sim.rt, &id).unwrap();
        } else {
            protection::init(&mut sim.rt, None).unwrap();
        }
        flush_core_events(&mut sim.rt);
        settle_protected_desk(&mut sim, &mut log);
        let policy = |rt: &mut Runtime, scope| protected_desk_status(rt, scope).get("policy").unwrap().clone();
        let equity = |row: &Json| Cash::parse(row.get("valuation").unwrap().str_field("equity").unwrap()).unwrap();
        let before = scopes.map(|s| equity(&policy(&mut sim.rt, s)));
        let order = manual_fixture_order(&mut sim.rt, 1, id.as_str(), Side::Buy, "10");
        let report = accept_identified(&mut sim.rt, &order, EXIT_CLAIM_HASH);
        apply_sale_report(&mut sim.rt, VenueReport {
            kind: VenueReportKind::Filled, qty: Qty::parse("10").unwrap(),
            gross_quote: Some(Cash::parse("5").unwrap()), native_trade_id: Some(format!("137:0x{:064x}:0", 189)),
            fee: Cash::parse("0.01").unwrap(), ..report
        });
        flush_core_events(&mut sim.rt);
        settle_protected_desk(&mut sim, &mut log);
        for s in scopes {
            let view = policy(&mut sim.rt, s);
            assert_eq!(view.bool_field("restricted"), Ok(true));
            assert_eq!(view.bool_field("valuation_fresh"), Ok(false));
        }
        let mono = sim.rt.authority.now();
        let time = sim.rt.visible_time(&mono, None);
        sim.rt.execution_books.insert(id.clone(), MarketCut {
            venue: VenueId::new("polymarket").unwrap(), instrument: id.clone(),
            cut_ref: myrmeon_core::core::cut_ref("new-bid", time.ticks_ns as u64, &sim.rt.timeline).unwrap(),
            bids: vec![Level { price: Price::parse("0.45").unwrap(), qty: Qty::parse("10").unwrap() }],
            asks: vec![], last_price: None,
        });
        protection::loss::price(&mut sim.rt, &id);
        settle_protected_desk(&mut sim, &mut log);
        for (s, prior) in scopes.into_iter().zip(before) {
            let view = policy(&mut sim.rt, s);
            assert_eq!(view.bool_field("valuation_fresh"), Ok(true));
            assert_eq!(prior.checked_sub(equity(&view)).unwrap(), Cash::parse("0.51").unwrap());
            assert_eq!(view.bool_field("restricted"), Ok(false));
        }
        sim.rt.config.spot_instruments.get_mut(id.as_str()).unwrap().0 = "wrong".into();
        assert!(protection::loss::published(&mut sim.rt, &id).is_err());
        assert_eq!(sim.rt.protection.wait_reason(&sim.rt), "ACCOUNT_CONFLICT");
    }
}

#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn position_transfer_refreshes_manual_and_enables_inventory_only_recipient_at_current_bid() {
    use myrmeon_core::event::{Level, MarketCut};
    let (mut sim, _, grant) = desk_setup_product(Mode::LiveControlled, Product::PredictionClaim);
    propose(&mut sim.rt, grant);
    let mut log = sim.ack_events();
    let order = manual_fixture_order(&mut sim.rt, 1, CLAIM, Side::Buy, "10");
    let report = accept_identified(&mut sim.rt, &order, EXIT_CLAIM_HASH);
    apply_sale_report(&mut sim.rt, VenueReport {
        kind: VenueReportKind::Filled, qty: Qty::parse("10").unwrap(),
        gross_quote: Some(Cash::parse("5").unwrap()), native_trade_id: Some(format!("137:0x{:064x}:0", 188)),
        fee: Cash::parse("0.01").unwrap(), ..report
    });
    flush_core_events(&mut sim.rt);
    log.extend(sim.ack_events());
    let instrument = InstrumentId::new(CLAIM).unwrap();
    let mono = sim.rt.authority.now();
    let time = sim.rt.visible_time(&mono, None);
    sim.rt.execution_books.insert(instrument.clone(), MarketCut {
        venue: VenueId::new("polymarket").unwrap(), instrument: instrument.clone(),
        cut_ref: myrmeon_core::core::cut_ref("claim-bid", time.ticks_ns as u64, &sim.rt.timeline).unwrap(),
        bids: vec![Level { price: Price::parse("0.5").unwrap(), qty: Qty::parse("10").unwrap() }],
        asks: vec![], last_price: None,
    });
    sim.rt.config.execution_risk = Some(Json::object().set("policies", Json::array(vec![
        Json::object().set("scope", Json::str("strategy:desk-tickets")).set("daily_loss", Json::str("1")),
        Json::object().set("scope", Json::str("account")).set("daily_loss", Json::str("1")),
    ])));
    protection::init(&mut sim.rt, None).unwrap();
    settle_protected_desk(&mut sim, &mut log);
    let read = |rt: &mut Runtime, scope| protected_desk_status(rt, scope)
        .get("policy").unwrap().get("valuation").unwrap().clone();
    let before = read(&mut sim.rt, "strategy:desk-tickets");
    let revision = sim.rt.core().financial_revision();
    propose(&mut sim.rt, cmd("TRANSFER_POSITION")
        .set("strategy_id", Json::str("B")).set("allocation_id", Json::str("B"))
        .set("task_id", Json::str("desktop")).set("instrument", Json::str(CLAIM))
        .set("asset", Json::str(CLAIM)).set("financial_revision", Json::int(revision as i64))
        .set("sources", Json::array(vec![Json::object().set("source_strategy", Json::str("desk-tickets"))
            .set("quantity", Json::str("4"))])));
    settle_protected_desk(&mut sim, &mut log);
    let projection = crate::history::test_order_movements(sim.rt.core(), &log, "desk-tickets").unwrap();
    assert_eq!(projection.str_field("product"), Ok("PREDICTION_CLAIM"));
    let lots = projection.get("origin_inventory").unwrap().as_array().unwrap();
    assert_eq!(lots.len(), 1);
    assert_eq!(lots[0].str_field("held"), Ok("6"));
    assert_eq!(lots[0].str_field("elsewhere"), Ok("4"));
    assert_eq!(lots[0].str_field("held_entry_fee"), Ok("0.006"));
    let movements = projection.get("net_movements").unwrap().as_array().unwrap();
    assert!(movements.iter().any(|m| m.str_field("amount") == Ok("-5.01")));
    let after = read(&mut sim.rt, "strategy:desk-tickets");
    let equity = |view: &Json| Cash::parse(view.str_field("equity").unwrap()).unwrap();
    assert_eq!(equity(&before).checked_sub(equity(&after)).unwrap(), Cash::parse("2").unwrap());
    assert_eq!(after.str_field("net_daily_loss"), Ok("0"));
    assert_eq!(read(&mut sim.rt, "account").str_field("net_daily_loss"), Ok("0"));
    let activate = cmd("RISK_SET").set("scope", Json::str("strategy:B"))
        .set("metric", Json::str("daily_loss")).set("value", Json::str("0.1"))
        .set("reason", Json::str("first valuation")).set("expected_revision", Json::int(0))
        .set("financial_revision", Json::int(sim.rt.core().financial_revision() as i64));
    protection::loss::command(&mut sim.rt, "private-operator", None, &activate).unwrap();
    settle_protected_desk(&mut sim, &mut log);
    assert_eq!(read(&mut sim.rt, "strategy:B").str_field("equity"), Ok("2"));
    sim.rt.execution_books.get_mut(&instrument).unwrap().bids[0].price = Price::parse("0.45").unwrap();
    protection::loss::price(&mut sim.rt, &instrument);
    settle_protected_desk(&mut sim, &mut log);
    assert_eq!(read(&mut sim.rt, "strategy:B").str_field("net_daily_loss"), Ok("0.2"));
    assert_eq!(read(&mut sim.rt, "strategy:desk-tickets").str_field("net_daily_loss"), Ok("0.3"));
    assert_eq!(read(&mut sim.rt, "account").str_field("net_daily_loss"), Ok("0.5"));
}
