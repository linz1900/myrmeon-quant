//! Local-only integration of the existing strategy, Core and simulator.
//! No external transport, credential lookup or new Journal schema.
use crate::local_depth::{simulation::market, DepthRole, LocalDepth};
use myrmeon_core::{
    core::{descriptor_for, proposal_for, EconomicCore, EconomicCoreConfig},
    event::{Action, Disposition, DomainEvent, TransportFact, TransportKind, VenueReportKind},
    ids::{ChannelId, DecisionSlot, Product, SendAttemptId, Side},
    listing::{CustodyMap, LocalListings, SpotTerms},
    market::{HistoricalMarketAdapter, MarketDataAdapter},
    multidomain::DomainRoute,
    risk::{CapitalAuthorization, RiskLimits},
    simulation::{FeeSchedule, SimVenueState},
    strategy::{
        AccountView, CmpOp, Expr, NativeProgramEngine, Operand, Program, Rule, RuleAction,
        StrategyEngine, StrategyInput, StrategyManifest, WorkerState,
    },
    time::{LogicalTime, MonoTime, TimelineId, VirtualClock},
    Cash, ChannelKind, DecisionKey, Digest, InstrumentId, Json, LogicalRunId, Mode, Price,
    SourceBinding, StrategyId, TriggerKey, VenueId,
};

fn cash(s: &str) -> Cash {
    Cash::parse(s).unwrap()
}

mod cases;
use cases::Trial;

fn definitions() -> Json {
    Json::parse(include_str!(
        "../../myrmeon-core/tests/fixtures/local-listings.json"
    ))
    .unwrap()
}

fn tape() -> (LocalListings, Vec<Json>) {
    let pin = Digest::parse_hex("77421106efe0d5f71edaa444817ba08f61ed5cbd87997b9f068c02e19846b5f8")
        .unwrap();
    let listings = LocalListings::read(&definitions(), pin).unwrap();
    let rows = Json::parse(include_str!("../tests/fixtures/local-depth.json")).unwrap();
    assert_eq!(
        Digest::of_json(&rows).hex(),
        "40a6880e6ac04f55c503af4c6b2439206e6c18424fdab99f14585220e6bb26c2"
    );
    (listings, rows.as_array().unwrap().clone())
}

fn binding(venue: &str, instrument: &str, alias: &str, role: DepthRole) -> SourceBinding {
    SourceBinding {
        alias: alias.into(),
        venue: VenueId::new(venue).unwrap(),
        product: Product::Spot,
        instrument: InstrumentId::new(instrument).unwrap(),
        channel: ChannelKind::BookSnapshot,
        schema_version: "local-depth/1".into(),
        required_fields: vec!["bids".into(), "asks".into()],
        required_depth: 1,
        freshness_ns: 5,
        authorized_scope: role.scope().into(),
    }
}

fn load(
    listings: &LocalListings,
    rows: &[Json],
    binding: SourceBinding,
    role: DepthRole,
) -> myrmeon_core::Result<LocalDepth> {
    LocalDepth::load(
        listings,
        binding,
        role,
        LogicalTime::new(TimelineId::new("local").unwrap(), 90),
        rows,
    )
}

// The process harness continues to use the original pinned venue.
fn source(listings: &LocalListings, rows: &[Json], role: DepthRole) -> LocalDepth {
    load(listings, rows, cases::original_binding(role), role).unwrap()
}

#[test]
fn reference_depth_has_no_account_or_order_sink() {
    check_reference(&Trial::original());
}

fn check_reference(case: &Trial) {
    let mut reader = case.reader(DepthRole::Reference);
    assert!(reader.simulation_binding().is_err());
    let mut visible = vec![];
    while let Some(event) = HistoricalMarketAdapter::next_event(&mut reader).unwrap() {
        let terms = case.terms();
        assert!(market(&event, terms, &event.binding, &event.logical_time).is_err());
        let (bids, asks) = event.payload.absolute_book().unwrap();
        visible.push((
            event.available_at_ns,
            asks[0]
                .price
                .checked_sub(bids[0].price)
                .unwrap()
                .to_canonical(),
        ));
    }
    assert_eq!(
        visible,
        [(12, "1".into()), (22, "1".into()), (32, "1".into())]
    );
}

fn open(mode: Mode, terms: &SpotTerms) -> EconomicCore {
    let (base, quote) = terms.assets();
    let descriptor = descriptor_for(
        "local",
        "pool",
        mode,
        terms.id().venue.as_str(),
        "test-wallet",
        terms.id().listing.as_str(),
        terms.id().product,
        &[base.as_str(), quote.as_str()],
    )
    .unwrap();
    let cfg = EconomicCoreConfig {
        descriptor,
        base: base.clone(),
        quote: quote.clone(),
        fee_bps: terms.fee_bps(),
        limits: RiskLimits {
            max_order_notional: cash("90"),
            min_order_notional: cash("1"),
            ..RiskLimits::default()
        },
        capital: CapitalAuthorization::fixed(cash("1700")),
        client_namespace: "pilot".into(),
        logical_run: LogicalRunId::new("pilot").unwrap(),
        next_client_ordinal: 1,
        order_deadline_ns: 5_000_000_000,
        risk_contract_version: "risk/1".into(),
    };
    let map = Json::object()
        .set("schema", Json::str("myrmeon-custody-map/1"))
        .set(
            "bindings",
            Json::array(vec![Json::object()
                .set("route", DomainRoute::of(&cfg).to_json())
                .set("risk_domain", Json::str("pool"))
                .set("wallet", Json::str("test-wallet"))
                .set("custodian", Json::str("local"))]),
        );
    CustodyMap::read(&map, Digest::of_json(&map))
        .unwrap()
        .bind(&cfg, terms)
        .unwrap();
    let mut core = EconomicCore::new(cfg, TimelineId::new("local").unwrap()).unwrap();
    core.install_balance(quote, cash("1700")).unwrap();
    for (name, amount) in [("limit", "500"), ("a", "400"), ("b", "400"), ("c", "400")] {
        core.allocate(&StrategyId::new(name).unwrap(), quote, cash(amount))
            .unwrap();
    }
    core
}

fn program() -> Program {
    Program {
        rules: vec![
            Rule {
                id: "buy".into(),
                when: Expr::Compare {
                    left: Operand::BestAsk,
                    op: CmpOp::Eq,
                    right: Operand::Const(Price::parse("100").unwrap().raw().into()),
                },
                action: RuleAction::BuyIoc {
                    cash_bps: 2000,
                    price_offset_bps: 0,
                },
            },
            Rule {
                id: "exit".into(),
                when: Expr::Compare {
                    left: Operand::BestBid,
                    op: CmpOp::Ge,
                    right: Operand::Const(Price::parse("101").unwrap().raw().into()),
                },
                action: RuleAction::SellAllIoc {
                    price_offset_bps: 0,
                },
            },
        ],
    }
}

fn roundtrip(
    core: &EconomicCore,
    journal: &[DomainEvent],
    opening: &Json,
    checkpoint: &Json,
) -> EconomicCore {
    // Exercise the existing persisted forms, with the checkpoint taken after
    // the no-ACK submission and before installing any of its venue reports.
    let mut full = EconomicCore::from_state_json(opening).unwrap();
    let decoded = journal
        .iter()
        .map(|e| {
            DomainEvent::from_json(&Json::parse(&e.to_json().canonical_string()).unwrap()).unwrap()
        })
        .collect::<Vec<_>>();
    full.replay_events(&decoded).unwrap();
    let mut suffix = EconomicCore::from_recovery_image(checkpoint.clone()).unwrap();
    suffix
        .replay_events(&decoded[suffix.seq() as usize..])
        .unwrap();
    assert_eq!(
        full.recovery_image().unwrap(),
        core.recovery_image().unwrap()
    );
    assert_eq!(
        suffix.recovery_image().unwrap(),
        full.recovery_image().unwrap()
    );
    suffix
}

mod pg;

// The simulator holds counterparty liquidity. Both sides together must conserve
// the opening 10 base and 2700 quote, including fees received by the simulator.
fn check_totals(core: &EconomicCore, venue: &SimVenueState, btc: &str, usd: &str, fees: &str) {
    let ledger = core.ledger();
    let mut paid = Cash::ZERO;
    for name in ["limit", "a", "b", "c"] {
        let book = ledger.strategy(&StrategyId::new(name).unwrap()).unwrap();
        paid = paid.checked_add(book.fees_paid).unwrap();
        for asset in [&core.config().base, &core.config().quote] {
            let balance = book.assets.balance(asset);
            assert_eq!(balance.reserved, Cash::ZERO);
            assert_eq!(balance.settlement_due, Cash::ZERO);
        }
    }
    assert_eq!(paid, cash(fees));
    for (asset, amount, opening) in [
        (&core.config().base, btc, "10"),
        (&core.config().quote, usd, "2700"),
    ] {
        assert_eq!(ledger.unallocated(asset), Cash::ZERO);
        assert_eq!(ledger.suspense(asset), Cash::ZERO);
        let held = ledger.total(asset).unwrap();
        assert_eq!(held, cash(amount));
        assert_eq!(
            held.checked_add(venue.ledger.unallocated(asset)).unwrap(),
            cash(opening)
        );
    }
}

type Actor = (StrategyManifest, NativeProgramEngine, WorkerState);

fn native_actor(name: &str, binding: &SourceBinding, program: &Program) -> Actor {
    let mut manifest = StrategyManifest::with_defaults(name).unwrap();
    manifest.mode_compat = vec!["BACKTEST".into(), "PAPER".into()];
    manifest.warmup_requirements = 0;
    manifest.artifact_digest = program.digest();
    let mut engine = NativeProgramEngine::new(program.clone(), 2, 4).unwrap();
    engine.set_scope(binding.venue.clone(), binding.instrument.clone());
    engine.install(&manifest).unwrap();
    (manifest, engine, WorkerState::new("myrmeon-state/1"))
}

fn next_proposal(
    core: &EconomicCore,
    actor: &mut Actor,
    row: &myrmeon_core::market::NormalizedMarketEvent,
    cut: &myrmeon_core::event::MarketCut,
    listing: &SpotTerms,
    clock: &VirtualClock,
) -> myrmeon_core::event::DecisionProposal {
    let (manifest, engine, state) = actor;
    let mode = core.config().descriptor.mode;
    let now = &row.logical_time;
    let (base, quote) = listing.assets();
    let id = &manifest.strategy_id;
    let balances = &core.ledger().strategy(id).unwrap().assets;
    let trigger = TriggerKey {
        mode,
        logical_run: core.config().logical_run.clone(),
        scope: cut.cut_ref.scope.clone(),
        schedule_digest: cut.cut_ref.schedule_digest,
        channel: ChannelId::new("depth").unwrap(),
        canonical_occurrence_key: row.logical_occurrence(),
    };
    let input = StrategyInput {
        cut: cut.clone(),
        trigger: trigger.clone(),
        logical_time: now.clone(),
        features: Default::default(),
        events: vec![row.clone()],
        account: AccountView {
            economic: None,
            cash_free: balances.balance(quote).free.raw(),
            base_free: balances.balance(base).free.raw(),
            position: balances.total(base).unwrap().raw(),
            projected_position: None,
            economic_revision: core.financial_revision(),
        },
    };
    let before = state.digest();
    let draft = engine.on_event(state, &input, clock).unwrap();
    let [Action::PlaceIoc { price, qty, .. }] = draft.actions.as_slice() else {
        panic!("unexpected action {draft:?}")
    };
    listing.check_order(mode, *price, *qty).unwrap();
    let key = DecisionKey {
        strategy_id: id.clone(),
        strategy_version: manifest.strategy_version.clone(),
        trigger_digest: trigger.digest(),
        predecessor_revision: state.accepted_cursor,
        decision_slot: DecisionSlot(0),
    };
    let mut proposal = proposal_for(
        key,
        trigger,
        cut.cut_ref.clone(),
        id.clone(),
        core.config().logical_run.clone(),
        core.auth_generation(),
        state.accepted_cursor,
        draft.actions,
    );
    proposal.state_before_ref = before;
    proposal.proposed_state_after_ref = draft.state_after;
    proposal
}

fn handoff(
    core: &mut EconomicCore,
    order: &myrmeon_core::event::ApprovedOrderRef,
    transport_seq: &mut u64,
    now: &LogicalTime,
    mono: &MonoTime,
) {
    let wire = Digest::of_json(&order.to_json());
    for kind in [TransportKind::WriterStarted, TransportKind::HandedOff] {
        *transport_seq += 1;
        core.install_transport_fact(
            &TransportFact {
                writer_id: "local".into(),
                writer_sequence: *transport_seq,
                attempt_id: SendAttemptId::derive(order.logical_order_id, 1, 0),
                logical_order_id: order.logical_order_id,
                kind,
                wire_digest: wire,
                clock: mono.clone(),
                causal_ref: None,
            },
            now,
            mono,
        )
        .unwrap();
    }
}

// Compare the full sequence across different interruption schedules.
// Only the writer epoch and its derived event identity necessarily change.
fn economic_path(journal: &[DomainEvent], workers: &[Json], core: &EconomicCore) -> Digest {
    assert_eq!((journal.len(), workers.len()), (28, 2));
    let normalized = journal
        .iter()
        .map(|event| {
            event
                .to_json()
                .set("stream_epoch", Json::Null)
                .set("event_id", Json::Null)
        })
        .collect();
    Digest::of_json(
        &Json::object()
            .set("events", Json::array(normalized))
            .set("ledger", core.ledger().to_state_json())
            .set("workers", Json::array(workers.to_vec())),
    )
}

fn drive(mode: Mode, interrupt: bool, endpoint: Option<&std::path::Path>) {
    run(&Trial::original(), mode, interrupt, endpoint);
}

fn run(
    case: &Trial,
    mode: Mode,
    interrupt: bool,
    endpoint: Option<&std::path::Path>,
) -> (Vec<Json>, Digest) {
    let mut source = case.reader(DepthRole::Simulation);
    let binding = source.simulation_binding().unwrap().clone();
    let listing = case.terms();
    let mut core = open(mode, listing);
    let (base, quote) = listing.assets();
    let opening = core.to_state_json();
    let mut checkpoint = None;
    let mut journal = vec![];
    let mut venue = SimVenueState::new(
        binding.venue.clone(),
        core.config().descriptor.account.clone(),
        binding.instrument.clone(),
        base.clone(),
        quote.clone(),
        cash("10"),
        cash("1000"),
        FeeSchedule {
            taker_bps: listing.fee_bps(),
        },
    );
    let program = program();
    let clock = VirtualClock::new(core.timeline().clone(), 0);
    let mut actors = std::collections::BTreeMap::new();
    for name in ["limit", "a", "b", "c"] {
        actors.insert(name, native_actor(name, &binding, &program));
    }
    let mut trace = Vec::new();
    let mut transport_seq = 0;
    for batch in [&["limit", "a", "b"][..], &["c"][..], &["b"][..]] {
        let row = match mode {
            Mode::Paper => MarketDataAdapter::next_event(&mut source),
            Mode::Backtest => HistoricalMarketAdapter::next_event(&mut source),
            _ => unreachable!(),
        }
        .unwrap()
        .unwrap();
        let now = clock.advance_to(row.available_at_ns).unwrap();
        let mono = MonoTime::new("local", now.ticks_ns);
        let cut = market(&row, listing, &binding, &now).unwrap();
        assert!(market(
            &row,
            listing,
            &binding,
            &LogicalTime::new(core.timeline().clone(), now.ticks_ns + 6)
        )
        .is_err());
        venue
            .apply_market(cut.bids.clone(), cut.asks.clone(), None)
            .unwrap();
        if row.source_sequence == 2 {
            assert_eq!(
                venue.markets[&binding.instrument].best_remaining_price(Side::Buy),
                None
            );
        }
        for &name in batch {
            let actor = actors.get_mut(name).unwrap();
            let proposal = next_proposal(&core, actor, &row, &cut, listing, &clock);
            let (manifest, engine, state) = actor;
            let id = &manifest.strategy_id;
            let decision = core.admit_decision(&proposal, &now, &mono, None).unwrap();
            let receipt = &decision.receipt;
            if name == "limit" {
                assert!(
                    matches!(&receipt.disposition, Disposition::Rejected { code } if code == "RISK_LIMIT"),
                    "{receipt:?}"
                );
                assert!(!decision.should_submit && receipt.order_refs.is_empty());
                trace.push(Json::str(format!("{:?}", receipt.disposition)));
                continue;
            }
            assert!(decision.should_submit, "{receipt:?}");
            engine.on_decision_receipt(state, receipt);
            let order = &receipt.order_refs[0];
            assert_eq!(order.venue, binding.venue);
            assert_eq!(order.instrument, binding.instrument);
            handoff(&mut core, order, &mut transport_seq, &now, &mono);
            journal.extend(core.drain_events());
            let reports = if let Some(lane) = endpoint {
                pg::submit(lane, name, &journal, &core, order, manifest.artifact_digest)
            } else {
                venue
                    .submit_ioc(
                        &order.client_order_id,
                        order.side,
                        order.price,
                        order.qty,
                        now.clone(),
                    )
                    .unwrap()
            };
            if name == "c" {
                assert_eq!(reports.len(), 2);
                assert_eq!(reports[1].kind, VenueReportKind::Canceled);
                assert!(reports[1].qty.is_zero());
            }
            if name == "b" && row.source_sequence == 1 {
                assert_eq!(reports.len(), 3);
                assert_eq!(reports[1].kind, VenueReportKind::PartiallyFilled);
                assert_eq!(reports[1].qty.to_canonical(), "0.2");
                assert_eq!(reports[1].fee.raw(), i128::from(case.bps) * 200_000);
                assert_eq!(reports[2].kind, VenueReportKind::Canceled);
            }
            let lost = interrupt && name == "b" && row.source_sequence == 1;
            if lost {
                checkpoint = Some(core.compact_recovery_image().unwrap());
                core = roundtrip(&core, &journal, &opening, checkpoint.as_ref().unwrap());
                let dup = core.admit_decision(&proposal, &now, &mono, None).unwrap();
                assert!(dup.duplicate && !dup.should_submit && !dup.installed);
                assert_eq!(venue.seen_client_orders.len(), 2);
            }
            for report in &reports {
                core.apply_report(report, &now, &mono).unwrap();
                journal.extend(core.drain_events());
                if lost && report.kind == VenueReportKind::PartiallyFilled {
                    core = roundtrip(&core, &journal, &opening, checkpoint.as_ref().unwrap());
                    let seq = core.seq();
                    core.apply_report(report, &now, &mono).unwrap();
                    assert_eq!(core.seq(), seq);
                }
                let book = core.ledger().strategy(id).unwrap();
                trace.push(
                    Json::object()
                        .set("strategy", Json::str(name))
                        .set("status", Json::str(report.kind.as_str()))
                        .set("qty", Json::str(report.qty.to_canonical()))
                        .set("price", Json::str(report.price.to_canonical()))
                        .set("fee", Json::str(report.fee.to_canonical()))
                        .set(
                            "cash",
                            Json::str(book.assets.balance(quote).free.to_canonical()),
                        )
                        .set(
                            "held",
                            Json::str(book.assets.balance(quote).reserved.to_canonical()),
                        )
                        .set(
                            "inventory",
                            Json::str(book.assets.balance(base).free.to_canonical()),
                        )
                        .set(
                            "cost",
                            Json::str(book.lot_cost(base).unwrap().to_canonical()),
                        )
                        .set("realized", Json::str(book.realized_pnl.to_canonical())),
                );
            }
        }
    }
    if let Some(image) = checkpoint {
        core = roundtrip(&core, &journal, &opening, &image);
    }
    assert_eq!(venue.seen_client_orders.len(), 4);
    assert_eq!(venue.trades.len(), 3);
    // Independent integer oracle. The three notionals in tenths of quote
    // are 800, 200 and 202. No model fee helper or observed fill is an input.
    let fee = |tenths: i128| Cash::from_raw(tenths * i128::from(case.bps) * 1_000);
    let (a_entry, b_entry, b_exit) = (fee(800), fee(200), fee(202));
    let fees = fee(1202);
    let total = cash("1620.2").checked_sub(fees).unwrap();
    check_totals(
        &core,
        &venue,
        "0.8",
        &total.to_canonical(),
        &fees.to_canonical(),
    );
    let a = core
        .ledger()
        .strategy(&StrategyId::new("a").unwrap())
        .unwrap();
    let b = core
        .ledger()
        .strategy(&StrategyId::new("b").unwrap())
        .unwrap();
    assert_eq!(
        a.assets.balance(quote).free,
        cash("320").checked_sub(a_entry).unwrap()
    );
    assert_eq!(a.lot_cost(base).unwrap(), cash("80"));
    assert_eq!(
        a.lots_for(base).next().unwrap().open_entry_fee().unwrap(),
        a_entry
    );
    assert_eq!(a.assets.balance(base).free, cash("0.8"));
    assert_eq!(
        b.assets.balance(quote).free,
        cash("400.2").checked_sub(fee(402)).unwrap()
    );
    assert_eq!(b.assets.balance(base).free, Cash::ZERO);
    // The lot principal excludes the entry fee. Deduct it once for net cash.
    assert_eq!(b.realized_pnl, cash("0.2").checked_sub(b_exit).unwrap());
    assert_eq!(
        b.realized_pnl.checked_sub(b_entry).unwrap(),
        b.assets
            .balance(quote)
            .free
            .checked_sub(cash("400"))
            .unwrap()
    );
    assert_eq!(b.fees_paid, fee(402));
    assert_eq!(a.fees_paid, a_entry);
    eprintln!(
        "mode={mode} interrupt={interrupt} events={} orders=4 trades=3 trace={}",
        journal.len(),
        Digest::of_json(&Json::array(trace.clone()))
    );
    let workers = ["c", "b"]
        .map(|name| Json::parse(&String::from_utf8(actors[name].2.to_bytes()).unwrap()).unwrap());
    let path = economic_path(&journal, &workers, &core);
    eprintln!(
        "{} mode={mode} interrupt={interrupt} path={path}",
        case.label
    );
    (trace, path)
}

fn compare(case: &Trial) -> Digest {
    let (oracle, backtest) = run(case, Mode::Backtest, false, None);
    let (snapshot, paper) = run(case, Mode::Paper, false, None);
    assert_eq!(snapshot, oracle);
    for (mode, expected) in [(Mode::Backtest, backtest), (Mode::Paper, paper)] {
        let (trace, path) = run(case, mode, true, None);
        assert_eq!(trace, oracle);
        assert_eq!(path, expected);
    }
    Digest::of_json(&Json::array(oracle))
}

#[test]
fn shared_cash_book_matches_uninterrupted_and_replayed_prefixes() {
    assert_eq!(compare(&Trial::original()).hex(), cases::ORIGINAL_TRACE);
}
