//! C's controlled component program and its offline Worker installation proof.
use super::*;
use crate::worker::WorkerConfig;
use myrmeon_core::component::{CalculationPlan, ComponentLimits};
use myrmeon_core::event::Level;
use myrmeon_core::strategy::{
    builtins, cut_events, AccountView, CmpOp, ComponentPlanEngine, EconomicField, EconomicInputs,
    ExecutionScope, Expr, Operand, Program, Rule, RuleAction, StrategyEngine, StrategyInput,
    WorkerState,
};
use myrmeon_core::time::VirtualClock;

// Compact cuts use the same controlled venue as the execution lane.
fn binding() -> SourceBinding {
    SourceBinding {
        alias: "spot-book".into(),
        venue: VenueId::new("binance").unwrap(),
        product: Product::Spot,
        instrument: InstrumentId::new("ETHUSDT").unwrap(),
        channel: ChannelKind::BookDelta,
        schema_version: myrmeon_core::wire_capabilities::BINANCE_SPOT_SCHEMA.into(),
        required_fields: vec!["bids".into(), "asks".into()],
        required_depth: 1,
        freshness_ns: 0,
        authorized_scope: "data:controlled:read".into(),
    }
}

pub(super) fn market_source() -> MarketSource {
    let book = binding();
    MarketSource {
        venue: book.venue.as_str().into(),
        product: book.product,
        instrument: book.instrument.as_str().into(),
        authorized_scope: book.authorized_scope,
        channels: vec![book.channel],
    }
}

pub(super) fn strategy(deadline_ns: i64) -> (StrategyManifest, Program) {
    let lot = Cash::parse("0.1").unwrap().raw();
    let equal = |left, value| Expr::Compare {
        left,
        op: CmpOp::Eq,
        right: Operand::Const(value),
    };
    let rule = |id: &str, side, position| Rule {
        id: id.into(),
        when: Expr::And(vec![
            equal(Operand::Position, position),
            equal(Operand::BaseFree, position),
            // An outstanding native order makes gross open quantity unavailable.
            equal(Operand::Economic(EconomicField::GrossOpen), 0),
        ]),
        action: RuleAction::PlaceNative {
            side,
            price: Some(Operand::Const(Cash::parse("100").unwrap().raw())),
            quantity: Some(Operand::Const(lot)),
            native_order: NativeOrder {
                order_type: "LIMIT".into(),
                time_in_force: Some("GTC".into()),
                ..Default::default()
            },
            total_pusd: None,
            reduce_only: false,
            dynamic: None,
        },
    };
    let program = Program {
        rules: vec![
            rule("buy-flat", Side::Buy, 0),
            rule("sell-held", Side::Sell, lot),
        ],
    };
    let mut manifest = StrategyManifest::component_plan_manifest(
        "C",
        "1.0.0",
        CalculationPlan::empty(),
        vec![binding()],
        vec![ChannelKind::BookDelta],
        Product::Spot,
        vec![
            "READ_MARKET".into(),
            "READ_ACCOUNT_VIEW".into(),
            NativeOrder::CAPABILITY.into(),
        ],
        &builtins::registry().unwrap(),
    )
    .unwrap();
    manifest.mode_compat = vec![Mode::LiveControlled.as_str().into()];
    manifest.order_deadline_ns = Some(deadline_ns);
    manifest.native_program_digest = Some(program.digest());
    manifest.verify().unwrap();
    program.verify(&manifest).unwrap();
    (manifest, program)
}

fn install(rt: &Runtime) -> (ComponentPlanEngine, WorkerState) {
    let id = StrategyId::new("C").unwrap();
    let contract = rt.core().capital().confirmed_contract(&id).unwrap();
    let definition = &contract.definition;
    assert_eq!(Digest::of_json(definition), contract.config_digest);
    let scope = Json::object()
        .set("venue", Json::str(&rt.config.venue_name))
        .set("product", Json::str(rt.config.product.as_str()))
        .set("instrument", definition.get("instrument").unwrap().clone());
    let manifest = definition.get("manifest").unwrap();
    let program = definition.get("program").unwrap();
    let validation = myrmeon_core::manifest_validation::validate(
        &Json::object()
            .set("manifest", manifest.clone())
            .set("program", program.clone())
            .set("execution_scope", scope.clone()),
    );
    assert_eq!(validation.bool_field("ok"), Ok(true), "{validation:?}");

    // Mirror capital::launch's inline artifacts. Load the document without
    // starting a process, issuing a ticket or connecting to a Service.
    let document = scope
        .set("strategy_id", Json::str(id.as_str()))
        .set("mode", Json::str(rt.config.mode.as_str()))
        .set("logical_run", Json::str(&rt.config.logical_run))
        .set("manifest", manifest.clone())
        .set("program", program.clone())
        .set("service_addr", Json::str(&rt.config.bind))
        .set("token", Json::str(&rt.config.token))
        .set(
            "boot_file",
            Json::str(rt.config.boot_file.to_string_lossy()),
        )
        .set("state_path", Json::str("worker.json.state"))
        .set("log_path", Json::str("worker.log"))
        .set("ready_file", Json::str("worker.ready"));
    let path = rt.config.status_file.with_file_name("worker.json");
    jsonutil::save(&path, &document).unwrap();
    let loaded = WorkerConfig::load(&path);
    std::fs::remove_file(path).unwrap();
    let config = loaded.unwrap();
    assert_eq!(config.engine_mode, "component-plan");
    assert_eq!(config.manifest.digest(), contract.manifest_digest);
    assert_eq!(config.program.digest(), contract.program_digest);
    assert_eq!(Digest::of_json(program), contract.program_digest);
    assert_eq!(
        config.manifest.native_program_digest,
        Some(contract.program_digest)
    );
    assert_eq!(config.manifest.mode_compat, [config.mode.as_str()]);
    assert!(!config.program.requires_external_strategy());
    assert!(EconomicInputs::requested(program));
    assert_eq!(config.source_bindings, [binding()]);
    authorize_binding_in(&rt.config.market_sources, &config.source_bindings[0]).unwrap();
    capital::execution_authorization(rt, &id)
        .unwrap()
        .validate(&config.manifest)
        .unwrap();
    let mut changed = config.program.clone();
    changed.rules.pop();
    assert!(changed.verify(&config.manifest).is_err());

    let plan = config.component_plan.unwrap();
    let mut engine = ComponentPlanEngine::new(config.program).unwrap();
    engine
        .set_execution_scope(ExecutionScope {
            venue: VenueId::new(config.venue).unwrap(),
            instrument: InstrumentId::new(config.instrument).unwrap(),
            product: config.product,
        })
        .unwrap();
    engine
        .install_component_plan(
            &config.manifest,
            &plan,
            &builtins::registry().unwrap(),
            ComponentLimits::for_plan(&plan),
        )
        .unwrap();
    let state = WorkerState::new(&config.manifest.state_schema_version);
    (engine, state)
}

#[test]
fn rc4_books_c_worker_installs_confirmed_contract_and_matches_seed_and_sale() {
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    let barrier = BoundaryBarrier::armed();
    barrier.release();
    let peer = Arc::new(ProbeVenue::default());
    let rx = install_probe_gateway(&mut sim, barrier, peer.clone(), 1);
    activate_books(&mut sim);
    let (mut engine, mut state) = install(&sim.rt);
    let mut check = |rt: &Runtime, slot, expected: Option<Side>| {
        let proposal = book_proposal(rt, "C", slot, expected.unwrap_or(Side::Buy));
        let source = binding();
        let view = account_view_for(
            rt,
            Some(Price::parse("100").unwrap()),
            true,
            &proposal.strategy_instance,
            Some(&source.instrument),
        );
        let amount = |field| Cash::parse(view.str_field(field).unwrap()).unwrap().raw();
        let account = AccountView {
            position: amount("position"),
            base_free: amount("base_free"),
            cash_free: amount("cash_free"),
            economic: view.get("economic").and_then(EconomicInputs::decode),
            ..Default::default()
        };
        let level = |price| Level {
            price: Price::parse(price).unwrap(),
            qty: Qty::parse("1").unwrap(),
        };
        let cut = MarketCut {
            venue: source.venue,
            instrument: source.instrument,
            cut_ref: proposal.cut_ref,
            bids: vec![level("99")],
            asks: vec![level("101")],
            last_price: Some(Price::parse("100").unwrap()),
        };
        let logical_time = cut.cut_ref.logical_time.clone();
        let clock = VirtualClock::new(logical_time.timeline_id.clone(), logical_time.ticks_ns);
        let input = StrategyInput {
            trigger: proposal.trigger_key,
            logical_time,
            events: cut_events(&cut, engine.declared_bindings()).unwrap(),
            cut,
            account,
            features: Default::default(),
        };
        let draft = engine.on_event(&mut state, &input, &clock).unwrap();
        if expected.is_some() {
            assert_eq!(draft.actions, proposal.actions);
        } else {
            assert_eq!(draft.actions, [Action::NoOrder]);
        }
    };
    check(&sim.rt, 0, Some(Side::Buy));
    let seed = submit(&mut sim, "C", 0, Side::Buy);
    handoff(&mut sim, &rx, &seed);
    check(&sim.rt, 1, None);
    fill_seed(&mut sim, &seed);
    check(&sim.rt, 2, Some(Side::Sell));
    assert_eq!(peer.write_ids(), [seed.logical_order_id.hex()]);
}
