use super::*;
use crate::polymarket::{
    clob::tests::{peer, request_head, respond},
    signing::l2_signature,
};
use alloy_primitives::{keccak256, U256};
use alloy_sol_types::SolValue;
use myrmeon_core::{
    core::{cut_ref, descriptor_for, proposal_for, EconomicCore, EconomicCoreConfig},
    event::{Action, TransportFact, TransportKind},
    ids::{
        ChannelId, DecisionKey, DecisionSlot, LogicalRunId, ScopeId, SendAttemptId, StrategyId,
        TriggerKey,
    },
    multidomain::{AuthenticatedSession, MultiDomain, StrategyDomainAuthorization},
    risk::{CapitalAuthorization, RiskLimits},
    time::MonoTime,
};
use std::{
    io::Read,
    net::{TcpListener, TcpStream},
    sync::Mutex,
    time::Instant,
};

fn market(resting: bool) -> Json {
    Json::object()
            .set("version", Json::str(if resting { "v1" } else { "v2" }))
            .set("id", Json::str("101"))
            .set("conditionId", Json::str(format!("0x{:064x}", 512)))
            .set(
                "positionIds",
                Json::array(vec![Json::str("512"), Json::str("513")]),
            )
            .set("negRisk", Json::Bool(false))
            .set("outcomes", Json::str(r#"["Yes","No"]"#))
            .set("clobTokenIds", Json::str(r#"["17","18"]"#))
}

pub(super) fn claim(resting: bool) -> OutcomeAsset {
    market_outcomes(&market(resting)).unwrap().remove(0)
}

#[test]
fn tick_precision_is_local_and_recovers_without_repricing() {
    let mut rules = MarketRules::default();
    let a = claim(true).instrument;
    let b = InstrumentId::new("unaffected").unwrap();
    let tick = Price::parse("0.01").unwrap();
    let parse = |s| super::super::amounts::tick_rule("tick_size", s);
    assert!(tick_field(&Json::object(), "tick_size").unwrap_err().to_string().contains("tick_size=<missing>"));
    assert_eq!(parse("1e-8").unwrap().raw(), 1);
    for raw in ["1e-9", "1e-10", "1e-12"] {
        rules.observe(&a, 2, parse(raw));
        let error = rules.current(&a, tick).unwrap_err().to_string();
        assert!(error.contains(raw) && error.contains("tick_size") && error.contains("0.00000001"));
        assert_eq!(rules.current(&b, tick).unwrap(), tick);
    }
    rules.observe(&a, 3, parse("0.0100000000"));
    rules.observe(&a, 2, parse("1e-9"));
    assert_eq!(rules.current(&a, tick).unwrap(), tick);
    let target = |amount| OrderTarget::BuyCollateral(Cash::parse(amount).unwrap());
    let price = Price::parse("0.5").unwrap();
    rules.validate(&a, tick, target("92233720368.54"), price).unwrap();
    assert!(rules.validate(&a, tick, target("92233720368.55"), price).is_err());
}

fn text(value: impl std::fmt::LowerHex) -> Json {
    Json::str(format!("{value:#x}"))
}

pub(super) fn allowance_snapshot(claim: &OutcomeAsset, wallet: Wallet, side: Side, path: &str) -> Json {
    let route = claim.route().unwrap();
    let expected = match side {
        Side::Buy => wallet.balance_path("COLLATERAL", None),
        Side::Sell => wallet.balance_path(route.allowance_asset, Some(&claim.asset_id)),
    };
    assert_eq!(path, expected);
    let rows = Json::object().set(route.exchange, Json::str(U256::MAX.to_string()));
    Json::object().set("balance", Json::str("100000000")).set("allowances", rows)
}

pub(super) fn operator_reply(claim: &OutcomeAsset, wallet: Wallet, params: &[Json]) -> Json {
    assert_eq!(params.len(), 2);
    assert_eq!(params[1].as_str(), Some("latest"));
    let route = claim.route().unwrap();
    let operator: Address = route.exchange.parse().unwrap();
    let mut bytes = keccak256(b"isApprovedForAll(address,address)")[..4].to_vec();
    bytes.extend((wallet.funder, operator).abi_encode_params());
    assert_eq!(params[0].str_field("to").unwrap(), route.ledger.to_ascii_lowercase());
    assert_eq!(params[0].str_field("data").unwrap(), format!("0x{}", alloy_primitives::hex::encode(bytes)));
    Json::str(format!("0x{:064x}", 1))
}

pub(super) fn read_request(stream: &mut impl Read) -> (String, String, Vec<u8>) {
    let head = request_head(stream);
    let path = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .to_owned();
    let len = header(&head, "content-length").unwrap().parse().unwrap();
    let mut body = vec![0; len];
    stream.read_exact(&mut body).unwrap();
    (head, path, body)
}

pub(super) fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

pub(super) fn serve(
    listener: TcpListener,
    handler: impl Fn(TcpStream) + Send + 'static,
) -> (mpsc::Sender<()>, thread::JoinHandle<()>) {
    listener.set_nonblocking(true).unwrap();
    let (stop, stopped) = mpsc::channel();
    let join = thread::spawn(move || loop {
        match listener.accept() {
            Ok((tcp, _)) => {
                tcp.set_nonblocking(false).unwrap();
                handler(tcp);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                match stopped.recv_timeout(Duration::from_millis(2)) {
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    _ => break,
                }
            }
            Err(e) => panic!("controlled listener: {e}"),
        }
    });
    (stop, join)
}

#[derive(Default)]
struct VenueState {
    hash: Option<B256>,
    metadata: B256,
    posts: u32,
    gets: u32,
    fail_order_read: bool,
    stale_partial_qty: bool,
    wrong_partial_fee: bool,
    second_fill: bool,
    probe: Option<Probe>,
    probe_reads: Vec<Probe>,
    exact_receipts: Vec<B256>,
    unbound: Option<DiscoveryFailure>,
    discovery_pages: usize,
    receipt_reads: u32,
    cancels: u32,
    matched: bool,
    finalized: bool,
    venue_time_s: u64,
}

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
enum Probe {
    Zero,
    CompetingHash,
    ReceiptFailure,
    PageFailure,
    OpenFailure,
    Lower,
    Changed,
    Missing,
    Exact,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Retry {
    Running,
    Resumed,
    ColdReceipt,
    ColdPage,
    ColdOpen,
    Unbound(DiscoveryFailure),
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum DiscoveryFailure {
    Order,
    Page,
    Omission,
    Monitor,
    ColdWitness,
    ColdContinuation,
    MonitorWitness,
    MonitorContinuation,
    CompetingHash,
}

impl DiscoveryFailure {
    fn monitor_only(self) -> bool {
        matches!(self, Self::Monitor | Self::MonitorWitness | Self::MonitorContinuation)
    }

    fn interruption(self) -> Option<&'static str> {
        match self {
            Self::ColdWitness | Self::MonitorWitness | Self::CompetingHash => Some("POLYGON_READ_RPC_UNAVAILABLE"),
            Self::ColdContinuation | Self::MonitorContinuation => Some("read-only CLOB status 503"),
            _ => None,
        }
    }
}

#[test]
fn controlled_resting_order_survives_lost_ack_and_cancels_after_partial_finality() {
    controlled_order(OrderKind::Gtc, K::Unknown);
}

#[test]
fn controlled_gtd_recovers_expiration_and_partial_fill() {
    controlled_order(OrderKind::Gtd, K::Unknown);
}

#[test]
fn controlled_budget_fok_settles_full_principal() {
    controlled_order(OrderKind::Fok, K::Accepted);
}

#[test]
fn controlled_budget_fok_rejection_releases_total() {
    controlled_order(OrderKind::Fok, K::Rejected);
}

#[test]
fn controlled_budget_fak_partial_releases_remainder() {
    controlled_order(OrderKind::Fak, K::Accepted);
}

#[test]
fn controlled_budget_fok_ignores_foreign_rejection_and_owner() {
    controlled_order(OrderKind::Fok, K::Unknown);
}

#[test]
fn controlled_gtc_sell_recovers_partial_fill_and_releases_only_unsold_shares() {
    controlled_side(OrderKind::Gtc, K::Unknown, Side::Sell);
}

fn controlled_order(kind: OrderKind, initial: K) {
    controlled_side(kind, initial, Side::Buy);
}

fn controlled_side(kind: OrderKind, initial: K, side: Side) {
    controlled_fill(kind, initial, side, true);
}

#[test]
fn controlled_thirty_minute_sell_expires_after_partial_fill() {
    controlled_fill(OrderKind::Gtd, K::Unknown, Side::Sell, true);
}

#[test]
fn controlled_thirty_minute_sell_expires_without_fill() {
    controlled_fill(OrderKind::Gtd, K::Unknown, Side::Sell, false);
}

fn controlled_fill(kind: OrderKind, initial: K, side: Side, partial_fill: bool) {
    controlled_case(kind, initial, side, partial_fill, None, None);
}

#[test]
fn interrupted_partial_prediction_controlled() {
    controlled_case(OrderKind::Gtc, K::Unknown, Side::Buy, true, Some(Mode::LiveControlled), None);
}

#[test]
fn interrupted_partial_prediction_live_rules_on_loopback() {
    controlled_case(OrderKind::Gtc, K::Unknown, Side::Buy, true, Some(Mode::Live), None);
}

fn interrupted_bound(retry: Retry) {
    controlled_case(OrderKind::Gtc, K::Unknown, Side::Buy, true, Some(Mode::LiveControlled), Some(retry));
}

#[test]
fn interrupted_bound_running_receipt() { interrupted_bound(Retry::Running); }

#[test]
fn interrupted_bound_resumed_receipt() { interrupted_bound(Retry::Resumed); }

#[test]
fn interrupted_bound_cold_receipt() { interrupted_bound(Retry::ColdReceipt); }

#[test]
fn interrupted_bound_cold_page() { interrupted_bound(Retry::ColdPage); }

#[test]
fn interrupted_bound_cold_open_increase() { interrupted_bound(Retry::ColdOpen); }

#[test]
fn discovery_bound_cold_order_get_fails() { interrupted_bound(Retry::Unbound(DiscoveryFailure::Order)); }

#[test]
fn discovery_bound_cold_page_fails_after_stale_zero() { interrupted_bound(Retry::Unbound(DiscoveryFailure::Page)); }

#[test]
fn discovery_bound_successful_empty_scan_cannot_supersede_receipts() {
    interrupted_bound(Retry::Unbound(DiscoveryFailure::Omission));
}

#[test]
fn discovery_bound_monitor_resolves_hash_without_a_cold_pass() {
    interrupted_bound(Retry::Unbound(DiscoveryFailure::Monitor));
}

#[test]
fn discovery_bound_budget_fak_preserves_verified_fills() {
    controlled_case(OrderKind::Fak, K::Accepted, Side::Buy, true, Some(Mode::LiveControlled),
        Some(Retry::Unbound(DiscoveryFailure::Page)));
}

#[test]
fn discovery_bound_cold_third_witness_fails() {
    interrupted_bound(Retry::Unbound(DiscoveryFailure::ColdWitness));
}

#[test]
fn discovery_bound_cold_continuation_fails() {
    interrupted_bound(Retry::Unbound(DiscoveryFailure::ColdContinuation));
}

#[test]
fn discovery_bound_monitor_third_witness_fails() {
    interrupted_bound(Retry::Unbound(DiscoveryFailure::MonitorWitness));
}

#[test]
fn discovery_bound_monitor_continuation_fails() {
    interrupted_bound(Retry::Unbound(DiscoveryFailure::MonitorContinuation));
}

#[test]
fn discovery_bound_budget_fak_continuation_fails() {
    controlled_case(OrderKind::Fak, K::Accepted, Side::Buy, true, Some(Mode::LiveControlled),
        Some(Retry::Unbound(DiscoveryFailure::ColdContinuation)));
}

#[test]
fn discovery_bound_conflicting_hash_after_interruption_stays_unresolved() {
    interrupted_bound(Retry::Unbound(DiscoveryFailure::CompetingHash));
}

fn check_discovery(
    failure: DiscoveryFailure,
    mut transport: Transport,
    state: &Mutex<VenueState>,
    observed: &mpsc::Receiver<VenueAdapterEvent>,
    core: &mut EconomicCore,
    id: myrmeon_core::ids::LogicalOrderId,
    logical: &LogicalTime,
    mono: &MonoTime,
) {
    // A fresh private identity directory plus the pre-reply journal leave
    // both native keys absent. Only finalized intent receipts can bind it.
    Arc::get_mut(&mut transport.client).unwrap().order_identities.push("empty");
    let original = core.order(&id).unwrap().clone();
    assert!(original.venue_order_id.is_none() && original.fills.is_empty());
    assert_eq!(original.reserved_cash, Cash::parse("1.515").unwrap());
    assert_eq!(transport.client.tracked_order(&original).unwrap().0.order, B256::ZERO);
    let native = {
        let mut peer = state.lock().unwrap();
        peer.unbound = Some(failure);
        peer.probe = Some(Probe::Zero);
        peer.fail_order_read = failure == DiscoveryFailure::Order;
        peer.hash.unwrap()
    };
    let txs = BTreeSet::from([B256::repeat_byte(0x5a), B256::repeat_byte(0x5b)]);
    let mut resting = if failure.monitor_only() {
        RestingRecovery::default()
    } else {
        let (report, resting) = transport.client.recovery_with_resting(core, &MarketCheck::default()).unwrap();
        assert_eq!(report.orders[0].state, crate::recovery::RecoveryOrderState::Unknown);
        assert!(report.evidence.trades.is_empty() && report.evidence.terminals.is_empty());
        let bound = resting.0.get(original.client_order_id.as_str()).unwrap();
        let discovered = bound.bounds.discovery.as_ref().unwrap();
        assert_eq!(discovered.order, native);
        assert_eq!(discovered.receipts.keys().copied().collect::<BTreeSet<_>>(), txs);
        if let Some(reason) = failure.interruption() {
            assert!(report.orders[0].issue.as_ref().unwrap().contains(reason));
            assert!(report.orders[0].venue_order_id.is_none());
            assert_eq!(bound.tracked.order, B256::ZERO);
            assert!(state.lock().unwrap().probe_reads.is_empty());
        } else {
            assert_eq!(bound.tracked.order, native);
        }
        assert_eq!(bound.bounds.highest, Some(Qty::parse("2").unwrap()));
        assert!(bound.bounds.terminal.is_none());
        assert_eq!(bound.bounds.required, txs);
        let single_page = matches!(failure, DiscoveryFailure::Order | DiscoveryFailure::ColdWitness | DiscoveryFailure::CompetingHash);
        assert_eq!(state.lock().unwrap().discovery_pages, if single_page { 1 } else { 2 });
        resting
    };
    if failure == DiscoveryFailure::CompetingHash {
        let client = &transport.client;
        let mut tracked = client.tracked_order(&original).unwrap().0;
        let mut bounds = resting.take(client, &mut tracked).unwrap();
        // A finalized second hash for this intent cannot disappear on retry.
        for probe in [Probe::CompetingHash, Probe::Exact] {
            state.lock().unwrap().probe = Some(probe);
            let err = client.recover_native_order(&mut tracked, &mut bounds).unwrap_err();
            assert_eq!(recovery_failure_state(&err), crate::recovery::RecoveryOrderState::Conflict);
            assert!(err.to_string().contains(DISCOVERY_CONFLICT));
            assert_eq!(tracked.order, B256::ZERO);
            assert_eq!(bounds.required, txs);
            assert_eq!(bounds.highest, Some(Qty::parse("2").unwrap()));
        }
        assert!(state.lock().unwrap().probe_reads.is_empty());
        assert!(observed.try_recv().is_err());
        assert_eq!(core.order(&id).unwrap(), &original);
        assert!(core.drain_events().is_empty());
        return;
    }
    assert!(transport.resume_with_resting(core, &BTreeSet::new(), resting).unwrap().is_empty());
    let diagnostic = |expected_code: &str, expected: &str| match observed.recv_timeout(Duration::from_secs(6)).unwrap() {
        VenueAdapterEvent::Error { code, detail } => {
            assert_eq!(code, expected_code);
            assert!(detail.contains(expected), "unexpected evidence failure {detail}");
        }
        other => panic!("premature discovery settlement {other:?}"),
    };
    if let Some(reason) = failure.interruption() {
        let recovering = "POLYMARKET_RECOVERY_PENDING";
        if failure.monitor_only() { diagnostic(recovering, reason); }
        // The peer offers A alone on both scans and CANCELED at one. Discovery
        // must stop before the order GET, retaining the separate receipt for B.
        diagnostic(recovering, "missing finalized CLOB discovery transaction");
        {
            let mut peer = state.lock().unwrap();
            assert!(peer.probe_reads.is_empty());
            peer.probe = Some(Probe::Changed);
            peer.wrong_partial_fee = true;
        }
        diagnostic(recovering, "discovery receipt changed");
        let mut peer = state.lock().unwrap();
        assert!(peer.probe_reads.is_empty());
        peer.wrong_partial_fee = false;
        peer.probe = Some(Probe::Zero);
    }
    let pending = |expected: &str| diagnostic("POLYMARKET_RECONCILIATION_PENDING", expected);
    pending("cumulative regressed");
    state.lock().unwrap().probe = Some(Probe::Missing);
    pending("transaction missing");
    {
        let mut peer = state.lock().unwrap();
        peer.probe = Some(Probe::Changed);
        peer.wrong_partial_fee = true;
    }
    pending("discovery receipt changed");
    assert_eq!(core.order(&id).unwrap(), &original);
    assert!(core.drain_events().is_empty());
    {
        let mut peer = state.lock().unwrap();
        peer.wrong_partial_fee = false;
        peer.probe = Some(Probe::Exact);
    }
    let VenueAdapterEvent::Reports(rows) = observed.recv_timeout(Duration::from_secs(6)).unwrap()
        else { panic!("missing exact discovery receipts") };
    assert_eq!(rows.len(), 2);
    for (offset, row) in rows.iter().enumerate() {
        assert_eq!(row.kind, K::PartiallyFilled);
        assert_eq!(row.venue_order_id, format!("{native:#x}"));
        assert_eq!(row.native_trade_id, Some(format!("137:{:#x}:{}", B256::repeat_byte(0x5a + offset as u8), 5 + offset)));
        core.apply_report(row, logical, mono).unwrap();
    }
    assert_eq!(core.order(&id).unwrap().reserved_cash, Cash::parse("0.51").unwrap());
    let end = receive(observed);
    assert_eq!((end.kind, end.qty), (K::Canceled, Qty::parse("2").unwrap()));
    core.apply_report(&end, logical, mono).unwrap();
    let settled = core.order(&id).unwrap();
    assert_eq!(settled.fills.len(), 2);
    assert_eq!(settled.fees, Cash::parse("0.005").unwrap());
    assert_eq!(settled.reserved_cash, Cash::ZERO);
    assert_eq!(settled.released, Cash::parse("0.51").unwrap());
    drop(transport);
    assert!(observed.try_recv().is_err());
    let peer = state.lock().unwrap();
    assert_eq!(peer.exact_receipts.len(), 2);
    assert_eq!(peer.exact_receipts.iter().copied().collect::<BTreeSet<_>>(), txs);
    assert_eq!((peer.posts, peer.cancels), (1, 0));
}

fn controlled_case(kind: OrderKind, initial: K, side: Side, partial_fill: bool,
    lifecycle_mode: Option<Mode>, retry: Option<Retry>) {
    let lifecycle = lifecycle_mode.is_some();
    let mode = lifecycle_mode.unwrap_or(Mode::LiveControlled);
    let sell = side == Side::Sell;
    let timed_sell = sell && kind == OrderKind::Gtd;
    let reject = initial == K::Rejected;
    let foreign = !kind.rests() && initial == K::Unknown;
    use myrmeon_core::oms::OrderState;
    let reviewed_at_s = now_ms().unwrap() / 1000;
    let expiration = (kind == OrderKind::Gtd).then_some((reviewed_at_s + 1800) as i64);
    let terms = OrderTerms::new(kind, expiration, kind.rests()).unwrap();
    let fok = kind == OrderKind::Fok;
    let total = Cash::parse(if lifecycle { "1.515" } else if fok { "2.02" } else { "5.05" }).unwrap();
    const SECRET: &[u8] = b"public-fixture-only";
    let base = claim(kind.rests());
    let key = SigningKey::from_slice(&[0x11; 32]).unwrap();
    let wallet = Wallet::eoa(eoa_address(&key));
    let native = NativeOrder {
        order_type: kind.as_str().into(),
        expiration,
        post_only: kind.rests().then_some(true),
        ..Default::default()
    };
    let (price_str, tick_str, size_str) = if timed_sell {
        ("0.012", "0.001", "15")
    } else if lifecycle {
        ("0.5", "0.01", "3")
    } else {
        ("0.5", "0.01", "10")
    };
    let price = Price::parse(price_str).unwrap();
    let tick = Price::parse(tick_str).unwrap();
    let qty = Qty::parse(size_str).unwrap();
    let state = Arc::new(Mutex::new(VenueState::default()));
    let tx = B256::repeat_byte(0x5a);
    let tx2 = B256::repeat_byte(0x5b);
    let unrelated = B256::repeat_byte(0x5c);
    let block = B256::repeat_byte(0x76);
    let clob = TcpListener::bind("127.0.0.1:0").unwrap();
    let clob_addr = clob.local_addr().unwrap();
    let rpc = TcpListener::bind("127.0.0.1:0").unwrap();
    let rpc_addr = rpc.local_addr().unwrap();
    let dir = std::env::temp_dir().join(format!(
        "myrmeon-pm-native-test-{}-{}",
        std::process::id(),
        jsonutil::now_ns()
    ));

    let account = AccountId::new("controlled-wallet").unwrap();
    let quote = AssetId::new("pUSD").unwrap();
    let strategy = StrategyId::new("claims").unwrap();
    let venue = VenueId::new("polymarket").unwrap();
    let timeline = TimelineId::new("controlled").unwrap();
    let run = LogicalRunId::new("claims-test").unwrap();
    let scope = format!("polymarket-{}", base.instrument);
    let config = EconomicCoreConfig {
        descriptor: descriptor_for(
            "controlled",
            "local-risk",
            mode,
            "polymarket",
            account.as_str(),
            base.instrument.as_str(),
            Product::PredictionClaim,
            &[base.instrument.as_str(), "pUSD"],
        )
        .unwrap(),
        base: AssetId::new(base.instrument.as_str()).unwrap(),
        quote: quote.clone(),
        fee_bps: Bps(100),
        limits: RiskLimits::default(),
        capital: CapitalAuthorization::fixed(Cash::parse("20").unwrap()),
        client_namespace: "controlled.claims".into(),
        logical_run: run.clone(),
        next_client_ordinal: 1,
        order_deadline_ns: 5_000_000_000,
        risk_contract_version: "risk/1".into(),
    };
    let mut core = EconomicCore::new(config, timeline.clone()).unwrap();
    core.install_balance(&quote, Cash::parse("20").unwrap())
        .unwrap();
    core.allocate(&strategy, &quote, Cash::parse("20").unwrap())
        .unwrap();
    if sell {
        let token = AssetId::new(base.instrument.as_str()).unwrap();
        let inventory = Cash::parse(size_str).unwrap();
        core.install_balance(&token, inventory).unwrap();
        core.allocate_inventory(&strategy, &token, inventory, Cash::parse("4").unwrap())
            .unwrap();
    }
    let make_proposal = |seq: u64, action: Action| {
        let cut = cut_ref(&scope, seq, &timeline).unwrap();
        let trigger = TriggerKey {
            mode,
            logical_run: run.clone(),
            scope: ScopeId::new(&scope).unwrap(),
            schedule_digest: Digest::of(b"polymarket native fixture"),
            channel: ChannelId::new("book").unwrap(),
            canonical_occurrence_key: seq.to_string(),
        };
        let key = DecisionKey {
            strategy_id: strategy.clone(),
            strategy_version: "1".into(),
            trigger_digest: trigger.digest(),
            predecessor_revision: 0,
            decision_slot: DecisionSlot(1),
        };
        proposal_for(
            key,
            trigger,
            cut,
            strategy.clone(),
            run.clone(),
            1,
            0,
            vec![action],
        )
    };
    let place = make_proposal(
        1,
        Action::PlaceNative {
            venue: venue.clone(),
            instrument: base.instrument.clone(),
            product: Product::PredictionClaim,
            side,
            price,
            qty: if kind.rests() { qty } else { Qty::ZERO },
            total_pusd: (!kind.rests()).then_some(total),
            reduce_only: false,
            native_order: native.clone(),
        },
    );
    let mono = MonoTime::new("test-boot", 1_000);
    let approval = core
        .admit_at_trigger_deadline(
            &place,
            &place.cut_ref.logical_time,
            &mono,
            Some(price),
            2_000,
        )
        .unwrap()
        .order_refs
        .remove(0);
    if kind.rests() {
        let order = core.order(&approval.logical_order_id).unwrap();
        assert!(order.buy_budget.is_none());
        let expected = if sell {
            (Cash::ZERO, Cash::parse(size_str).unwrap())
        } else {
            (total, Cash::ZERO)
        };
        assert_eq!((order.reserved_cash, order.reserved_qty), expected);
    }
    let attempt = SendAttemptId::derive(approval.logical_order_id, 1, 0);
    let metadata = B256::from(*approval.logical_order_id.0.as_bytes());
    let fact = TransportFact {
        writer_id: "controlled-socket".into(),
        writer_sequence: 1,
        attempt_id: attempt,
        logical_order_id: approval.logical_order_id,
        kind: TransportKind::WriterStarted,
        wire_digest: Digest::of(b"fixture"),
        clock: mono.clone(),
        causal_ref: None,
    };
    core.install_transport_fact(&fact, &place.cut_ref.logical_time, &mono)
        .unwrap();

    let (clob_stop, clob_thread) = serve(clob, {
        let claim = base.clone();
        let key = key.clone();
        let state = state.clone();
        move |tcp| {
            let mut tls = peer(tcp);
            let (head, path, body) = read_request(&mut tls);
            let method = head
                .lines()
                .next()
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap();
            let timestamp = header(&head, "poly_timestamp").unwrap().parse().unwrap();
            let target = path.split('?').next().unwrap();
            assert_eq!(header(&head, "poly_api_key"), Some(OWNER));
            assert_eq!(
                header(&head, "poly_address"),
                Some(wallet.signer.to_checksum(None).as_str())
            );
            assert_eq!(
                header(&head, "poly_signature"),
                Some(
                    l2_signature(SECRET, timestamp, method, target, &body)
                        .unwrap()
                        .as_str()
                )
            );
            let mut state = state.lock().unwrap();
            let response = match (method, target) {
                ("GET", "/balance-allowance") => allowance_snapshot(&claim, wallet, side, &path),
                ("POST", "/order") => {
                    let order = Json::parse(std::str::from_utf8(&body).unwrap()).unwrap();
                    assert_eq!(order.str_field("orderType"), Ok(kind.as_str()));
                    assert_eq!(
                        order.get("postOnly").and_then(Json::as_bool),
                        Some(kind.rests())
                    );
                    let wire = order.get("order").unwrap();
                    assert_eq!(wire.str_field("side"), Ok(side.as_str()));
                    assert_eq!(wire.str_field("tokenId"), Ok(claim.asset_id.as_str()));
                    assert_eq!(
                        wire.str_field("makerAmount"),
                        Ok(if lifecycle { "1500000" } else if timed_sell { "15000000" } else if sell { "10000000" } else if fok { "2000000" } else { "5000000" })
                    );
                    assert_eq!(
                        wire.str_field("takerAmount"),
                        Ok(if lifecycle { "3000000" } else if timed_sell { "180000" } else if sell { "5000000" } else if fok { "4000000" } else { "10000000" })
                    );
                    assert_eq!(
                        wire.str_field("expiration"),
                        Ok(terms.expiration_s.to_string().as_str())
                    );
                    assert_eq!(
                        wire.str_field("metadata"),
                        Ok(format!("{metadata:#x}").as_str())
                    );
                    let expected = signed_order_for_intent(
                        &claim,
                        if kind.rests() {
                            OrderTarget::Shares(side, qty)
                        } else {
                            OrderTarget::BuyCollateral(
                                Cash::parse(if lifecycle { "1.5" } else if fok { "2" } else { "5" }).unwrap(),
                            )
                        },
                        price,
                        tick,
                        u64::from_be_bytes(attempt.0.as_bytes()[..8].try_into().unwrap()) >> 11,
                        wire.str_field("timestamp").unwrap().parse().unwrap(),
                        OWNER,
                        &key,
                        wallet,
                        metadata,
                        terms,
                    )
                    .unwrap();
                    assert_eq!(body, expected.body.as_bytes());
                    state.hash = Some(expected.order_hash.parse().unwrap());
                    state.metadata = metadata;
                    state.posts += 1;
                    if foreign {
                        state.matched = true;
                        let reply=Json::object().set("success",Json::Bool(false)).set("orderID",text(B256::repeat_byte(0x77))).set("errorMsg",Json::str("order couldn't be fully filled. FOK orders are fully filled or killed."));
                        respond(&mut tls, "200 OK", &reply.canonical_string());
                    } else if !kind.rests() {
                        if reject {
                            respond(
                                &mut tls,
                                "400 Bad Request",
                                r#"{"error":"order couldn't be fully filled. FOK orders are fully filled or killed."}"#,
                            );
                        } else {
                            state.matched = true;
                            let reply = Json::object()
                                .set("success", Json::Bool(true))
                                .set("status", Json::str("matched"))
                                .set("orderID", text(state.hash.unwrap()))
                                .set("transactionsHashes", Json::array(vec![text(tx)]));
                            respond(&mut tls, "200 OK", &reply.canonical_string());
                        }
                    }
                    return; // Resting orders deliberately lose the placement response.
                }
                ("GET", "/data/trades") => {
                    assert!(path.contains(&format!("market={}", claim.condition)));
                    let probe = state.probe;
                    let cursor = if probe == Some(Probe::PageFailure) {
                        // The signed page supplied both hashes before the
                        // invalid continuation made its coverage incomplete.
                        state.probe = Some(Probe::Lower);
                        Json::Null
                    } else { Json::str("LTE=") };
                    let maker = Json::object().set("order_id", text(state.hash.unwrap()));
                    let trade = Json::object()
                        .set("maker_orders", Json::array(vec![maker]))
                        .set("transaction_hash", text(tx));
                    if let Some(failure) = state.unbound {
                        state.discovery_pages += 1;
                        let late = trade.clone().set("transaction_hash", text(tx2));
                        let continuation = matches!(failure, DiscoveryFailure::ColdContinuation | DiscoveryFailure::MonitorContinuation);
                        let first = state.discovery_pages == 1;
                        if continuation && state.discovery_pages == 2 {
                            assert!(path.contains("&next_cursor=next"));
                            state.probe = Some(Probe::Lower);
                            respond(&mut tls, "503 Service Unavailable", "{}");
                            return;
                        }
                        assert!(!path.contains("&next_cursor="));
                        let rows = match (state.discovery_pages, probe) {
                            (1, _) if failure.interruption().is_some() && !continuation => {
                                let other = Json::object().set("transaction_hash", text(unrelated));
                                vec![trade, late, other]
                            }
                            (1, _) => vec![trade, late],
                            (_, Some(Probe::Lower)) => vec![trade],
                            (_, Some(Probe::Zero)) if failure.interruption().is_some() => vec![late, trade.clone(), trade],
                            (_, Some(Probe::Zero)) if failure == DiscoveryFailure::Page => {
                                respond(&mut tls, "503 Service Unavailable", "{}");
                                return;
                            }
                            (_, Some(Probe::Zero)) => vec![],
                            // Retaining just the final discovery transaction would
                            // incorrectly accept this partial history.
                            (_, Some(Probe::Missing)) => vec![late],
                            _ => vec![trade, late],
                        };
                        let next = if continuation && first { "next" } else { "LTE=" };
                        let page = Json::object().set("data",Json::array(rows)).set("next_cursor",Json::str(next));
                        respond(&mut tls, "200 OK", &page.canonical_string());
                        return;
                    }
                    Json::object()
                        .set(
                            "data",
                            Json::array(if foreign && state.gets == 1 {
                                vec![]
                            } else if state.second_fill || probe.is_some_and(|p| !matches!(p, Probe::Lower | Probe::Missing)) {
                                vec![trade.clone(), trade.set("transaction_hash", text(tx2))]
                            } else {
                                vec![trade]
                            }),
                        )
                        .set("next_cursor", cursor)
                }
                ("GET", target) => {
                    let hash = state.hash.unwrap();
                    assert_eq!(target, format!("/data/order/{hash:#x}"));
                    state.gets += 1;
                    if let Some(probe) = state.probe {
                        if state.probe_reads.last() != Some(&probe) { state.probe_reads.push(probe); }
                    }
                    if std::mem::take(&mut state.fail_order_read) {
                        respond(&mut tls, "503 Service Unavailable", "{}");
                        return;
                    }
                    Json::object()
                        .set("id", text(hash))
                        .set(
                            "owner",
                            Json::str(if foreign && state.gets == 1 {
                                "foreign"
                            } else {
                                OWNER
                            }),
                        )
                        .set("maker_address", text(wallet.funder))
                        .set("market", Json::str(&claim.condition))
                        .set("asset_id", Json::str(&claim.asset_id))
                        .set("side", Json::str(side.as_str()))
                        .set("order_type", Json::str(kind.as_str()))
                        .set("expiration", Json::str(terms.expiration_s.to_string()))
                        .set("original_size", Json::str(size_str))
                        .set("price", Json::str(price_str))
                        .set(
                            "size_matched",
                            Json::str(if state.probe == Some(Probe::Zero) { "0" }
                                else if state.probe.is_some_and(|p| p != Probe::Lower) || state.second_fill { "2" }
                                else if state.matched && lifecycle { "1" }
                                else if state.stale_partial_qty { "3" } else if state.matched { "4" } else { "0" }),
                        )
                        .set(
                            "status",
                            Json::str(if state.unbound.is_some() { "CANCELED" }
                            else if let Some(probe) = state.probe {
                                if matches!(probe, Probe::OpenFailure | Probe::Changed) { "LIVE" } else { "CANCELED" }
                            } else if !kind.rests() {
                                "MATCHED"
                            } else if timed_sell && state.venue_time_s >= terms.expiration_s {
                                "EXPIRED"
                            } else if state.cancels == 0 {
                                "LIVE"
                            } else {
                                "CANCELED"
                            }),
                        )
                }
                ("DELETE", "/order") => {
                    let hash = state.hash.unwrap();
                    assert_eq!(body, format!(r#"{{"orderID":"{hash:#x}"}}"#).as_bytes());
                    state.cancels += 1;
                    Json::object()
                        .set("canceled", Json::array(vec![text(hash)]))
                        .set("not_canceled", Json::object())
                }
                _ => panic!("unexpected CLOB request {method} {path}"),
            };
            respond(&mut tls, "200 OK", &response.canonical_string());
        }
    });

    let (rpc_stop, rpc_thread) = serve(rpc, {
        let claim = base.clone();
        let state = state.clone();
        move |mut tcp| {
            tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let (_, _, request) = read_request(&mut tcp);
            let request = Json::parse(std::str::from_utf8(&request).unwrap()).unwrap();
            let params = request.get("params").unwrap().as_array().unwrap();
            let mut state = state.lock().unwrap();
            let result = match request.str_field("method").unwrap() {
                "eth_chainId" => Json::str("0x89"),
                "eth_call" if sell => operator_reply(&claim, wallet, params),
                "eth_getBlockByNumber" => {
                    let previous = params[0].as_str() == Some("finalized") && !state.finalized;
                    Json::object()
                        .set("number", Json::str(if previous { "0x63" } else { "0x64" }))
                        .set(
                            "hash",
                            text(if previous {
                                B256::repeat_byte(0x34)
                            } else {
                                block
                            }),
                        )
                        .set("timestamp", Json::str("0x6553f100"))
                }
                "eth_getTransactionReceipt" => {
                    if params.as_slice() == [text(unrelated)] {
                        assert_eq!(state.discovery_pages, 1);
                        state.probe = Some(Probe::Lower);
                        respond(&mut tcp, "503 Service Unavailable", "{}");
                        return;
                    }
                    let tx = if (state.second_fill || state.probe.is_some()) && params.as_slice() == [text(tx2)] { tx2 } else { tx };
                    assert_eq!(params.as_slice(), &[text(tx)]);
                    state.receipt_reads += 1;
                    if tx == tx2 && matches!(state.probe, Some(Probe::ReceiptFailure | Probe::OpenFailure)) {
                        // The very next order lookup regresses to the first
                        // transaction alone. The previous 2 must still bind.
                        state.probe = Some(Probe::Lower);
                        respond(&mut tcp, "503 Service Unavailable", "{}");
                        return;
                    }
                    if state.probe == Some(Probe::Exact) { state.exact_receipts.push(tx); }
                    let body = (
                        U256::from(u8::from(sell)),
                        U256::from(if kind.rests() { 17 } else { 512 }),
                        U256::from(if lifecycle { 500_000 } else if sell { 4_000_000 } else { 2_000_000 }),
                        U256::from(if lifecycle { 1_000_000 } else if timed_sell { 48_000 } else if sell { 2_000_000 } else { 4_000_000 }),
                        U256::from(if timed_sell { 0 } else if state.wrong_partial_fee { 11_000 } else if lifecycle { 2_500 } else { 10_000 }),
                        B256::ZERO,
                        state.metadata,
                    )
                        .abi_encode_params();
                    let root = Json::object()
                        .set("transactionHash", text(tx))
                        .set("blockHash", text(block))
                        .set("blockNumber", Json::str("0x64"));
                    let order = if state.probe == Some(Probe::CompetingHash) && tx == tx2 {
                        B256::repeat_byte(0x77)
                    } else { state.hash.unwrap() };
                    let log = root.clone().set("address", Json::str(claim.route().unwrap().exchange))
                        .set("logIndex", Json::str(if tx == tx2 { "0x6" } else { "0x5" })).set("removed", Json::Bool(false))
                        .set("data", Json::str(format!("0x{}", alloy_primitives::hex::encode(body))))
                        .set("topics", Json::array(vec![
                            text(keccak256(b"OrderFilled(bytes32,address,address,uint8,uint256,uint256,uint256,uint256,bytes32,bytes32)")),
                            text(order), text(B256::right_padding_from(&wallet.funder.abi_encode())), text(B256::ZERO),
                        ]));
                    root.set("status", Json::str("0x1"))
                        .set("logs", Json::array(vec![log]))
                }
                method => panic!("unexpected RPC request {method}"),
            };
            let reply = Json::object()
                .set("jsonrpc", Json::str("2.0"))
                .set("id", request.get("id").unwrap().clone())
                .set("result", result);
            respond(&mut tcp, "200 OK", &reply.canonical_string());
        }
    });

    let (reports, observed) = mpsc::channel();
    let new_transport = || Transport {
        scheduler: crate::reconciliation::Scheduler::new().unwrap(),
        addr: clob_addr.to_string(),
        capability: "loopback".into(),
        stream: Mutex::new(None),
        client: Arc::new(Client {
            rolling_claims: Default::default(),
            live: false,
            credential: None,
            clob: Clob::controlled(
                clob_addr,
                include_bytes!("../../tests/binance_fixture/ca.der").to_vec(),
                wallet.signer.to_checksum(None),
                OWNER.into(),
                SECRET.to_vec(),
                "controlled".into(),
                Duration::from_secs(5),
            )
            .unwrap(),
            rpc_url: format!("http://{rpc_addr}/"),
            rpc: ureq::Agent::new_with_defaults(),
            key: key.clone(),
            wallet,
            venue: venue.clone(),
            account: account.clone(),
            timeline: timeline.clone(),
            claims: BTreeMap::from([(base.instrument.clone(), (base.clone(), tick))]),
            claim_fees: Default::default(),
            rules: Default::default(),
            fee_bps: Bps(100),
            order_identities: dir.clone(),
            sink: Arc::new({
                let tx = reports.clone();
                move |e| tx.send(e).is_ok()
            }),
            stopping: AtomicBool::new(false),
            active: AtomicUsize::new(0),
            capacity: 4,
            poll: Duration::from_millis(15),
            hints: None,
            rate_until: Mutex::new(None),
            cancel_monitors: Default::default(),
        }),
    };
    let mut write = |op: &mut dyn FnMut() -> io::Result<usize>| op();
    let request = protocol::approved_venue_order(&approval, &attempt.hex());
    // Durable state before any POST acknowledgement or venue report reaches
    // the Core: this is the Journal the recovery sees after such a crash.
    let pre_report_core = core.clone();
    let transport = new_transport();
    if kind == OrderKind::Gtc && side == Side::Buy {
        let change = |raw, at| crate::polymarket::feed::tick_event(market(true), raw, at);
        transport.observe_ticks(&[change("1e-9", 1)]);
        let refused = transport.send_order(&request, &mut |_| panic!("unexpected write")).unwrap_err();
        assert!(refused.to_string().contains("new_tick_size=1e-9"), "{refused}");
        transport.observe_ticks(&[change("0.010000000", 2)]);
    }
    transport.send_order(&request, &mut write).unwrap();
    let original = transport.client.clone();
    let first = receive(&observed);
    if !kind.rests() && !matches!(retry, Some(Retry::Unbound(_))) {
        let logical = &place.cut_ref.logical_time;
        assert_eq!(first.kind, initial);
        assert_eq!(
            first.venue_order_id,
            format!("{:#x}", state.lock().unwrap().hash.unwrap())
        );
        core.apply_report(&first, logical, &mono).unwrap();
        if foreign {
            match observed.recv_timeout(Duration::from_secs(8)).unwrap() {
                VenueAdapterEvent::Error { detail, .. } => {
                    assert!(detail.contains("another order or market"))
                }
                other => panic!("unexpected foreign evidence {other:?}"),
            }
            let ack = receive(&observed);
            assert_eq!(ack.kind, K::Accepted);
            assert_eq!(ack.venue_order_id, first.venue_order_id);
            core.apply_report(&ack, logical, &mono).unwrap();
        }
        if !reject {
            assert_eq!(
                core.order(&approval.logical_order_id)
                    .unwrap()
                    .reserved_cash,
                total
            );
            assert!(observed.recv_timeout(Duration::from_millis(120)).is_err());
            state.lock().unwrap().finalized = true;
            let position = Some(ClaimPosition {
                height: 100, log_index: 5, block_hash: Digest::from_bytes([0x76; 32]),
            });
            if !foreign {
                // The report channel has not delivered the fill/terminal yet:
                // simulate recovery from the durable Accepted observation only.
                let report = transport.client.recovery_evidence_report(&pre_report_core, &MarketCheck::default()).unwrap();
                assert!(report.order_coverage_complete);
                assert!(report.issues.is_empty());
                assert_eq!(report.orders.len(), 1);
                assert_eq!(
                    report.orders[0].state,
                    crate::recovery::RecoveryOrderState::Terminal
                );
                assert!(report.orders[0].is_resolved());
                let evidence = &report.evidence;
                assert_eq!(evidence.trades.len(), 1);
                assert_eq!(
                    evidence.trades[0].native_trade_id,
                    format!("137:{tx:#x}:5")
                );
                assert_eq!(
                    evidence.trades[0].client_order_id,
                    approval.client_order_id.as_str()
                );
                assert_eq!(evidence.trades[0].qty, Qty::parse("4").unwrap());
                assert_eq!(evidence.trades[0].claim_position, position);
                assert_eq!(evidence.terminals.len(), 1);
                assert_eq!(
                    evidence.terminals[0].report.kind,
                    if fok { K::FilledCumulative } else { K::Canceled }
                );
                assert_eq!(
                    evidence.terminals[0].cumulative_qty,
                    evidence.trades[0].qty
                );
                assert!(evidence.account.is_none());

                // Recovery installs the independent fills, then accepts the
                // formal CLOB terminal through its existing cumulative/identity
                // checks. In particular FilledCumulative completes a budget FOK.
                let mut recovered = pre_report_core.clone();
                let now = jsonutil::now_ns();
                let logical = LogicalTime::new(timeline.clone(), now);
                let mono = MonoTime::new("recovery-evidence-test", 1);
                let outcome = crate::recovery::reconcile_observed_trades(
                    &mut recovered,
                    &evidence.trades,
                    &timeline,
                    "recovery-evidence-test",
                    now,
                    1,
                )
                .unwrap();
                assert_eq!(outcome.installed_fills.len(), 1);
                crate::recovery::RecoveryKernel::reconcile_terminal(
                    &mut recovered,
                    &evidence.terminals[0],
                    &logical,
                    &mono,
                )
                .unwrap();
                let terminal = recovered.order(&approval.logical_order_id).unwrap();
                assert_eq!(
                    terminal.state,
                    if fok { OrderState::Filled } else { OrderState::Canceled }
                );
                assert_eq!(terminal.filled_qty, Cash::parse("4").unwrap());
                assert!(!terminal.is_open());
                let booked = &terminal.fills[0];
                assert_eq!(booked.claim_position, position);
                let restored = myrmeon_core::oms::FillRecord::from_state_json(&booked.to_state_json()).unwrap();
                assert_eq!(restored.claim_position, position);
            }
            let fill = receive(&observed);
            assert_eq!(fill.claim_position, position);
            assert_eq!(VenueReport::from_json(&fill.to_json()).unwrap(), fill);
            assert_eq!(
                (fill.kind, fill.qty, fill.gross_quote),
                (
                    K::PartiallyFilled,
                    Qty::parse("4").unwrap(),
                    Some(Cash::parse("2").unwrap())
                )
            );
            let end = receive(&observed);
            assert_eq!(
                end.kind,
                if fok {
                    K::FilledCumulative
                } else {
                    K::Canceled
                }
            );
            assert_eq!(end.qty, fill.qty);
            for row in [&fill, &end, &fill, &end] {
                core.apply_report(row, logical, &mono).unwrap();
            }
        }
        let order = core.order(&approval.logical_order_id).unwrap();
        assert_eq!(
            order.state,
            if reject {
                OrderState::Rejected
            } else if fok {
                OrderState::Filled
            } else {
                OrderState::Canceled
            }
        );
        assert_eq!(order.fills.len(), usize::from(!reject));
        assert_eq!(order.reserved_cash, Cash::ZERO);
        assert_eq!(
            order.released,
            if reject {
                total
            } else {
                Cash::parse(if fok { "0.01" } else { "3.04" }).unwrap()
            }
        );
        assert!(observed.recv_timeout(Duration::from_millis(100)).is_err());
        drop(transport);
        clob_stop.send(()).unwrap();
        rpc_stop.send(()).unwrap();
        clob_thread.join().unwrap();
        rpc_thread.join().unwrap();
        let state = state.lock().unwrap();
        assert_eq!((state.posts, state.cancels), (1, 0));
        assert_eq!(state.gets == 0, reject);
        std::fs::remove_file(original.identity_path(metadata)).unwrap();
        std::fs::remove_dir(dir).unwrap();
        return;
    }
    assert_eq!(first.kind, initial);
    let hash = first.venue_order_id;
    assert_eq!(
        transport
            .client
            .prepared_identity(
                metadata,
                approval.client_order_id.as_str(),
                &base.instrument
            )
            .unwrap(),
        Some(hash.parse().unwrap())
    );
    drop(transport);
    let deadline = Instant::now() + Duration::from_secs(5);
    while original.active.load(Ordering::Acquire) != 0 {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
    while observed.try_recv().is_ok() {}
    // The restarted observer gets the order hash from the durable binding, with no
    // acknowledgement or fills installed in the economic journal.
    let transport = new_transport();
    {
        // A finalized partial fill with a LIVE CLOB order is an explicit OPEN
        // observation, not an unknown open order.
        let mut state = state.lock().unwrap();
        state.matched = true;
        state.finalized = true;
    }
    if lifecycle {
        let id = approval.logical_order_id;
        let logical = &place.cut_ref.logical_time;
        core.drain_events();
        let mut replay = EconomicCore::from_state_json(&core.to_state_json()).unwrap();
        if let Some(Retry::Unbound(failure)) = retry {
            check_discovery(failure, transport, &state, &observed, &mut core, id, logical, &mono);
            replay.replay_events(&core.drain_events()).unwrap();
            assert_eq!(replay.semantic_digest(), core.semantic_digest());
            clob_stop.send(()).unwrap();
            rpc_stop.send(()).unwrap();
            clob_thread.join().unwrap();
            rpc_thread.join().unwrap();
            std::fs::remove_file(original.identity_path(metadata)).unwrap();
            std::fs::remove_dir(dir).unwrap();
            return;
        }
        assert!(transport.resume_observations(&core, &BTreeSet::new()).unwrap().is_empty());
        let ack = receive(&observed);
        let first = receive(&observed);
        assert_eq!(ack.kind, K::Accepted);
        assert_eq!(first.kind, K::PartiallyFilled);
        assert_eq!(first.native_trade_id, Some(format!("137:{tx:#x}:5")));
        for row in [&ack, &first] {
            core.apply_report(row, logical, &mono).unwrap();
        }
        replay.replay_events(&core.drain_events()).unwrap();
        assert_eq!(replay.semantic_digest(), core.semantic_digest());
        let mut checkpoint = EconomicCore::from_recovery_image(core.compact_recovery_image().unwrap()).unwrap();
        let partial = core.order(&id).unwrap().clone();
        assert_eq!(partial.state, OrderState::PartiallyFilled);
        assert_eq!(partial.remaining_qty(), Cash::parse("2").unwrap());
        assert_eq!(partial.reserved_cash, Cash::parse("1.0125").unwrap());
        assert_eq!(partial.fees, Cash::parse("0.0025").unwrap());
        if let Some(retry) = retry {
            // No wake hub or extra writes. Exercise both an already working
            // monitor and a first poll reconstructed from booked executions.
            let transport = if retry == Retry::Running {
                transport
            } else {
                let active = transport.client.clone();
                drop(transport);
                let deadline = Instant::now() + Duration::from_secs(5);
                while active.active.load(Ordering::Acquire) != 0 {
                    assert!(Instant::now() < deadline);
                    thread::sleep(Duration::from_millis(2));
                }
                new_transport()
            };
            let failure = match retry {
                Retry::ColdPage => Probe::PageFailure,
                Retry::ColdOpen => Probe::OpenFailure,
                _ => Probe::ReceiptFailure,
            };
            let pending = |expected: &str| {
                match observed.recv_timeout(Duration::from_secs(12)).unwrap() {
                    VenueAdapterEvent::Error { code, detail } => {
                        assert_eq!(code, "POLYMARKET_RECONCILIATION_PENDING");
                        assert!(detail.contains(expected), "wrong pending reason {detail}");
                    }
                    event => panic!("economic report before exact verification {event:?}"),
                }
            };
            state.lock().unwrap().probe = Some(failure);
            if matches!(retry, Retry::ColdPage | Retry::ColdOpen | Retry::ColdReceipt) {
                let (report, resting) = transport.client.recovery_with_resting(&core, &MarketCheck::default()).unwrap();
                assert_eq!(report.orders[0].state, crate::recovery::RecoveryOrderState::Unknown);
                assert!(report.evidence.terminals.is_empty() && report.evidence.trades.is_empty());
                let claim = resting.0.get(partial.client_order_id.as_str()).unwrap();
                assert_eq!(claim.bounds.highest, Some(Qty::parse("2").unwrap()));
                assert_eq!(claim.bounds.terminal.is_some(), retry != Retry::ColdOpen);
                assert_eq!(claim.bounds.required, BTreeSet::from([tx, tx2]));
                if retry == Retry::ColdReceipt {
                    for mismatch in ["client", "market", "order"] {
                        let client = &transport.client;
                        let (prior, _) = client.tracked_order(&partial).unwrap();
                        let (mut current, _) = client.tracked_order(&partial).unwrap();
                        match mismatch {
                            "client" => current.client_id.push_str(".other"),
                            "market" => current.claim.asset_id.push('9'),
                            _ => current.order = B256::repeat_byte(0x72),
                        }
                        let mut wrong = RestingRecovery::default();
                        wrong.0.insert(current.client_id.clone(), RestingClaim {
                            venue: client.venue.clone(), account: client.account.clone(),
                            funder: client.wallet.funder, tracked: prior, bounds: RestingConstraints::default(),
                        });
                        assert!(wrong.take(client, &mut current).is_err());
                    }
                }
                assert!(transport.resume_with_resting(&core, &BTreeSet::new(), resting).unwrap().is_empty());
            } else {
                if retry == Retry::Resumed {
                    assert!(transport.resume_observations(&core, &BTreeSet::new()).unwrap().is_empty());
                }
                pending("");
            }
            pending("cumulative regressed");
            assert_eq!(core.order(&id).unwrap(), &partial);
            let mut expected_reads = vec![failure, Probe::Lower];
            if retry != Retry::ColdOpen {
                state.lock().unwrap().probe = Some(Probe::Changed);
                pending("terminal changed");
                expected_reads.push(Probe::Changed);
            }
            state.lock().unwrap().probe = Some(Probe::Missing);
            pending("transaction missing");
            assert!(observed.try_recv().is_err());
            assert_eq!(core.order(&id).unwrap(), &partial);
            assert!(core.drain_events().is_empty());
            state.lock().unwrap().probe = Some(Probe::Exact);
            let second = receive(&observed);
            assert_eq!(second.kind, K::PartiallyFilled);
            assert_eq!(second.native_trade_id, Some(format!("137:{tx2:#x}:6")));
            core.apply_report(&second, logical, &mono).unwrap();
            assert_eq!(core.order(&id).unwrap().reserved_cash, Cash::parse("0.51").unwrap());
            let end = receive(&observed);
            assert_eq!((end.kind, end.qty), (K::Canceled, Qty::parse("2").unwrap()));
            core.apply_report(&end, logical, &mono).unwrap();
            let settled = core.order(&id).unwrap();
            assert_eq!(settled.state, OrderState::Canceled);
            assert_eq!(settled.fills.len(), 2);
            assert_eq!(settled.fees, Cash::parse("0.005").unwrap());
            assert_eq!(settled.released, Cash::parse("0.51").unwrap());
            assert_eq!(settled.reserved_cash, Cash::ZERO);
            let tail = core.drain_events();
            for recovered in [&mut replay, &mut checkpoint] {
                recovered.replay_events(&tail).unwrap();
                assert_eq!(recovered.semantic_digest(), core.semantic_digest());
            }
            drop(transport);
            assert!(observed.try_recv().is_err());
            let peer = state.lock().unwrap();
            expected_reads.extend([Probe::Missing, Probe::Exact]);
            assert_eq!(peer.probe_reads, expected_reads);
            assert_eq!(peer.exact_receipts.len(), 2);
            assert_eq!(peer.exact_receipts.iter().copied().collect::<BTreeSet<_>>(), BTreeSet::from([tx,tx2]));
            assert_eq!((peer.posts,peer.cancels),(1,0));
            drop(peer);
            clob_stop.send(()).unwrap();
            rpc_stop.send(()).unwrap();
            clob_thread.join().unwrap();
            rpc_thread.join().unwrap();
            std::fs::remove_file(original.identity_path(metadata)).unwrap();
            std::fs::remove_dir(dir).unwrap();
            return;
        }
        {
            let mut peer = state.lock().unwrap();
            peer.fail_order_read = true;
            peer.wrong_partial_fee = true;
        }
        // A failed order lookup and a later changed receipt are diagnostics.
        // Neither may create an UNKNOWN, an ACK, a fill or a release.
        for _ in 0..2 {
            match observed.recv_timeout(Duration::from_secs(5)).unwrap() {
                VenueAdapterEvent::Error { code, .. } => assert_eq!(code, "POLYMARKET_RECONCILIATION_PENDING"),
                _ => panic!("unexpected economic report during an interrupted partial"),
            }
        }
        let before = {
            let mut peer = state.lock().unwrap();
            peer.wrong_partial_fee = false;
            peer.receipt_reads
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut checked_at = None;
        loop {
            let peer = state.lock().unwrap();
            if peer.receipt_reads > before && peer.gets > *checked_at.get_or_insert(peer.gets) { break; }
            drop(peer);
            assert!(Instant::now() < deadline, "fresh receipt verification did not complete");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(observed.try_recv().is_err());
        assert_eq!(core.order(&id).unwrap(), &partial);
        transport.verify_restored_orders(std::slice::from_ref(&partial)).unwrap();
        state.lock().unwrap().second_fill = true;
        let second = receive(&observed);
        assert_eq!(second.kind, K::PartiallyFilled);
        assert_eq!(second.native_trade_id, Some(format!("137:{tx2:#x}:6")));
        core.apply_report(&second, logical, &mono).unwrap();
        let two = core.order(&id).unwrap();
        assert_eq!(two.remaining_qty(), Cash::parse("1").unwrap());
        assert_eq!(two.reserved_cash, Cash::parse("0.51").unwrap());
        assert_eq!(two.fees, Cash::parse("0.005").unwrap());
        let cancel = make_proposal(2, Action::Cancel {
            venue, instrument: base.instrument.clone(), target: id,
        });
        let mut lanes = MultiDomain::new("controlled-cancel", timeline.clone()).unwrap();
        let domain = lanes.install_core_lane(core).unwrap();
        lanes.install_strategy_authorization(&domain, StrategyDomainAuthorization::full(strategy.clone())).unwrap();
        let session = AuthenticatedSession::new(strategy, "controlled-cancel", account, 1).unwrap();
        let at = MonoTime::new("test-boot", 3_000);
        let admission = lanes.admit_authenticated_prices(&session, &cancel, &cancel.cut_ref.logical_time,
            &at, &BTreeMap::new(), Some(4_000)).unwrap().admission;
        assert_eq!(admission.cancel_intents.len(), 1, "{:?}", admission.receipt.disposition);
        let intent = &admission.cancel_intents[0];
        assert_eq!(intent.native_order_id(), Some(hash.as_str()));
        transport.send_cancel(intent, &mut write).unwrap();
        let core = lanes.core_mut(&domain).unwrap();
        assert_eq!(core.order(&id).unwrap().reserved_cash, Cash::parse("0.51").unwrap());
        let end = receive(&observed);
        assert_eq!((end.kind, end.qty), (K::Canceled, Qty::parse("2").unwrap()));
        for row in [&end, &first, &second, &end] {
            core.apply_report(row, &cancel.cut_ref.logical_time, &at).unwrap();
        }
        let settled = core.order(&id).unwrap();
        assert_eq!(settled.state, OrderState::Canceled);
        assert_eq!(settled.venue_order_id.as_ref(), Some(&hash));
        assert_eq!(settled.terminal_cumulative_qty, Some(Cash::parse("2").unwrap()));
        assert_eq!(settled.fills.len(), 2);
        assert_eq!(settled.reserved_cash, Cash::ZERO);
        assert_eq!(settled.released, Cash::parse("0.51").unwrap());
        assert_eq!(settled.fees, Cash::parse("0.005").unwrap());
        transport.verify_restored_orders(std::slice::from_ref(settled)).unwrap();
        let tail = core.drain_events();
        for recovered in [&mut replay, &mut checkpoint] {
            recovered.replay_events(&tail).unwrap();
            assert_eq!(recovered.semantic_digest(), core.semantic_digest());
        }
        let peer = state.lock().unwrap();
        assert_eq!((peer.posts, peer.cancels), (1, 1));
        drop(peer);
        drop(transport);
        clob_stop.send(()).unwrap();
        rpc_stop.send(()).unwrap();
        clob_thread.join().unwrap();
        rpc_thread.join().unwrap();
        std::fs::remove_file(original.identity_path(metadata)).unwrap();
        std::fs::remove_dir(dir).unwrap();
        return;
    }
    let open_report = transport.client.recovery_evidence_report(&core, &MarketCheck::default()).unwrap();
    assert!(open_report.order_coverage_complete);
    assert!(open_report.issues.is_empty());
    assert_eq!(open_report.orders.len(), 1);
    assert_eq!(
        open_report.orders[0].state,
        crate::recovery::RecoveryOrderState::Open
    );
    assert_eq!(
        open_report.orders[0].client_order_id,
        approval.client_order_id.as_str()
    );
    assert_eq!(open_report.orders[0].native_trade_ids, vec![format!("137:{tx:#x}:5")]);
    assert_eq!(open_report.evidence.trades.len(), 1);
    assert!(open_report.evidence.terminals.is_empty());
    assert!(open_report.evidence.account.is_none());
    if kind == OrderKind::Gtc && !sell {
        // A historical ACK could have followed an UNKNOWN after the first
        // finalized fill. Re-read the controlled CLOB and receipt, then use
        // the same correction path as startup before verifying it again.
        use crate::recovery::reconcile_fixture_report;
        use myrmeon_core::event::DomainEventType;
        let mut recovered = core.clone();
        recovered.drain_events();
        assert!(reconcile_fixture_report(&mut recovered, open_report, 2).liability_recovered());
        let partial = recovered.order(&approval.logical_order_id).unwrap().clone();
        assert_eq!(partial.state, OrderState::PartiallyFilled);
        assert_eq!(partial.filled_qty, Cash::parse("4").unwrap());
        assert!(partial.reserved_cash.is_positive());
        let events = recovered.drain_events();
        let ack = events.iter().find(|e| e.event_type == DomainEventType::OrderAcknowledged).unwrap();
        let mut report = VenueReport::from_json(ack.payload.get("report").unwrap()).unwrap();
        let mut fixture_replay = recovered.clone();
        for (kind, source) in [(K::Unknown, "controlled-unknown"), (K::Accepted, "recovery-native-open")] {
            report.time.ticks_ns += 1;
            report.kind = kind;
            report.provenance = source.into();
            recovered.apply_report(&report, &report.time, &mono).unwrap();
            fixture_replay.replay_events(&recovered.drain_events()).unwrap();
            let mut late = fixture_replay.clone();
            let mut resumed = new_transport();
            let (s, events) = mpsc::channel();
            Arc::get_mut(&mut resumed.client).unwrap().sink = Arc::new(move |event| s.send(event).is_ok());
            state.lock().unwrap().fail_order_read = true;
            let failed = resumed.client.recovery_evidence_report(&late, &MarketCheck::default()).unwrap();
            assert_eq!(failed.orders[0].state, crate::recovery::RecoveryOrderState::Unknown);
            {
                let mut state = state.lock().unwrap();
                state.stale_partial_qty = kind == K::Unknown;
                state.wrong_partial_fee = kind == K::Accepted;
            }
            assert!(resumed.resume_observations(&late, &BTreeSet::new()).unwrap().is_empty());
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                VenueAdapterEvent::Error { code, .. } => assert_eq!(code, "POLYMARKET_RECONCILIATION_PENDING"),
                _ => panic!("partial accepted before matching the booked fill"),
            }
            {
                let mut state = state.lock().unwrap();
                state.stale_partial_qty = false;
                state.wrong_partial_fee = false;
            }
            let ack = receive(&events);
            assert_eq!(ack.kind, K::Accepted);
            assert_eq!(ack.provenance, myrmeon_core::oms::RECOVERED_PARTIAL_OPEN);
            late.apply_report(&ack, &ack.time, &mono).unwrap();
            let mut replay = fixture_replay.clone();
            let correction = late.drain_events();
            assert_eq!(correction.len(), 1);
            replay.replay_events(&correction).unwrap();
            let restored = replay.order(&approval.logical_order_id).unwrap();
            assert_eq!(restored, &partial);
            resumed.verify_restored_orders(std::slice::from_ref(restored)).unwrap();
            assert_eq!(state.lock().unwrap().posts, 1);
            // An in-flight poll can outlive the transport and consume the next
            // recovery lookup's one-shot 503 on the shared CLOB peer.
            let client = resumed.client.clone();
            drop(resumed);
            let deadline = Instant::now() + Duration::from_secs(5);
            while client.active.load(Ordering::Acquire) != 0 {
                assert!(Instant::now() < deadline, "resumed observer did not stop");
                thread::sleep(Duration::from_millis(2));
            }
        }
        recovered.drain_events();
        let legacy = recovered.order(&approval.logical_order_id).unwrap();
        assert_eq!(legacy.state, OrderState::Acked);
        assert!(transport.verify_restored_orders(std::slice::from_ref(legacy)).is_err());
        let mut replay = recovered.clone();
        let proof = transport.client.recovery_evidence_report(&recovered, &MarketCheck::default()).unwrap();
        assert!(reconcile_fixture_report(&mut recovered, proof, 3).liability_recovered());
        let correction = recovered.drain_events();
        assert_eq!(correction.len(), 1);
        assert_eq!(correction[0].event_type, DomainEventType::OrderAcknowledged);
        replay.replay_events(&correction).unwrap();
        let repaired = replay.order(&approval.logical_order_id).unwrap();
        assert_eq!(repaired, &partial);
        transport.verify_restored_orders(std::slice::from_ref(repaired)).unwrap();
        assert_eq!(state.lock().unwrap().posts, 1);
    }
    {
        let mut state = state.lock().unwrap();
        state.matched = false;
        state.finalized = false;
    }
    assert!(transport.send_order(&request, &mut write).is_err());
    transport.observe_ticks(&[crate::polymarket::feed::tick_event(market(true), "1e-10", 3)]);
    transport.resume_observations(&core, &Default::default()).unwrap();
    let ack = receive(&observed);
    assert_eq!(
        (ack.kind, ack.venue_order_id.as_str()),
        (K::Accepted, hash.as_str())
    );
    if timed_sell {
        let logical = &place.cut_ref.logical_time;
        core.apply_report(&ack, logical, &mono).unwrap();
        let order_id = &approval.logical_order_id;
        let token = AssetId::new(base.instrument.as_str()).unwrap();
        let fill = partial_fill.then(|| {
            let mut venue = state.lock().unwrap();
            venue.matched = true;
            venue.finalized = true;
            drop(venue);
            let fill = receive(&observed);
            assert_eq!(fill.kind, K::PartiallyFilled);
            assert_eq!(fill.qty, Qty::parse("4").unwrap());
            assert_eq!(fill.gross_quote, Some(Cash::parse("0.048").unwrap()));
            core.apply_report(&fill, logical, &mono).unwrap();
            fill
        });
        let remaining = Cash::parse(if partial_fill { "11" } else { "15" }).unwrap();
        state.lock().unwrap().venue_time_s = reviewed_at_s + 1799;
        assert!(observed.recv_timeout(Duration::from_millis(120)).is_err());
        assert_eq!(core.order(order_id).unwrap().reserved_qty, remaining);
        assert_eq!(core.ledger().strategy(&strategy).unwrap().assets.balance(&token).free, Cash::ZERO);
        state.lock().unwrap().venue_time_s = reviewed_at_s + 1800;
        let end = receive(&observed);
        assert_eq!(end.kind, K::Expired);
        assert_eq!(end.venue_order_id, hash);
        assert_eq!(end.qty, fill.as_ref().map_or(Qty::ZERO, |f| f.qty));
        core.apply_report(&end, logical, &mono).unwrap();
        if let Some(fill) = fill {
            core.apply_report(&fill, logical, &mono).unwrap();
        }
        core.apply_report(&end, logical, &mono).unwrap();
        let settled = core.order(order_id).unwrap();
        assert_eq!(settled.state, OrderState::Expired);
        assert_eq!(settled.fills.len(), usize::from(partial_fill));
        assert_eq!(settled.reserved_qty, Cash::ZERO);
        assert_eq!(settled.released, remaining);
        assert_eq!(core.ledger().strategy(&strategy).unwrap().assets.balance(&token).free, remaining);
        let venue = state.lock().unwrap();
        assert_eq!((venue.posts, venue.cancels), (1, 0));
        drop(venue);
        drop(transport);
        clob_stop.send(()).unwrap();
        rpc_stop.send(()).unwrap();
        clob_thread.join().unwrap();
        rpc_thread.join().unwrap();
        std::fs::remove_file(original.identity_path(metadata)).unwrap();
        std::fs::remove_dir(dir).unwrap();
        return;
    }
    state.lock().unwrap().matched = true;
    assert!(observed.recv_timeout(Duration::from_millis(120)).is_err());
    state.lock().unwrap().finalized = true;
    let fill = receive(&observed);
    assert_eq!(
        (fill.kind, fill.qty, fill.gross_quote),
        (
            K::PartiallyFilled,
            Qty::parse("4").unwrap(),
            Some(Cash::parse("2").unwrap())
        )
    );
    assert!(observed.recv_timeout(Duration::from_millis(120)).is_err());
    assert_eq!(fill.fee_asset, quote);
    assert_eq!(fill.fee, Cash::parse("0.01").unwrap());
    let cancel = make_proposal(
        2,
        Action::Cancel {
            venue,
            instrument: base.instrument.clone(),
            target: approval.logical_order_id,
        },
    );
    let mut lanes = MultiDomain::new("controlled-cancel", timeline.clone()).unwrap();
    let domain = lanes.install_core_lane(core).unwrap();
    lanes
        .install_strategy_authorization(
            &domain,
            StrategyDomainAuthorization::full(strategy.clone()),
        )
        .unwrap();
    let session = AuthenticatedSession::new(strategy, "controlled-cancel", account, 1).unwrap();
    let cancel_at = MonoTime::new("test-boot", 3_000);
    let logical = cancel.cut_ref.logical_time.clone();
    let cancel = lanes
        .admit_authenticated_prices(
            &session,
            &cancel,
            &logical,
            &cancel_at,
            &BTreeMap::new(),
            Some(4_000),
        )
        .unwrap()
        .admission
        .cancel_intents
        .remove(0);
    assert_eq!(cancel.native_order_id(), None);
    for report in [&ack, &fill] {
        lanes
            .apply_report(&domain, report, &logical, &cancel_at)
            .unwrap();
    }
    let order = || &approval.logical_order_id;
    let partial = lanes.lane(&domain).unwrap().core().order(order()).unwrap();
    assert_eq!(
        partial.state,
        myrmeon_core::oms::OrderState::PartiallyFilled
    );
    let remaining = Cash::parse(if sell { "6" } else { "3.04" }).unwrap();
    assert_eq!(
        (partial.reserved_cash, partial.reserved_qty),
        if sell { (Cash::ZERO, remaining) } else { (remaining, Cash::ZERO) }
    );
    if kind == OrderKind::Gtc && !sell {
        transport.verify_restored_orders(std::slice::from_ref(partial)).unwrap();
        assert!(transport.verify_restored_orders(&[]).is_err());
        assert!(transport.verify_restored_orders(&[partial.clone(), partial.clone()]).is_err());
        for change in [
            |entry: &mut OrderEntry| entry.fills[0].fee = Cash::ZERO,
            |entry: &mut OrderEntry| entry.fills[0].price = Price::parse("0.499").unwrap(),
            |entry: &mut OrderEntry| entry.fills[0].qty = Cash::parse("3").unwrap(),
            |entry: &mut OrderEntry| entry.fills[0].native_trade_id = "other".into(),
            |entry: &mut OrderEntry| entry.fills[0].gross_quote = None,
            |entry: &mut OrderEntry| entry.fills[0].claim_position.as_mut().unwrap().height += 1,
            |entry: &mut OrderEntry| entry.fills[0].fee_asset = AssetId::new("other").unwrap(),
            |entry: &mut OrderEntry| entry.venue_order_id = None,
            |entry: &mut OrderEntry| entry.state = OrderState::Unknown,
        ] {
            let mut altered = partial.clone();
            change(&mut altered);
            assert!(transport.verify_restored_orders(&[altered]).is_err());
        }
        // Even with a valid durable prepared hash, a contradictory recorded
        // hash is not an absent identity and cannot be silently substituted.
        for malformed in ["malformed".to_owned(), format!("{:#x}", B256::ZERO)] {
            let mut altered = partial.clone();
            altered.venue_order_id = Some(malformed);
            let Err(error) = transport.client.tracked_order(&altered) else { panic!("invalid recorded hash accepted") };
            assert_eq!(recovery_failure_state(&error), crate::recovery::RecoveryOrderState::Conflict);
        }
    }
    transport.send_cancel(&cancel, &mut write).unwrap();
    let end = receive(&observed);
    assert_eq!(
        (end.kind, end.qty, end.venue_order_id.as_str()),
        (K::Canceled, fill.qty, hash.as_str())
    );
    for report in [&end, &fill, &end] {
        lanes
            .apply_report(&domain, report, &logical, &cancel_at)
            .unwrap();
    }
    let settled = lanes.lane(&domain).unwrap().core().order(order()).unwrap();
    assert_eq!(settled.state, myrmeon_core::oms::OrderState::Canceled);
    if kind == OrderKind::Gtc && !sell {
        transport.verify_restored_orders(std::slice::from_ref(settled)).unwrap();
        let mut altered = settled.clone();
        altered.state = OrderState::Expired;
        assert!(transport.verify_restored_orders(&[altered]).is_err());
    }
    assert_eq!(
        (settled.fills.len(), settled.reserved_cash, settled.released),
        (1, Cash::ZERO, remaining)
    );
    assert_eq!(settled.reserved_qty, Cash::ZERO);
    assert!(observed.recv_timeout(Duration::from_millis(100)).is_err());
    let state = state.lock().unwrap();
    assert_eq!((state.posts, state.cancels), (1, 1));
    assert!(state.gets >= 3);
    drop(state);
    drop(transport);
    clob_stop.send(()).unwrap();
    rpc_stop.send(()).unwrap();
    clob_thread.join().unwrap();
    rpc_thread.join().unwrap();
    std::fs::remove_file(original.identity_path(metadata)).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn open_cumulative_checks_local_and_recovered_fills_without_false_positives() {
    let trade = |id: &str, qty: &str| (id.to_string(), Cash::parse(qty).unwrap());
    // Lost local fills are still rescued by the finalized venue fills.
    verify_open_cumulative(
        Qty::parse("4").unwrap(),
        Cash::ZERO,
        &[],
        &[trade("venue-fill", "4")],
    )
    .unwrap();
    // The same native fill known locally and recovered from the venue is counted once.
    verify_open_cumulative(
        Qty::parse("4").unwrap(),
        Cash::parse("4").unwrap(),
        &[trade("shared-fill", "4")],
        &[trade("shared-fill", "4")],
    )
    .unwrap();
    // CLOB LIVE cumulative 2 contradicts local filled 4 / local fill 4.
    assert!(verify_open_cumulative(
        Qty::parse("2").unwrap(),
        Cash::parse("4").unwrap(),
        &[trade("local-fill", "4")],
        &[trade("venue-fill", "2")],
    )
    .is_err());
    // A local-only fill is not independent proof when the venue query omits it.
    assert!(verify_open_cumulative(
        Qty::parse("4").unwrap(),
        Cash::parse("4").unwrap(),
        &[trade("local-only", "4")],
        &[],
    )
    .is_err());
    // The native-id union must equal the venue cumulative quantity.
    assert!(verify_open_cumulative(
        Qty::parse("3").unwrap(),
        Cash::parse("2").unwrap(),
        &[trade("shared", "2")],
        &[trade("shared", "2"), trade("venue-extra", "2")],
    )
    .is_err());
    // Local total missing its fill detail cannot be treated as proven OPEN.
    assert!(verify_open_cumulative(
        Qty::parse("4").unwrap(),
        Cash::parse("4").unwrap(),
        &[],
        &[trade("venue-fill", "4")],
    )
    .is_err());
}

#[test]
fn recovery_failure_classification_distinguishes_conflict_from_unknown() {
    use crate::recovery::RecoveryOrderState;
    assert_eq!(
        recovery_failure_state(&invalid("CLOB cumulative disagrees with finalized fills")),
        RecoveryOrderState::Conflict
    );
    assert_eq!(
        recovery_failure_state(&invalid("conflicting finalized fill")),
        RecoveryOrderState::Conflict
    );
    assert_eq!(
        recovery_failure_state(&invalid("no finalized signed order for recovered liability")),
        RecoveryOrderState::Unknown
    );
    assert_eq!(
        recovery_failure_state(&invalid("OPEN CLOB cumulative disagrees with local and recovered fills")),
        RecoveryOrderState::Conflict
    );
    assert_eq!(
        recovery_failure_state(&invalid("local fill absent from recovered CLOB trades")),
        RecoveryOrderState::Conflict
    );
    assert_eq!(
        recovery_failure_state(&invalid("recovery fill transaction is not finalized")),
        RecoveryOrderState::Unknown
    );
}

#[test]
fn terminal_reports_respect_all_or_none_and_expiration() {
    let four = Qty::parse("4").unwrap();
    assert_eq!(
        terminal_kind(OrderKind::Fak, OrderStatus::Matched, false, four),
        Ok(K::Canceled)
    );
    assert!(terminal_kind(OrderKind::Fok, OrderStatus::Matched, false, four).is_err());
    assert!(terminal_kind(OrderKind::Fok, OrderStatus::Canceled, false, four).is_err());
    assert_eq!(
        terminal_kind(OrderKind::Fok, OrderStatus::Canceled, false, Qty::ZERO),
        Ok(K::Canceled)
    );
    assert_eq!(
        terminal_kind(OrderKind::Fok, OrderStatus::Matched, true, four),
        Ok(K::FilledCumulative)
    );
    assert_eq!(
        terminal_kind(OrderKind::Gtd, OrderStatus::Expired, false, four),
        Ok(K::Expired)
    );
    assert!(terminal_kind(OrderKind::Gtc, OrderStatus::Matched, false, four).is_err());
}

fn receive(reports: &mpsc::Receiver<VenueAdapterEvent>) -> VenueReport {
    match reports.recv_timeout(Duration::from_secs(8)).unwrap() {
        VenueAdapterEvent::Reports(mut rows) => {
            assert_eq!(rows.len(), 1);
            rows.remove(0)
        }
        e => panic!("unexpected observer event {e:?}"),
    }
}

#[test]
fn finalized_fill_identity_is_independent_of_fifo_position() {
    let row = |height: &str, index: &str, id: &'static str| {
        let block = Json::object().set("height", Json::str(height));
        let log = Json::object().set("log_index", Json::str(index));
        (chain_position(&block, &log).unwrap(), id)
    };
    let rows = vec![row("100", "0", "137:aa:0"), row("99", "10", "137:ff:10"),
        row("99", "2", "137:ff:2"), row("99", "12", "137:bb:12")];
    let expected = ["137:ff:2", "137:ff:10", "137:bb:12", "137:aa:0"];
    assert_eq!(chain_order(rows.clone()).collect::<Vec<_>>(), expected);
    assert_eq!(chain_order(rows.into_iter().rev().collect()).collect::<Vec<_>>(), expected);
}
