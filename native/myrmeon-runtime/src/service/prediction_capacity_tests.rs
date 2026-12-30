//! Distinguish observer size, durable registrations and Journal event count.
use super::*;

fn limits(startup: &Startup) -> Json {
    let diagnostics = startup.diagnostics().unwrap();
    assert_eq!(diagnostics.str_field("status"), Ok("VERIFIED"));
    let limits = diagnostics.get("watch_capacity").unwrap().clone();
    assert_eq!(limits.int_field("static_only_limit"), Ok(32));
    assert_eq!(limits.int_field("combined_limit"), Ok(576));
    limits
}

fn static_market_config(count: u64) -> ServiceConfig {
    let mut c = fixture();
    let mut rows = Vec::new();
    for i in 0..count {
        let token = 256 * (i + 1);
        let instrument = market_outcomes(&market(token)).unwrap()[0]
            .instrument
            .to_string();
        if i != 0 {
            c.spot_instruments.insert(
                instrument.clone(),
                (instrument, BTreeSet::from(["desk-tickets".to_owned()])),
            );
        }
        rows.push(row(token));
    }
    c.polymarket = Some(Json::object().set("claims", Json::array(rows)));
    c
}

#[test]
fn static_observer_limit_is_separate_from_mapping_and_extension_count() {
    for (n, ticket, within) in [(32, false, true), (33, false, false), (33, true, true)] {
        let c = static_market_config(n);
        let mut core = opening(&c);
        if ticket {
            let claim = market_outcomes(&market(256 * 40)).unwrap().remove(0);
            register(&mut core, &claim, row(256 * 40));
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let native = controlled(&c, &listener);
        let mut startup = Startup::default();
        startup.validate_tape(&c, &native, &core).unwrap();
        let cut = limits(&startup);
        assert_eq!(
            cut.int_field("registered"),
            Ok(n as i64 + i64::from(ticket))
        );
        assert_eq!(cut.bool_field("static_only"), Ok(!ticket));
        assert_eq!(cut.bool_field("within_limit"), Ok(within));
        if !within {
            let venue = startup
                .take_client(&c, &native, &core)
                .unwrap()
                .activate(Arc::new(|_| true))
                .unwrap();
            let read = venue.watch();
            assert!(
                matches!(read(Default::default()), Err(EconError::LimitExceeded {
                rule: "polymarket_static_observer_claims", ref limit, ref observed
            }) if limit == "32" && observed == "33")
            );
        }
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

#[test]
fn combined_limit_rejects_only_the_overflow_and_preserves_registered_history() {
    let c = fixture();
    let mut core = opening(&c);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let native = controlled(&c, &listener);
    let mut events = core.drain_events();
    let started = std::time::Instant::now();
    for n in 1..=575 {
        let token = 256 * (n + 1);
        let claim = market_outcomes(&market(token)).unwrap().remove(0);
        register(&mut core, &claim, row(token));
    }
    events.extend(core.drain_events());
    let before = core.seq();
    let first = market_outcomes(&market(512)).unwrap().remove(0);
    let excess = market_outcomes(&market(256 * 577)).unwrap().remove(0);
    let logical = LogicalTime::new(TimelineId::new(TIMELINE).unwrap(), 1);
    let mono = MonoTime::new("b4", 1);
    assert!(!core
        .register_personal_market(&first.instrument, &row(512), &logical, &mono)
        .unwrap());
    let overflow =
        core.register_personal_market(&excess.instrument, &row(256 * 577), &logical, &mono);
    assert!(matches!(overflow, Err(EconError::LimitExceeded {
        rule: "polymarket_combined_claims", ref limit, ref observed
    }) if limit == "576" && observed == "577"));
    assert!(core.drain_events().is_empty());
    assert_eq!(core.seq(), before);
    let original = Digest::of_json(&core.semantic_snapshot());
    for epoch in 2..=3 {
        let mut replay = opening(&c);
        replay.replay_events(&events).unwrap();
        assert_eq!(Digest::of_json(&replay.semantic_snapshot()), original);
        let mut startup = Startup::default();
        startup.validate_tape(&c, &native, &replay).unwrap();
        let cut = limits(&startup);
        assert_eq!(cut.int_field("registered"), Ok(576));
        assert_eq!(cut.bool_field("within_limit"), Ok(true));
        let venue = startup
            .take_client(&c, &native, &replay)
            .unwrap()
            .activate(Arc::new(|_| true))
            .unwrap();
        venue
            .install_ticket_market(&first.instrument, &row(512))
            .unwrap();
        assert!(
            matches!(venue.install_ticket_market(&excess.instrument, &row(256 * 577)),
            Err(EconError::LimitExceeded {rule: "polymarket_combined_claims", ref limit, ref observed})
                if limit == "576" && observed == "577")
        );
        venue
            .install_ticket_market(&first.instrument, &row(512))
            .unwrap();
        assert_eq!(replay.personal_markets().len(), 575);
        assert!(replay.drain_events().is_empty());
        eprintln!(
            "B4 personal replay {epoch} claims=576 rejected=577 D={before} elapsed_ms={}",
            started.elapsed().as_millis()
        );
    }
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[cfg(feature = "interval")]
fn window(n: i64) -> String {
    // Five-minute UTC windows starting at 00:05 on 1 January 1970.
    fn instant(seconds: i64) -> String {
        format!(
            "1970-01-{:02}T{:02}:{:02}:00Z",
            seconds / 86400 + 1,
            seconds / 3600 % 24,
            seconds / 60 % 60
        )
    }
    let start = (n + 1) * 300;
    rolling_proof(
        256 * (n as u64 + 1),
        &format!("sample-{start}"),
        &instant(start),
        &instant(start + 300),
    )
}

#[cfg(feature = "interval")]
#[test]
fn rolling_history_keeps_all_proofs_and_three_expired_obligations() {
    use crate::{interval_paper::Pin, interval_rollover::authority};
    let src = rolling_authority(288);
    assert!(authority::derive_window(&rolling_authority(289), 0, &window(0)).is_err());
    assert!(authority::derive_window(&src, 288, &window(288)).is_err());
    let c = rolling_config(src.clone(), &window(0));
    let mut core = opening(&c);
    let mut events = core.drain_events();
    let mut held = BTreeSet::new();
    let mut last_end = 0;
    let started = std::time::Instant::now();
    for n in 1..288 {
        let proof = window(n);
        let next = authority::derive_window(&src, n, &proof).unwrap();
        let pair = Pin::compile(next.get("interval_paper").unwrap(), "paired-sim")
            .unwrap()
            .rolling_pair()
            .unwrap();
        let logical = LogicalTime::new(TimelineId::new(TIMELINE).unwrap(), pair.start_ns);
        last_end = pair.end_ns;
        core.queue_discovered_pair(pair.clone(), proof).unwrap();
        core.stage_interval_pair(&logical, &MonoTime::new("b4", n))
            .unwrap();
        let mut batch = core.drain_events();
        assert_eq!(batch.len(), 1);
        let registration = batch.pop().unwrap();
        assert!(core.instrument_base(&pair.instruments[0]).is_none());
        core.acknowledge_interval_pair(&registration).unwrap();
        events.push(registration);
        if matches!(n, 1 | 144 | 287) {
            let id = 256 * (n as u64 + 1);
            let claim = market_outcomes(&market(id)).unwrap().remove(0);
            accept(&mut core, &claim, "paired", n as u64 + 1, "FAK");
            events.extend(core.drain_events());
            held.insert(claim.instrument.to_string());
        }
    }
    let original = Digest::of_json(&core.semantic_snapshot());
    let before = core.seq();
    assert_eq!(held.len(), 3);
    for epoch in 2..=3 {
        let mut replay = opening(&c);
        replay.replay_events(&events).unwrap();
        assert_eq!(Digest::of_json(&replay.semantic_snapshot()), original);
        let mut startup = Startup::default();
        startup
            .validate_tape(&c, c.polymarket.as_ref().unwrap(), &replay)
            .unwrap();
        let cut = limits(&startup);
        assert_eq!(cut.int_field("registered"), Ok(576));
        assert_eq!(cut.bool_field("within_limit"), Ok(true));
        let before_expiry = crate::account_watch::expired_flat(&replay, last_end - 1);
        let retired = crate::account_watch::expired_flat(&replay, last_end);
        assert_eq!(before_expiry.len(), 570);
        assert_eq!(retired.len(), 571);
        assert!(retired.is_disjoint(&held));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let native = controlled(&c, &listener);
        let venue = startup
            .take_client(&c, &native, &replay)
            .unwrap()
            .activate(Arc::new(|_| true))
            .unwrap();
        let no_references = BTreeSet::new();
        assert_eq!(
            venue
                .watch_claim_counts(&before_expiry, &no_references)
                .unwrap(),
            (6, 576)
        );
        assert_eq!(
            venue.watch_claim_counts(&retired, &no_references).unwrap(),
            (5, 576)
        );
        let late = BTreeSet::from([retired.first().unwrap().as_str()]);
        assert_eq!(venue.watch_claim_counts(&retired, &late).unwrap(), (6, 576));
        assert!(venue
            .watch_claim_counts(&BTreeSet::from([c.instrument.clone()]), &no_references)
            .is_err());
        assert_eq!(
            venue
                .watch_claim_counts(&BTreeSet::new(), &no_references)
                .unwrap(),
            (576, 576)
        );
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        // Exercise the second check when the cut returns to the owner.
        // A cut cannot hide an obligation merely by omitting its balance.
        let comparison = |replay: &EconomicCore, excluded: &BTreeSet<String>| {
            let mut cut = crate::account_watch::Snapshot::default();
            cut.retired = excluded.clone();
            for order in replay.recovery_obligations() {
                cut.order(
                    order.instrument.as_str(),
                    order.venue_order_id.as_deref().unwrap(),
                )
                .unwrap();
            }
            let cfg = replay.config();
            let assets = cfg
                .descriptor
                .settlement_assets
                .iter()
                .chain([&cfg.quote, &cfg.base])
                .collect::<BTreeSet<_>>();
            for asset in assets {
                if !excluded.contains(asset.as_str()) {
                    cut.balance(
                        asset.as_str(),
                        replay.ledger().total(asset).unwrap(),
                        Cash::ZERO,
                    )
                    .unwrap();
                }
            }
            cut.compare(replay, None)
        };
        if epoch == 2 {
            let decision = events
                .iter()
                .position(|event| {
                    event.event_type == myrmeon_core::event::DomainEventType::DecisionAccepted
                })
                .unwrap();
            let mut pending = opening(&c);
            pending.replay_events(&events[..=decision]).unwrap();
            assert_eq!(pending.pending_installations(), 1);
            assert_eq!(pending.recovery_obligations().count(), 0);
            assert!(crate::account_watch::expired_flat(&pending, last_end).is_empty());
            let attempted =
                BTreeSet::from([pending.rolling_proofs()[0].0.instruments[0].to_string()]);
            assert!(comparison(&pending, &attempted).is_err());
            assert_eq!(comparison(&pending, &BTreeSet::new()).unwrap(), None);
        }
        assert_eq!(comparison(&replay, &retired).unwrap(), None);
        let mut disputed = retired.clone();
        disputed.insert(held.first().unwrap().clone());
        assert!(comparison(&replay, &disputed).is_err());
        assert_eq!(replay.recovery_obligations().count(), 3);
        assert_eq!(replay.rolling_proofs().len(), 287);
        assert_eq!(replay.seq(), before);
        assert!(replay.drain_events().is_empty());
        eprintln!("B4 rolling replay {epoch} windows=288 registered=576 expired_flat=571 held=3 D={before} elapsed_ms={}", started.elapsed().as_millis());
    }
}
