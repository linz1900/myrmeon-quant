/// The PG suite supplies the authoritative proof/negative read tests. This fixture
/// isolates owner work, identical input order and the resident-object trajectory.
#[derive(Debug, Default)]
struct ArchiveReferenceReader {
    rows: std::sync::Mutex<std::collections::BTreeMap<LogicalOrderId, (String, OrderEntry)>>,
    calls: std::sync::atomic::AtomicUsize,
}

impl HistoricalOrderReader for ArchiveReferenceReader {
    fn by_id(&self, id: LogicalOrderId) -> Result<(String, OrderEntry)> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.rows.lock().unwrap().get(&id).cloned().ok_or(EconError::NotFound { what: "fixture archive" })
    }
    fn by_client(&self, client: &str) -> Result<(String, OrderEntry)> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.rows.lock().unwrap().values().find(|(_, o)| o.client_order_id.as_str()==client)
            .cloned().ok_or(EconError::NotFound { what: "fixture archive" })
    }
}

fn fixture_archive_proof(core: &EconomicCore, key: &str, opening: Digest) -> Json {
    let (o, origin, proposal, transport) = core.local_unsent_identity(key).expect("eligible fixture order");
    let seq = Json::int(core.seq() as i64);
    let epoch = Json::int(core.stream_epoch() as i64);
    let event = Json::str(core.last_event_id().unwrap().hex());
    let stream = Json::str(format!("domain:{}", core.config().descriptor.risk_domain.as_str()));
    let marker = Json::str(Digest::of(b"owner-unit-test; real sealed slots exercised by PG tests").hex());
    let scope = Json::object().set("logical_run",Json::str(core.config().logical_run.as_str()))
        .set("risk_domain",Json::str(core.config().descriptor.risk_domain.as_str()))
        .set("timeline",Json::str(core.timeline().as_str())).set("require_identity_index",Json::Bool(true))
        .set("config_digest",Json::str(Digest::of_json(&core.config().to_json()).hex()))
        .set("stream_id",stream.clone()).set("opening_digest",Json::str(opening.hex()));
    let anchor = Json::object().set("sequence",seq.clone()).set("epoch",epoch.clone())
        .set("event_id",event.clone()).set("prefix_digest",marker.clone()).set("envelope_digest",marker.clone());
    let coverage = Json::object().set("stream_id",stream).set("coverage_sequence",seq.clone())
        .set("coverage_epoch",epoch).set("coverage_event_id",event).set("coverage_chain",marker.clone());
    Json::object().set("class",Json::str("LOCAL_PROVEN_NOT_SENT")).set("generation",Json::int(1))
        .set("account",Json::str(core.config().descriptor.account.as_str())).set("decision_key",Json::str(key))
        .set("order_id",Json::str(o.id.hex())).set("order_digest",Json::str(Digest::of_json(&o.to_state_json()).hex()))
        .set("origin",Json::str(origin.hex())).set("proposal_digest",Json::str(proposal.hex()))
        .set("transport_digest",Json::str(transport.hex())).set("scope",scope).set("anchor",anchor)
        .set("identity_coverage",coverage).set("slot_digest",marker)
        .set("release_sequence",seq).set("release_logical_ns",Json::int(1000))
}

fn compare_archive_economics(core: &EconomicCore, full: &EconomicCore, strategy: &StrategyId) {
    assert_eq!(core.ledger(), full.ledger());
    assert_eq!(core.perp().to_state_json(), full.perp().to_state_json());
    assert_eq!(core.risk_view(strategy).unwrap(), full.risk_view(strategy).unwrap());
    assert_eq!(core.auth_generation(), full.auth_generation());
    assert_eq!(core.financial_revision(), full.financial_revision());
    assert_eq!(core.settlement_blocked(strategy), full.settlement_blocked(strategy));
    assert_eq!(core.has_unresolved_settlement(), full.has_unresolved_settlement());
    assert_eq!(core.decision_origins, full.decision_origins);
    assert_eq!(core.transport_seen, full.transport_seen);
    assert_eq!(core.venue_index, full.venue_index);
    assert_eq!(core.fill_index, full.fill_index);
    assert_eq!(core.installed_reports, full.installed_reports);
    for (id,o) in full.orders() {
        if full.order_obligation_open(o) { assert_eq!(core.order(id), Some(o)); }
    }
}

#[test]
fn round9_archive_owner_spot_perp_convergence_and_late_input_parity() {
    use std::sync::atomic::Ordering;
    let price = Price::parse("100").unwrap();
    for product in [Product::Spot, Product::Perpetual] {
        let mut f = fixture_for(Mode::Paper, "sim", product);
        let opening = f.core.semantic_digest();
        let mut full = f.core.clone();
        let reader = Arc::new(ArchiveReferenceReader::default());
        f.core.set_historical_order_reader(reader.clone());
        let mut first = None;
        let mut readings = Vec::new();
        for slot in 0..52 {
            let mut proposal = make_proposal(&f,slot,Side::Buy,"100","1");
            let Action::PlaceIoc { product: p, .. } = &mut proposal.actions[0] else { unreachable!() };
            *p = product;
            let before = f.core.seq() - full.seq();
            let r = full.admit(&proposal,&f.logical,&f.mono,Some(price)).unwrap();
            let a = f.core.admit(&proposal,&f.logical,&f.mono,Some(price)).unwrap();
            assert_eq!(a.disposition,Disposition::Accepted);
            assert_eq!((a.decision_key.as_str(), &a.disposition, a.economic_revision, &a.order_refs),
                       (r.decision_key.as_str(), &r.disposition, r.economic_revision, &r.order_refs));
            // Each receipt refers to the actual accepted Journal position of its own stream.
            assert_eq!(a.accepted_cursor, r.accepted_cursor + before);
            let approved = &a.order_refs[0];
            let id = approved.logical_order_id;
            compare_archive_economics(&f.core,&full,&f.strategy);
            if slot == 0 {
                let start = transport_start(&f, approved, 1);
                f.core.install_transport_fact(&start,&f.logical,&f.mono).unwrap();
                full.install_transport_fact(&start,&f.logical,&f.mono).unwrap();
                compare_archive_economics(&f.core,&full,&f.strategy);
                let report = fill_report(&f,approved,VenueReportKind::Filled,"1","100","0.1","archive-filled");
                f.core.apply_report(&report,&f.logical,&f.mono).unwrap();
                full.apply_report(&report,&f.logical,&f.mono).unwrap();
            } else if slot == 1 {
                for core in [&mut f.core,&mut full] {
                    core.hold_unknown_obligation(&id,AmbiguousDeliveryReason::OutcomeFactMissing,&Json::object(),&f.logical,&f.mono).unwrap();
                }
            } else if slot > 2 {
                for core in [&mut f.core,&mut full] {
                    core.install_local_not_sent(&id,LocalNotSentReason::WriterQueueFull,&Json::object(),&f.logical,&f.mono).unwrap();
                }
                compare_archive_economics(&f.core,&full,&f.strategy);
                let proof = fixture_archive_proof(&f.core,&a.decision_key,opening);
                reader.rows.lock().unwrap().insert(id,(a.decision_key.clone(),f.core.order(&id).unwrap().clone()));
                assert!(f.core.archive_local_unsent(&proof,&f.logical,&f.mono).unwrap());
                assert_eq!(f.core.historical_order(id).unwrap().as_ref(), full.order(&id));
                f.core.release_durable_archives(f.core.seq());
                if first.is_none() { first = Some((proposal.clone(),a.clone(),r.clone())); }
                if slot % 16 == 3 { readings.push((full.orders().count(),f.core.orders().count())); }
            }
            compare_archive_economics(&f.core,&full,&f.strategy);
            f.core.drain_events();
            full.drain_events();
        }
        assert_eq!(readings,vec![(4,3),(20,3),(36,3),(52,3)]);
        assert_eq!(reader.calls.load(Ordering::Relaxed),0);
        let (proposal,mut a,mut r) = first.unwrap();
        // A repeated trigger returns the original identity and cursors with Duplicate disposition.
        a.disposition = Disposition::Duplicate;
        r.disposition = Disposition::Duplicate;
        assert_eq!(f.core.admit(&proposal,&f.logical,&f.mono,Some(price)).unwrap(),a);
        assert_eq!(full.admit(&proposal,&f.logical,&f.mono,Some(price)).unwrap(),r);
        assert_eq!(reader.calls.load(Ordering::Relaxed),0);
        let report=fill_report(&f,&a.order_refs[0],VenueReportKind::Filled,"1","100","0.1","archive-late");
        let raw=Json::object().set("kind",Json::str("VENUE_REPORT")).set("body",report.to_json())
            .set("received_boot",Json::str(&f.mono.boot_namespace)).set("received_ticks",Json::int(f.mono.ticks_ns));
        f.core.hold_historical_input(raw.clone(),&f.logical,&f.mono).unwrap();
        let held_events=f.core.drain_events();
        let saved=f.core.compact_recovery_image().unwrap();
        let mut recovered=EconomicCore::from_recovery_image(saved).unwrap();
        assert_eq!(recovered.held_historical_input(),Some(&raw));
        assert!(held_events.iter().any(|e| e.payload.get("disposition").and_then(Json::as_str)==Some("HISTORICAL_INPUT_HELD")));
        recovered.set_historical_order_reader(reader.clone());
        // Even a completion carrying the exact held digest cannot substitute for
        // the absent economic event, both live and when folding the confirmed tail.
        let seq = recovered.seq();
        assert!(recovered.complete_historical_input(&f.logical, &f.mono).is_err());
        assert_eq!(recovered.seq(), seq);
        let false_completion = DomainEvent { payload: Json::object()
            .set("disposition", Json::str("HISTORICAL_INPUT_APPLIED"))
            .set("input_digest", Json::str(Digest::of_json(&raw).hex())), ..held_events[0].clone() };
        assert!(recovered.replay_historical_input(&false_completion, false).is_err());
        assert_eq!(recovered.held_historical_input(), Some(&raw));
        for _ in 0..2 {
            let actual=recovered.apply_report(&report,&f.logical,&f.mono);
            let expected=full.apply_report(&report,&f.logical,&f.mono);
            assert_eq!(actual,expected);
            compare_archive_economics(&recovered,&full,&f.strategy);
            if actual.is_ok() && recovered.held_historical_input().is_some() {
                recovered.complete_historical_input(&f.logical,&f.mono).unwrap();
            }
        }
        assert_eq!(reader.calls.load(Ordering::Relaxed),1);
        println!("product={product:?} full_vs_retained={readings:?} retained_decisions={} verified_cold_reads=1 admission_reads=0",f.core.decisions.len());
    }
}

#[test]
fn round9_archive_rechecks_financial_liabilities_after_proof() {
    let mut f = fixture();
    let opening = Digest::of_json(&f.core.semantic_snapshot());
    let proposal = make_proposal(&f, 55, Side::Buy, "100", "1");
    let receipt = f.core.admit(&proposal, &f.logical, &f.mono, None).unwrap();
    let reference = &receipt.order_refs[0];
    let id = reference.logical_order_id;
    f.core.install_local_not_sent(&id, LocalNotSentReason::WriterQueueFull, &Json::object(), &f.logical, &f.mono).unwrap();
    f.core.drain_events();
    f.core.set_historical_order_reader(Arc::new(ArchiveReferenceReader::default()));
    let proof = fixture_archive_proof(&f.core, &receipt.decision_key, opening);
    let assert_retained = |core: &mut EconomicCore| {
        let before = core.semantic_digest();
        assert!(!core.archive_local_unsent(&proof, &f.logical, &f.mono).unwrap());
        assert_eq!(core.semantic_digest(), before);
        assert!(core.order(&id).is_some());
    };
    let mut due = f.core.clone();
    due.ledger.strategy_mut(&f.strategy).unwrap().assets.cover_observed_fill(&AssetId::new("TESTFEE").unwrap(), Cash::parse("1").unwrap()).unwrap();
    assert!(due.has_unresolved_settlement());
    assert_retained(&mut due);
    let mut pending = f.core.clone();
    let report = fill_report(&f, reference, VenueReportKind::Filled, "1", "100", "0.1", "held-native");
    let key = EconomicCore::fill_key(&report).unwrap();
    pending.pending_fills.insert(key, (id, report.clone(), pending.seq().into()));
    assert_retained(&mut pending);
    let mut outstanding = f.core.clone();
    outstanding.orders.get_mut(&id).unwrap().terminal_cumulative_qty = Some(Cash::parse("1").unwrap());
    assert_retained(&mut outstanding);
    let mut estimate = f.core.clone();
    estimate.orders.get_mut(&id).unwrap().estimated_reserve_shortfall = Cash::parse("1").unwrap();
    assert_retained(&mut estimate);
    let mut discrepancy = f.core.clone();
    discrepancy.orders.get_mut(&id).unwrap().close_position_discrepancy = true;
    assert_retained(&mut discrepancy);
    let mut unclaimed = f.core.clone();
    let mut external = report;
    external.client_order_id = "unknown-client".into();
    unclaimed.apply_report(&external, &f.logical, &f.mono).unwrap();
    assert!(unclaimed.has_unresolved_settlement());
    assert_retained(&mut unclaimed);
}

#[test]
#[ignore = "generates a legal economic disk image larger than the IPC frame limit"]
fn round9_large_economic_image_roundtrips_actual_admissions() {
    let mut f = fixture();
    let price = Price::parse("100").unwrap();
    for n in 0..8192 {
        let proposal = make_proposal(&f,n,Side::Buy,"100","1");
        let receipt = f.core.admit(&proposal,&f.logical,&f.mono,Some(price)).unwrap();
        assert_eq!(receipt.disposition, Disposition::Accepted);
        f.core.install_local_not_sent(&receipt.order_refs[0].logical_order_id, LocalNotSentReason::WriterQueueFull,
            &Json::object(), &f.logical, &f.mono).unwrap();
        f.core.drain_events();
    }
    let expected = f.core.semantic_digest();
    let text = f.core.compact_recovery_image().unwrap().canonical_string();
    drop(f);
    assert!(text.len() > crate::json::MAX_DOCUMENT_BYTES);
    assert!(Json::parse(&text).is_err());
    let bytes = text.len();
    let parsed = Json::parse_persisted_economic_state(&text).unwrap();
    drop(text);
    let restored = EconomicCore::from_recovery_image(parsed).unwrap();
    assert_eq!(restored.orders().count(),8192);
    assert_eq!(restored.semantic_digest(), expected);
    eprintln!("large economic image bytes={bytes} orders=8192 restored_digest={}",expected.hex());
}

#[test]
fn round9_archive_preserves_proposal_binding_through_all_ingress_paths() {
    let mut f = fixture();
    let opening = f.core.clone();
    let mut submitted = make_proposal(&f, 81, Side::Buy, "100", "1");
    let original = submitted.clone();
    let accepted = f.core.admit(&submitted,&f.logical,&f.mono,None).unwrap();
    let id=accepted.order_refs[0].logical_order_id;
    f.core.install_local_not_sent(&id,LocalNotSentReason::WriterQueueFull,&Json::object(),&f.logical,&f.mono).unwrap();
    let events=f.core.drain_events();
    let key = &accepted.decision_key;
    let digest = original.payload_digest();
    assert_eq!(accepted.order_refs[0].logical_payload_digest,digest);
    submitted.dependencies.push(Digest::of(b"different original bytes under the same key"));
    assert_ne!(submitted.payload_digest(),digest);
    assert_eq!(f.core.decision(key).unwrap().original_proposal.as_ref(),Some(&original));
    for mut source in [f.core.clone(),opening.replay_owned_batch(&events).unwrap(),
                       EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap()] {
        assert_eq!(source.local_unsent_identity(key).unwrap().2,digest);
        let mut proof = fixture_archive_proof(&source,key,Digest::of(b"fixture"));
        proof = proof.set("proposal_digest",Json::str(submitted.payload_digest().hex()));
        source.set_historical_order_reader(Arc::new(ArchiveReferenceReader::default()));
        assert!(!source.archive_local_unsent(&proof,&f.logical,&f.mono).unwrap());
        assert!(source.order(&id).is_some());
        let repeat=source.admit_decision(&submitted,&f.logical,&f.mono,None).unwrap();
        assert!(!repeat.installed && !repeat.should_submit);
        assert!(matches!(repeat.receipt.disposition,Disposition::Conflict{..}));
        assert_eq!(source.decision(key).unwrap().payload_digest,digest);
    }
    let mut body=f.core.semantic_snapshot();
    let Json::Object(fields)=&mut body else { unreachable!() };
    let Json::Array(rows)=fields.get_mut("decisions").unwrap() else { unreachable!() };
    rows[0]=rows[0].clone().set("original_proposal",submitted.to_json());
    let seal=Digest::of_json(&body);
    let wrong=body.set("digest",Json::str(seal.hex()));
    assert!(EconomicCore::from_state_json(&wrong).is_err());
    let ev=events.iter().find(|e|e.event_type==DomainEventType::DecisionAccepted).unwrap();
    let changed=ev.payload.clone().set("original_proposal",submitted.to_json());
    assert!(EconomicCore::verified_proposal(&changed,&accepted,digest,Some(&f.strategy)).is_err());
    let mut legacy=f.core.clone();
    legacy.decisions.get_mut(key.as_str()).unwrap().original_proposal=None;
    let wrong=changed.set("payload_digest",Json::str(submitted.payload_digest().hex()));
    assert!(legacy.rebuild_legacy_decision_origin(&wrong,&accepted,submitted.payload_digest(),ev).is_err());
    assert!(legacy.decision(key).unwrap().original_proposal.is_none());
    assert!(legacy.rebuild_legacy_decision_origin(&ev.payload,&accepted,digest,ev).unwrap());
    assert_eq!(legacy.local_unsent_identity(key).unwrap().2,digest);
}

#[test]
#[ignore = "retained working-set probe, run one case per fresh process"]
fn round9_archive_retained_working_set() {
    let count = std::env::var("MYRMEON_R9_PROBE_ORDERS").unwrap().parse::<u32>().unwrap();
    assert!((1..=8192).contains(&count));
    let evict=std::env::var("MYRMEON_R9_PROBE_MODE").unwrap();
    assert!(matches!(evict.as_str(),"archive"|"resident"));
    let mut f=fixture();
    let opening=f.core.semantic_digest();
    // This probe measures the resident Core. Real archive bytes and cold PG reads are
    // verified separately. The reader has no retained bodies and must never be called.
    let reader=Arc::new(ArchiveReferenceReader::default());
    f.core.set_historical_order_reader(reader.clone());
    let price=Price::parse("100").unwrap();
    for n in 0..count {
        let proposal=make_proposal(&f,n,Side::Buy,"100","1");
        let receipt=f.core.admit(&proposal,&f.logical,&f.mono,Some(price)).unwrap();
        let id=receipt.order_refs[0].logical_order_id;
        f.core.install_local_not_sent(&id,LocalNotSentReason::WriterQueueFull,&Json::object(),&f.logical,&f.mono).unwrap();
        if evict=="archive" {
            let proof=fixture_archive_proof(&f.core,&receipt.decision_key,opening);
            assert!(f.core.archive_local_unsent(&proof,&f.logical,&f.mono).unwrap());
        }
        f.core.drain_events();
        if n%16==15 { f.core.release_durable_archives(f.core.seq()); }
    }
    f.core.release_durable_archives(f.core.seq());
    assert_eq!(reader.calls.load(std::sync::atomic::Ordering::Relaxed),0);
    assert_eq!(f.core.orders().count(),if evict=="archive" { 0 } else { count as usize });
    println!("R9_RETAINED orders={} decisions={} archived={} cold_reads=0",f.core.orders().count(),f.core.decisions.len(),f.core.archived_order_count());
    use std::io::Write;
    std::io::stdout().flush().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(350));
    std::hint::black_box(f.core);
}
