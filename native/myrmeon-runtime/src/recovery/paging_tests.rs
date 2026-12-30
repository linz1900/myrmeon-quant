// Native full replay on a dedicated loopback PostgreSQL fixture.
use super::*;
use std::time::Instant;

fn opening(domain: &str, strategies: usize) -> CoreFixture {
    let mut f = core_fixture_for_domain(Mode::LiveControlled, "binance", domain);
    for i in 2..=strategies {
        f.core
            .allocate(
                &StrategyId::new(format!("s{i}")).unwrap(),
                &AssetId::new("USDT").unwrap(),
                Cash::parse("300").unwrap(),
            )
            .unwrap();
    }
    assert_eq!(f.core.ledger().strategies().count(), strategies);
    f
}

fn witness(domain: &str, cutoff: i64) -> Json {
    let balance = |asset, free| {
        Json::object()
            .set("asset", Json::str(asset))
            .set("free", Json::str(free))
            .set("locked", Json::str("0"))
    };
    Json::object()
        .set("schema", Json::str("myrmeon-account-witness/1"))
        .set("risk_domain", Json::str(domain))
        .set("venue", Json::str("binance"))
        .set("account", Json::str("acct-sim"))
        .set("product", Json::str(Product::Spot.as_str()))
        .set("cutoff_ns", Json::int(cutoff))
        .set(
            "coverage",
            Json::object()
                .set("complete", Json::Bool(true))
                .set("from_ns", Json::int(0))
                .set("through_ns", Json::int(cutoff)),
        )
        .set("positions", Json::array(vec![]))
        .set("settlements", Json::array(vec![]))
        .set(
            "balances",
            Json::array(vec![balance("BTC", "5.25"), balance("USDT", "9974.975")]),
        )
}

// Only the explicit long-running boundary harness sets this private marker.
fn check_fixture_resources() {
    if let Some(path) = std::env::var_os("MYRMEON_B4_STOP") {
        assert!(
            !Path::new(&path).try_exists().unwrap(),
            "B4 host resource floor reached"
        );
    }
}

fn flush(pg: &mut PgConnection, stream: &str, core: &mut EconomicCore) {
    check_fixture_resources();
    assert!(core.pending_event_count() <= 128);
    let events = core.drain_events();
    insert_fixture_events(pg, stream, &events);
}

pub(super) fn insert_fixture_events(pg: &mut PgConnection, stream: &str, events: &[DomainEvent]) {
    for page in events.chunks(128) {
        let values: Vec<_> = page
            .iter()
            .map(|e| {
                format!(
                    "({stream}, {}, {}, {}, {}, {}::jsonb, {}, {}, {})",
                    e.stream_epoch,
                    e.sequence,
                    pg::quote_literal(&e.event_id.hex()),
                    pg::quote_literal(e.event_type.as_str()),
                    pg::quote_literal(&e.to_json().canonical_string()),
                    pg::quote_literal(e.logical_run.as_str()),
                    e.auth_generation,
                    e.financial_revision
                )
            })
            .collect();
        pg.simple_query(&format!("INSERT INTO myrmeon_journal.journal_events
            (stream_id, epoch, sequence, event_id, event_type, payload, logical_run, auth_generation, financial_revision)
            VALUES {}", values.join(","))).unwrap();
    }
}

fn advance(pg: &mut PgConnection, stream: &str, f: &mut CoreFixture, through: u64) {
    let scope = "paging-observations";
    let mut revision = f
        .core
        .risk_record(scope)
        .map_or(0, |row| row.uint_field("sequence").unwrap());
    while f.core.seq() < through {
        revision = f
            .core
            .change_risk(
                scope,
                revision,
                "controlled",
                "paged history",
                None,
                Json::object().set("sample", Json::int(f.core.seq() as i64)),
                &f.logical,
                &f.mono,
            )
            .unwrap();
        if f.core.pending_event_count() >= 128 {
            flush(pg, stream, &mut f.core);
        }
    }
    assert_eq!(f.core.seq(), through);
    // Leave room for the next multi-event order without exceeding the seed bound.
    flush(pg, stream, &mut f.core);
}

fn ack(f: &mut CoreFixture, id: &str, venue_id: &str, issue: i64) {
    let report = VenueReport {
        claim_position: None,
        venue: VenueId::new("binance").unwrap(),
        account: AccountId::new("acct-sim").unwrap(),
        instrument: InstrumentId::new("BTCUSDT").unwrap(),
        client_order_id: id.into(),
        venue_order_id: venue_id.into(),
        kind: VenueReportKind::Accepted,
        native_trade_id: None,
        qty: Qty::ZERO,
        price: Price::ZERO,
        fee: Cash::ZERO,
        fee_asset: AssetId::new("USDT").unwrap(),
        gross_quote: None,
        time: f.logical.clone(),
        provenance: "controlled-peer".into(),
    };
    f.core
        .apply_report(&report, &LogicalTime::new(f.timeline.clone(), issue), &f.mono)
        .unwrap();
}

fn seed(pg: &mut PgConnection, config: &RecoveryConfig, domain: &str, strategies: usize) -> Json {
    let mut f = opening(domain, strategies);
    f.core.set_stream_epoch(2);
    let stream = pg::quote_literal(&config.stream_id);
    let first = lost_ack_order(&mut f, 0, "BTCUSDT", false);
    ack(&mut f, &first, "101", 1_000);
    f.logical.ticks_ns = 1_500;
    let observation = ObservedVenueState {
        trades: vec![open_trade(&first, "101", "11")],
        open_client_order_ids: vec![first.clone()],
    };
    f.core.reconcile(&observation, &f.logical, &f.mono).unwrap();
    assert_eq!(f.core.order_by_client_id(&first).unwrap().fills.len(), 1);
    f.logical.ticks_ns = 8_000;
    let account = witness(domain, 8_000);
    let issues = f.core.reconcile_account_witness(&account, &f.logical, &f.mono).unwrap();
    assert!(issues.is_empty(), "{issues:?}");
    // Decision at 1024, installation at 1025. The third order's installation
    // ends page two, followed by its transport facts on the next page.
    advance(pg, &stream, &mut f, 1023);
    f.strategy = StrategyId::new(format!("s{}", strategies.min(2))).unwrap();
    let second = lost_ack_order(&mut f, 1, "BTCUSDT", false);
    ack(&mut f, &second, "102", 8_000);
    advance(pg, &stream, &mut f, 2046);
    f.strategy = StrategyId::new(format!("s{}", strategies.min(3))).unwrap();
    let third = lost_ack_order(&mut f, 2, "BTCUSDT", false);
    let split = f.core.seq();
    let inherited = f.core.last_event_id().unwrap().hex();
    assert_eq!(split, 2050);
    f.core.set_stream_epoch(4);
    advance(pg, &stream, &mut f, config.max_events as u64 - 1);
    ack(&mut f, &third, "103", 9_000);
    flush(pg, &stream, &mut f.core);
    assert_eq!(f.core.seq(), config.max_events as u64);
    let digest = f.core.last_event_id().unwrap().hex();
    let end = f.core.seq();
    pg.simple_query(&format!(
        "INSERT INTO myrmeon_journal.journal_streams
        (stream_id, epoch, durable_prefix, durable_digest) VALUES
        ({stream},1,0,repeat('0',64)), ({stream},2,{split},'{inherited}'), ({stream},3,{split},'{inherited}'),
        ({stream},4,{end},'{digest}'), ({stream},5,{end},'{digest}')"
    ))
    .unwrap();
    let semantic = f.core.semantic_digest();
    // No corrections are due. Only the successor generation may change.
    f.core.set_stream_epoch(6);
    Json::object()
        .set("head", Json::str(digest))
        .set("semantic", Json::str(semantic.hex()))
        .set("reconciled", Json::str(f.core.semantic_digest().hex()))
        .set("a", Json::str(first))
        .set("b", Json::str(second))
        .set("c", Json::str(third))
}

fn report(meta: &Json, domain: &str, cutoff: Option<i64>) -> NativeRecoveryReport {
    let a = meta.str_field("a").unwrap();
    let mut report = open_report(&[
        (a, "101"),
        (meta.str_field("b").unwrap(), "102"),
        (meta.str_field("c").unwrap(), "103"),
    ]);
    report.orders[0].native_trade_ids.push("11".into());
    report.evidence.trades.push(open_trade(a, "101", "11"));
    report.evidence.account = cutoff.map(|ns| witness(domain, ns));
    report
}

fn trial(
    config: &RecoveryConfig,
    domain: &str,
    strategies: usize,
    meta: &Json,
    writer: RecoveryAnchor,
    paged: bool,
    cutoff: Option<i64>,
) -> (RecoveryOutcome, Json) {
    assert!(
        paged || writer.sequence <= 100_000,
        "large legacy vector disabled in the trial"
    );
    let mut core = opening(domain, strategies).core;
    let mut calls = 0;
    let mut pages = Vec::new();
    let mut collect = |staged: &EconomicCore| {
        calls += 1;
        assert_eq!(staged.seq(), writer.sequence);
        assert_eq!(staged.semantic_digest().hex(), meta.str_field("semantic").unwrap());
        assert_eq!(staged.recovery_obligation_client_order_ids().len(), 3);
        Ok(report(meta, domain, cutoff))
    };
    let clock = AuthorityClockHandle::new("b4-fixture");
    let start = Instant::now();
    let outcome = if paged {
        paging::restore(
            config,
            &mut core,
            6,
            &clock,
            RecoveryAccount::External(None),
            writer,
            RecoveryProbe::Native(&mut collect),
            |n| {
                check_fixture_resources();
                pages.push(n)
            },
        )
    } else {
        restore_with_clock_collected_report(
            config,
            &mut core,
            6,
            &clock,
            RecoveryAccount::External(None),
            Some((writer.sequence, writer.event_id)),
            RecoveryProbe::Native(&mut collect),
        )
    }
    .unwrap();
    let elapsed = start.elapsed().as_micros();
    assert_eq!(calls, 1);
    assert_eq!(outcome.replay.replayed_epochs, [2, 3, 4, 5]);
    assert_eq!(outcome.replay.events as u64, writer.sequence);
    assert_eq!(outcome.replay.skipped_events, 0);
    assert_eq!(outcome.replay.last_sequence, writer.sequence);
    assert_eq!(outcome.replay.last_event_id, writer.event_id);
    assert_eq!(
        outcome.replay.semantic_digest.hex(),
        meta.str_field("semantic").unwrap()
    );
    let diag = &outcome.diagnostics;
    assert_eq!(diag.bool_field("previously_witnessed_account"), Ok(true));
    assert_eq!(diag.int_field("account_history_floor_ns"), Ok(8_000));
    assert_eq!(diag.int_field("prior_durable_logical_ns"), Ok(9_000));
    assert_eq!(diag.str_field("economic_checkpoint"), Ok("DISABLED"));
    let proof = diag.get("recovery_proof").unwrap();
    assert!(proof.bool_field("local_order_coverage").unwrap());
    assert_eq!(proof.bool_field("account_history"), Ok(cutoff == Some(8_000)));
    assert!(!proof.bool_field("reverse_inventory").unwrap());
    assert!(!outcome.narrow_personal_recovery_eligible());
    assert_eq!(outcome.restore_complete, cutoff == Some(8_000), "{diag:?}");
    assert!(outcome.liability_recovered(), "{diag:?}");
    assert_eq!(core.seq(), writer.sequence);
    assert_eq!(core.pending_event_count(), 0);
    assert_eq!(core.semantic_digest().hex(), meta.str_field("reconciled").unwrap());
    assert_eq!(
        core.order_by_client_id(meta.str_field("a").unwrap())
            .unwrap()
            .fills
            .len(),
        1
    );
    if paged {
        assert_eq!(pages.iter().sum::<usize>() as u64, writer.sequence);
        assert_eq!(pages.iter().max(), Some(&1024));
        assert_eq!(&pages[..3], &[1024, 1024, 2]);
        assert_eq!(pages.len() as u64, 3 + (writer.sequence - 2050).div_ceil(1024));
    }
    println!(
        "B4_MEASURE paged={paged} events={} strategies={strategies} pages={} us={elapsed} final={}",
        writer.sequence,
        pages.len(),
        core.semantic_digest().hex()
    );
    (outcome, core.to_state_json())
}

fn capacity_refusal(config: &RecoveryConfig, domain: &str, writer: RecoveryAnchor) {
    let mut capped = config.clone();
    capped.max_events -= 1;
    assert_eq!(writer.sequence as usize, capped.max_events + 1);
    assert_eq!(
        blocked_before_probe(&capped, domain, writer, "recovery_event_capacity", |_| {}),
        0
    );
    println!(
        "B4_REFUSED limit={} observed={} pages=0 collector=0 unchanged=true",
        capped.max_events, writer.sequence
    );
}

fn blocked_before_probe(
    config: &RecoveryConfig,
    domain: &str,
    writer: RecoveryAnchor,
    expected: &str,
    mut on_page: impl FnMut(usize),
) -> usize {
    let mut core = opening(domain, 1).core;
    let before = core.to_state_json();
    let mut count = 0;
    let outcome = paging::restore(
        config,
        &mut core,
        6,
        &AuthorityClockHandle::new("b4"),
        RecoveryAccount::External(None),
        writer,
        RecoveryProbe::Native(&mut |_| panic!("premature venue read")),
        |n| {
            count += 1;
            on_page(n)
        },
    );
    let reason = match outcome {
        Ok(row) => {
            assert!(!row.restore_complete && !row.reconciliation.attempted);
            assert_eq!(row.replay, ReplayOutcome::default());
            row.reason
        }
        Err(error) => error.to_string(),
    };
    assert!(reason.contains(expected), "{reason} expected {expected}");
    assert_eq!(core.to_state_json(), before);
    assert_eq!(core.pending_event_count(), 0);
    count
}

fn checks(pg: &mut PgConnection, config: &RecoveryConfig, domain: &str, meta: &Json, writer: RecoveryAnchor) {
    let stream = pg::quote_literal(&config.stream_id);
    for cutoff in [Some(8_000), Some(7_999), None] {
        let (control, original) = trial(config, domain, 1, meta, writer, false, cutoff);
        let (paged, actual) = trial(config, domain, 1, meta, writer, true, cutoff);
        assert_eq!(control.replay, paged.replay);
        assert_eq!(control.reconciliation, paged.reconciliation);
        assert_eq!(control.reason, paged.reason);
        assert_eq!(original, actual);
    }
    let mismatch = "JOURNAL_RECOVERY_HEAD_MISMATCH";
    let wrong = Digest::of(b"wrong digest");
    for stale in [
        RecoveryAnchor { epoch: 4, ..writer },
        RecoveryAnchor {
            sequence: writer.sequence - 1,
            ..writer
        },
        RecoveryAnchor {
            event_id: wrong,
            ..writer
        },
    ] {
        assert_eq!(blocked_before_probe(config, domain, stale, mismatch, |_| {}), 0);
    }
    capacity_refusal(config, domain, writer);
    let mut query = |sql: &str| pg.simple_query(sql).unwrap();
    let changed = |from, to| {
        format!(
            "UPDATE myrmeon_journal.journal_streams SET epoch={to}
        WHERE stream_id={stream} AND epoch={from}"
        )
    };
    let mut advanced = false;
    let pages = blocked_before_probe(config, domain, writer, mismatch, |_| {
        if !advanced {
            query(&changed(5, 6));
            advanced = true;
        }
    });
    assert_eq!(pages, 5);
    query(&changed(6, 5));
    let mut core = opening(domain, 1).core;
    let before = core.to_state_json();
    let outcome = paging::restore(
        config,
        &mut core,
        6,
        &AuthorityClockHandle::new("b4"),
        RecoveryAccount::External(None),
        writer,
        RecoveryProbe::Native(&mut |_| {
            query(&changed(5, 6));
            Ok(report(meta, domain, Some(8_000)))
        }),
        |_| {},
    )
    .unwrap();
    assert_eq!(outcome.reason, mismatch);
    assert_eq!(core.to_state_json(), before);
    query(&changed(6, 5));
    let epoch3 = |digest: &str| {
        format!(
            "UPDATE myrmeon_journal.journal_streams SET durable_digest={digest}
        WHERE stream_id={stream} AND epoch=3"
        )
    };
    query(&epoch3("repeat('e',64)"));
    assert_eq!(
        blocked_before_probe(config, domain, writer, "watermark continuity", |_| {}),
        3
    );
    query(&epoch3(&format!(
        "(SELECT durable_digest FROM myrmeon_journal.journal_streams WHERE stream_id={stream} AND epoch=2)"
    )));
    let alter = |from: i64, to: i64| {
        format!(
            "UPDATE myrmeon_journal.journal_events SET sequence={to}
        WHERE stream_id={stream} AND sequence={from}"
        )
    };
    for (seq, applied) in [(1025, 1), (writer.sequence as i64, 4)] {
        query(&alter(seq, -seq));
        assert_eq!(
            blocked_before_probe(config, domain, writer, "durable prefix gap", |_| {}),
            applied
        );
        query(&alter(-seq, seq));
    }
    let last = |digest: Digest| {
        format!(
            "UPDATE myrmeon_journal.journal_streams SET durable_digest='{}'
        WHERE stream_id={stream} AND epoch>=4",
            digest.hex()
        )
    };
    query(&last(wrong));
    assert_eq!(
        blocked_before_probe(
            config,
            domain,
            RecoveryAnchor {
                event_id: wrong,
                ..writer
            },
            "durable digest mismatch",
            |_| {}
        ),
        4
    );
    query(&last(writer.event_id));
    // A valid envelope with the wrong risk predecessor gets past row validation.
    // The Core must reject it after at least one page has already been applied.
    let rows = query(&format!(
        "SELECT payload::text FROM myrmeon_journal.journal_events
        WHERE stream_id={stream} AND sequence=1500"
    ));
    let original = DomainEvent::from_json(&Json::parse(row_text(&rows[0], 0, "event").unwrap()).unwrap()).unwrap();
    query(&format!(
        "UPDATE myrmeon_journal.journal_events SET event_id='{}' WHERE stream_id={stream} AND sequence=1500",
        wrong.hex()
    ));
    assert_eq!(
        blocked_before_probe(config, domain, writer, "journal event_id mismatch", |_| {}),
        1
    );
    let mut corrupt = original.clone();
    corrupt.payload = corrupt.payload.set("before", Json::str(wrong.hex()));
    corrupt.payload_digest = Digest::of_json(&corrupt.payload);
    corrupt.event_id = corrupt.compute_event_id();
    let replace = |e: &DomainEvent| {
        format!(
            "UPDATE myrmeon_journal.journal_events
        SET payload={}::jsonb, event_id='{}' WHERE stream_id={stream} AND sequence=1500",
            pg::quote_literal(&e.to_json().canonical_string()),
            e.event_id.hex()
        )
    };
    query(&replace(&corrupt));
    assert_eq!(
        blocked_before_probe(
            config,
            domain,
            writer,
            "durable replay failed at epoch 2 sequence 1500",
            |_| {}
        ),
        1
    );
    query(&replace(&original));
    let mut used = opening(domain, 1);
    lost_ack_order(&mut used, 0, "BTCUSDT", false);
    let before = used.core.to_state_json();
    assert!(paging::restore(
        config,
        &mut used.core,
        6,
        &AuthorityClockHandle::new("b4"),
        RecoveryAccount::External(None),
        writer,
        RecoveryProbe::Native(&mut |_| panic!()),
        |_| panic!()
    )
    .is_err());
    assert_eq!(used.core.to_state_json(), before);
    let mut roomy = config.clone();
    roomy.max_events += 1;
    let (outcome, _) = trial(&roomy, domain, 1, meta, writer, true, Some(8_000));
    assert!(outcome.restore_complete);
}

#[test]
#[ignore = "requires an explicitly configured disposable loopback PostgreSQL cluster"]
fn controlled_pg_paged_full_replay() {
    let pg_config = live_pg_config().expect("dedicated MYRMEON_TEST_PG database required");
    assert_eq!(pg_config.host, "127.0.0.1");
    let mut pg = PgConnection::connect(&pg_config).unwrap();
    let case = std::env::var("MYRMEON_B4_MODE").unwrap_or_else(|_| "checks".into());
    let (count, strategies) = if case == "checks" {
        (3500, 1)
    } else {
        let n = std::env::var("MYRMEON_B4_COUNT").unwrap().parse::<usize>().unwrap();
        let k = std::env::var("MYRMEON_B4_STRATEGIES")
            .unwrap()
            .parse::<usize>()
            .unwrap();
        if matches!(case.as_str(), "boundary-seed" | "boundary") {
            assert_eq!((n, k), (DEFAULT_MAX_REPLAY_EVENTS + 1, 1));
            assert!(std::env::var_os("MYRMEON_B4_STOP").is_some());
        } else {
            assert!(matches!(n, 10_000 | 100_000) && matches!(k, 1 | 5 | 10));
        }
        (n, k)
    };
    let domain = if case == "checks" {
        format!("b4-fixture-{}", crate::jsonutil::now_ns())
    } else {
        format!("b4-{count}-{strategies}")
    };
    let config = RecoveryConfig {
        pg: pg_config,
        stream_id: RecoveryConfig::stream_id_for_risk_domain(&domain),
        replay_through_epoch: None,
        venue_tape: None,
        timeline: "tl-core-recovery".into(),
        boot_file: PathBuf::from("unused"),
        max_events: count,
    };
    let meta = if matches!(case.as_str(), "checks" | "seed" | "boundary-seed") {
        crate::journal::ensure_schema(&mut pg).unwrap();
        if case == "checks" {
            let stream = pg::quote_literal(&config.stream_id);
            assert_eq!(
                blocked_before_probe(
                    &config,
                    &domain,
                    RecoveryAnchor {
                        epoch: 0,
                        sequence: 0,
                        event_id: Digest::ZERO
                    },
                    "NO_DURABLE_PREFIX",
                    |_| {}
                ),
                0
            );
            pg.simple_query(&format!(
                "INSERT INTO myrmeon_journal.journal_streams
                (stream_id, epoch, durable_prefix, durable_digest)
                SELECT {stream}, i, 0, repeat('0',64) FROM generate_series(1,1025) i"
            ))
            .unwrap();
            let mut empty = opening(&domain, strategies).core;
            let outcome = paging::restore(
                &config,
                &mut empty,
                1026,
                &AuthorityClockHandle::new("b4"),
                RecoveryAccount::External(None),
                RecoveryAnchor {
                    epoch: 1025,
                    sequence: 0,
                    event_id: Digest::ZERO,
                },
                RecoveryProbe::Native(&mut |_| panic!()),
                |_| panic!(),
            )
            .unwrap();
            assert_eq!(outcome.reason, "NO_DURABLE_PREFIX");
            assert_eq!(empty.seq(), 0);
            pg.simple_query(&format!(
                "UPDATE myrmeon_journal.journal_streams SET stream_id={stream}||'-empty'
                WHERE stream_id={stream}"
            ))
            .unwrap();
        }
        seed(&mut pg, &config, &domain, strategies)
    } else {
        Json::parse(&std::env::var("MYRMEON_B4_META").unwrap()).unwrap()
    };
    let writer = RecoveryAnchor {
        epoch: 5,
        sequence: count as u64,
        event_id: Digest::parse_hex(meta.str_field("head").unwrap()).unwrap(),
    };
    match case.as_str() {
        "checks" => checks(&mut pg, &config, &domain, &meta, writer),
        "seed" | "boundary-seed" => println!("B4_SEED {}", meta.canonical_string()),
        "paged" | "control" | "boundary" => {
            if case == "boundary" {
                capacity_refusal(&config, &domain, writer);
            }
            trial(
                &config,
                &domain,
                strategies,
                &meta,
                writer,
                case != "control",
                Some(8_000),
            );
        }
        _ => panic!("unknown controlled paging case"),
    }
    eprintln!("LIVE_PG B4 {case} events={count} strategies={strategies}");
}
