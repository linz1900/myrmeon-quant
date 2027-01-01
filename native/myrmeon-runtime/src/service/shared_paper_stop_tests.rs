// The registry and Worker handshake are exercised by the process probe.
// Here the real PAPER gateway and Service write and reload the two STOP files.
use super::*;

fn paper_owner() -> Sim {
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    let rt = &mut sim.rt;
    rt.config.mode = Mode::Paper;
    let mut cfg =
        GatewayWriterConfig::new("paper", Mode::Paper, rt.config.account.clone(), "memory")
            .with_risk_domain(rt.risk_domain.clone())
            .with_authorized_strategies(["A".into(), "B".into()]);
    cfg.initial_stopped = true;
    let (tx, rx) = mpsc::channel();
    sim.cancels = rx;
    rt.gateway = GatewayWriter::spawn(
        cfg,
        Arc::new(Venue(tx, false)),
        rt.authority.clone(),
        Box::new(|_| {}),
    );
    sim
}

fn stop(rt: &mut Runtime, tag: &str, command: &str, reason: &str) {
    let scope = rt.config.scope.clone();
    let cmd = ControlCommand::new(
        "operator",
        command,
        Mode::Paper,
        scope.clone(),
        0,
        None,
        ControlAction::Stop {
            scope: scope.clone(),
            reason: reason.into(),
        },
    )
    .unwrap();
    let reply = apply_strategy_stop_scoped(rt, &cmd, scope.as_str(), tag, reason, false);
    assert_eq!(reply.str_field("status"), Ok("STOPPED"));
    assert_eq!(reply.bool_field("durable_ack"), Ok(true));
}

fn next_owner(rt: &Runtime) -> Sim {
    let next = paper_owner();
    for ext in ["strategy-revocations.jsonl", "strategy-stops.json"] {
        std::fs::copy(
            rt.config.status_file.with_extension(ext),
            next.rt.config.status_file.with_extension(ext),
        )
        .unwrap();
    }
    next
}

fn released_owner() -> Sim {
    let mut first = paper_owner();
    let rt = &mut first.rt;
    let a = StrategyId::new("A").unwrap();
    let b = StrategyId::new("B").unwrap();
    // Known tags with detached transports. No Worker or network is needed.
    rt.worker_by_strategy.insert(b, 1);
    stop(rt, "B", "stop-b", "USER_STOP");
    rt.worker_by_strategy.insert(a.clone(), 2);
    stop(rt, "A", "pause-a", "EXPLICIT_PAPER_PAUSE");
    let log = rt
        .config
        .status_file
        .with_extension("strategy-revocations.jsonl");
    let mut foreign = gateway::load_revocations(&log).unwrap().remove(0);
    foreign.risk_domain = RiskDomainId::new("another-domain").unwrap();
    foreign.strategy_tag = "C".into();
    foreign.command_id = "foreign-stop".into();
    gateway::persist_revocation(&log, &foreign).unwrap();

    let mut owner = next_owner(rt);
    let rt = &mut owner.rt;
    load_strategy_stops(rt, true).unwrap();
    let worker = Digest::of(b"worker");
    let grant = gateway::SharedPaperRelease {
        first_sessions: Default::default(),
        review: std::sync::Arc::new(gateway::PaperReview::MemoryOnly),
        approval: Digest::of(b"gateway"),
        sibling_stops: BTreeMap::from([("B".into(), "stop-b".into())]),
    };
    rt.gateway
        .bind_strategy_lease(&a, worker, rt.authority.contract_now_ns() + 60_000_000_000);
    assert!(rt
        .gateway
        .release_paper_pause(&a, "pause-a", 1, 2, worker, Some(&grant)));
    // Mirror the process-local Service transition after Gateway confirmation.
    assert!(rt.stopped_strategies.remove(&a));
    owner
}

#[test]
fn paper_spot_gap_survives_reader_replacement_and_requires_new_snapshot() {
    let mut sim = paper_owner();
    let rt = &mut sim.rt;
    rt.config.binance = None;
    let (mut cut, mut event) = execution_gaps::tests::sample("binance");
    let id = InstrumentId::new("BTCUSDT").unwrap();
    cut.instrument = id.clone();
    cut.cut_ref.scope = ScopeId::new(normal_cut_source_scope(&cut)).unwrap();
    event.binding.instrument = id.clone();
    let source = MarketSource {
        venue: cut.venue.as_str().into(),
        product: Product::Spot,
        instrument: id.as_str().into(),
        authorized_scope: event.binding.authorized_scope.clone(),
        channels: vec![event.kind],
    };
    rt.config.market_sources = vec![source.clone()];
    let reader = |session_id| ReaderSource {
        last_input: None,
        feed: "direct".into(),
        capability: AdapterCapability {
            venue: event.binding.venue.clone(),
            product: Product::Spot,
            channels: source.channels.clone(),
            max_depth: 1,
            supports_history: false,
            schema_version: event.schema_version.clone(),
        },
        bindings: vec![event.binding.clone(), SourceBinding {
            instrument: InstrumentId::new("ETHUSDT").unwrap(),
            ..event.binding.clone()
        }],
        observations: vec![None; 2],
        qualification: Json::object(),
        session_id,
        cuts: 0,
        typed_frames: 0,
        typed_events: 0,
        gaps: 0,
        last_gap: None,
        book_gaps: Default::default(),
        last_cut_sequence: 0,
    };
    rt.reader_sources.insert(1, reader(1));
    let publish = |rt: &mut Runtime, sid, seq, events: &[NormalizedMarketEvent]| {
        let mut next = cut.clone();
        next.cut_ref.apply_sequence = seq;
        let message = protocol::market_cut_with_events(&next, None, events);
        assert!(handle_market_cut(rt, sid, &message));
        assert_eq!(rt.reader_sources[&sid].last_cut_sequence, seq);
        next.cut_ref.digest()
    };
    let bindings = |rt: &Runtime, sid| {
        let status = control_status(rt, &Json::object());
        let readers = status.get("market").unwrap().get("readers").unwrap().as_array().unwrap();
        let reader = readers.iter().find(|r| r.int_field("session") == Ok(sid)).unwrap();
        reader.get("bindings").unwrap().as_array().unwrap().to_vec()
    };
    let old = publish(rt, 1, 7, std::slice::from_ref(&event));
    let rows = bindings(rt, 1);
    let observation = rows[0].get("observation").unwrap();
    assert_eq!(observation.str_field("received_at_ns"), Ok("30"));
    assert_eq!(observation.str_field("quality"), Ok("COMPLETE"));
    assert_eq!(rows[1].get("observation"), Some(&Json::Null));
    assert!(rt.execution_prices.get(&old).is_some());
    rt.execution_book_sources.insert(id.clone(), (1, Instant::now()));
    let mut gap = event.clone();
    gap.continuity.status = QualityStatus::Gap;
    gap.source_sequence = 8;
    let mut foreign = gap.clone();
    foreign.binding.product = Product::Perpetual;
    invalidate_execution_gap(rt, 1, &foreign);
    foreign.binding.product = Product::Spot;
    foreign.binding.venue = myrmeon_core::ids::VenueId::new("binance-spot").unwrap();
    invalidate_execution_gap(rt, 1, &foreign);
    assert!(rt.execution_books.contains_key(&id));
    assert!(!rt.execution_gaps.blocked(&id));
    publish(rt, 1, 8, &[gap]);
    let rows = bindings(rt, 1);
    assert_eq!(rows[0].get("book_gap"), Some(&Json::Bool(true)));
    assert_eq!(rows[1].get("book_gap"), Some(&Json::Bool(false)));
    assert_eq!(rows[0].get("observation").unwrap().str_field("quality"), Ok("GAP"));
    assert!(rt.execution_gaps.blocked(&id));
    assert!(!rt.execution_book_sources.contains_key(&id));
    assert!(rt.execution_prices.prices.is_empty());
    rt.reader_sources.remove(&1);
    rt.reader_sources.insert(2, reader(2));
    publish(rt, 2, 9, &[]);
    let rows = bindings(rt, 2);
    assert_eq!(rows[0].get("observation"), Some(&Json::Null));
    assert_eq!(rows[0].get("book_gap"), Some(&Json::Bool(true)));
    publish(rt, 2, 10, std::slice::from_ref(&event));
    assert!(!rt.execution_books.contains_key(&id));
    assert!(rt.execution_prices.prices.is_empty());
    let mut fresh = event.clone();
    fresh.source_sequence = 9;
    fresh.native_occurrence_id = "snapshot:9".into();
    let new = publish(rt, 2, 11, &[fresh]);
    assert!(!rt.execution_gaps.blocked(&id));
    assert!(rt.execution_prices.get(&new).is_some());
    assert!(rt.execution_prices.get(&old).is_none());
    assert_eq!(rt.execution_books[&id].cut_ref.apply_sequence, 11);

    // Non-cut delivery also has to match the exact advertised identity.
    let mut quote = event.clone();
    quote.binding.alias = "spot-quote".into();
    quote.binding.channel = ChannelKind::Quote;
    quote.kind = ChannelKind::Quote;
    quote.payload = myrmeon_core::market::MarketPayload::Quote {
        bid: Some(cut.bids[0].price), ask: Some(cut.asks[0].price),
    };
    rt.source_bindings.entry(quote.binding.alias.clone()).or_default()
        .insert(id, quote.binding.clone());
    let source = rt.reader_sources.get_mut(&2).unwrap();
    source.bindings.push(quote.binding.clone());
    source.observations.push(None);
    let send_quote = |rt: &mut Runtime, e: NormalizedMarketEvent| {
        assert!(handle_market_event(rt, 2, &protocol::market_event(&[e], None, None)));
        bindings(rt, 2)[2].get("observation").unwrap().clone()
    };
    let mut wrong = quote.clone();
    wrong.binding.authorized_scope = "elsewhere".into();
    assert_eq!(send_quote(rt, wrong), Json::Null);
    assert_eq!(send_quote(rt, quote.clone()).str_field("quality"), Ok("COMPLETE"));
    quote.payload = myrmeon_core::market::MarketPayload::Quote { bid: None, ask: None };
    assert_eq!(send_quote(rt, quote).str_field("quality"), Ok("PARTIAL"));
}

#[test]
fn shared_paper_sibling_stop_preserves_both_restart_fences() {
    let mut current = released_owner();
    let rt = &mut current.rt;
    let a = StrategyId::new("A").unwrap();
    let b = StrategyId::new("B").unwrap();
    stop(rt, "B", "again-b", "EMERGENCY");
    assert_eq!(rt.stopped_strategies, BTreeSet::from([b.clone()]));
    assert!(!rt.gateway.is_strategy_stopped(&a));
    assert!(rt.gateway.is_strategy_stopped(&b));
    let doc = jsonutil::load(&rt.config.status_file.with_extension("strategy-stops.json")).unwrap();
    assert_eq!(doc.str_field("last_command_id"), Ok("again-b"));
    assert_eq!(doc.str_field("last_reason"), Ok("EMERGENCY"));
    assert_eq!(
        doc.get("strategies"),
        Some(&Json::array(vec![Json::str("A"), Json::str("B")]))
    );
    let log = rt
        .config
        .status_file
        .with_extension("strategy-revocations.jsonl");
    let rows = gateway::load_revocations(&log).unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| row.command_id.as_str())
            .collect::<Vec<_>>(),
        ["stop-b", "pause-a", "foreign-stop", "again-b"]
    );
    assert_eq!(rt.gateway.sent_count(), 0);

    let mut next = next_owner(rt);
    let rt = &mut next.rt;
    load_strategy_stops(rt, true).unwrap();
    assert!(!rt.scoped_stops.invalid);
    assert!(rt.gateway.is_strategy_stopped(&a) && rt.gateway.is_strategy_stopped(&b));
    assert_eq!(rt.stopped_strategies, BTreeSet::from([a, b]));
    assert!(rt.worker_by_strategy.is_empty());
    assert_eq!(rt.gateway.sent_count(), 0);
    assert_eq!(
        jsonutil::load(&rt.config.status_file.with_extension("strategy-stops.json")).unwrap(),
        doc
    );
}

#[test]
fn shared_paper_retry_keeps_local_fences_and_missing_pause_still_fails_closed() {
    let mut current = released_owner();
    let rt = &mut current.rt;
    retry_stop_persistence(rt).unwrap();
    let path = rt.config.status_file.with_extension("strategy-stops.json");
    let doc = jsonutil::load(&path).unwrap();
    assert_eq!(
        doc.get("strategies"),
        Some(&Json::array(vec![Json::str("A"), Json::str("B")]))
    );
    let incomplete = doc.set("strategies", Json::array(vec![Json::str("B")]));
    jsonutil::save_durable(&path, &incomplete).unwrap();
    let mut next = next_owner(rt);
    let rt = &mut next.rt;
    let err = load_strategy_stops(rt, true).unwrap_err();
    assert!(err
        .to_string()
        .contains("revocation log and STOP set disagree"));
    assert!(rt.scoped_stops.invalid);
    assert_eq!(
        jsonutil::load(&rt.config.status_file.with_extension("strategy-stops.json")).unwrap(),
        incomplete
    );
}
