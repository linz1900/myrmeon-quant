//! Only the three original writes pass through the fixture Gateway. The
//! restarted Core gets the acknowledged Journal events and no Worker session.
use super::*;
use myrmeon_core::event::{DomainEvent, DomainEventType};

const FIELD: &str = "independent_spot_sale";

pub(super) fn opening(books: &Books) -> EconomicCore {
    let rt = &books.sim.rt;
    // Match funded_books_with_limits, which adds the second instrument
    // immediately after constructing the opening.
    let mut config = rt.config.clone();
    config.spot_instruments.clear();
    let mut core = prepare_core(&config, &rt.timeline);
    core.install_spot_instrument(
        InstrumentId::new("ETHUSDT").unwrap(),
        AssetId::new("ETH").unwrap(),
    )
    .unwrap();
    core
}

fn replayed(books: &Books) -> EconomicCore {
    let mut core = opening(books);
    core.replay_events(books.sim.recorded_appends.as_ref().unwrap())
        .unwrap();
    assert_eq!(
        core.semantic_digest(),
        books.sim.rt.core().semantic_digest()
    );
    assert_eq!(
        core.last_event_id(),
        Some(books.sim.rt.journal.durable_digest())
    );
    assert_eq!(core.stream_epoch(), 1);
    assert_eq!(core.auth_generation(), 1);
    core
}

fn counted(mut cut: VenueCut) -> IndependentSpotEvidence {
    let wallet = cut
        .scan
        .wallet
        .clone()
        .set("historyFromId", Json::int(0))
        .set(
            "tradeCounts",
            Json::object()
                .set("BTCUSDT", Json::int(0))
                .set("ETHUSDT", Json::int(1)),
        );
    for page in &mut cut.history {
        let Json::Object(fields) = page else {
            unreachable!()
        };
        let observed = fields.remove("observed_ms").unwrap();
        fields.insert("updateTime".into(), observed);
        fields.insert("uid".into(), Json::int(cut.scan.native_uid));
        fields.insert("nextCursor".into(), Json::Null);
    }
    cut.with_wallet(wallet).evidence().unwrap()
}

fn rehash(event: &mut DomainEvent) {
    event.payload_digest = Digest::of_json(&event.payload);
    event.event_id = event.compute_event_id();
}

fn advance(mut core: EconomicCore) -> EconomicCore {
    core.set_stream_epoch(2);
    core.set_auth_generation(2);
    core
}

#[test]
fn rc4_recovered_generation_installs_only_a_new_c_sale_and_replays_without_handoff() {
    let mut books = Books::unresolved();
    let prior = replayed(&books);
    let mut core = advance(prior.clone());
    let cut = VenueCut::read(&books);
    let raw = counted(cut.clone());
    let approval = Digest::of(b"controlled Core recovery test");
    let before = core.semantic_digest();
    let bound = core.bind_recovered_spot_sale(&raw, 1, approval).unwrap();
    assert_eq!(before, core.semantic_digest());
    assert_eq!(raw.valid_until_mono_ns(), bound.valid_until_mono_ns());
    let rt = &mut books.sim.rt;
    let mut sale = book_proposal(rt, "C", 6, Side::Sell);
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let mark = Some(Price::parse("100").unwrap());
    let deadline = mono.ticks_ns + rt.config.order_deadline_ns;
    let admit = |core: &mut EconomicCore, p: &DecisionProposal, e: &IndependentSpotEvidence| {
        core.admit_independent_spot_sale(p, &logical, &mono, mark, deadline, e)
    };
    assert!(admit(&mut core, &sale, &bound).is_err());
    sale.auth_generation = 2;
    for e in [&raw, &cut.evidence().unwrap()] {
        assert!(admit(&mut core, &sale, e).is_err());
    }
    for name in ["A", "B"] {
        let mut wrong = book_proposal(rt, name, 6, Side::Sell);
        wrong.auth_generation = 2;
        wrong.actions = sale.actions.clone();
        assert!(admit(&mut core, &wrong, &bound).is_err());
    }
    let mut expired = mono.clone();
    expired.ticks_ns = bound.valid_until_mono_ns();
    assert!(core
        .check_counted_spot_sale_resources(&sale, &bound, &expired)
        .is_err());
    assert_eq!(core.semantic_digest(), before);
    assert!(core.drain_events().is_empty());
    let mut ordinary = core.clone();
    let refusal = ordinary
        .admit_at_trigger_deadline(&sale, &logical, &mono, mark, deadline)
        .unwrap();
    assert_eq!(
        refusal.disposition.code(),
        Some("CAPITAL_CONTRACT_AUTHORITY")
    );
    assert!(refusal.order_refs.is_empty());
    assert_ne!(ordinary.last_event_id(), core.last_event_id());
    assert!(ordinary
        .bind_recovered_spot_sale(&raw, 1, approval)
        .is_err());
    assert!(admit(&mut ordinary, &sale, &bound).is_err());

    core.check_counted_spot_sale_resources(&sale, &bound, &mono)
        .unwrap();
    let receipt = admit(&mut core, &sale, &bound).unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted);
    let [order] = receipt.order_refs.as_slice() else {
        panic!("expected one sale")
    };
    assert_eq!(order.auth_generation, 2);
    assert_eq!(order.strategy_instance.as_str(), "C");
    assert_eq!(order.side, Side::Sell);
    assert_eq!(order.reserved_qty, Qty::parse("0.1").unwrap());
    let installed = core.order(&order.logical_order_id).unwrap();
    assert_eq!(installed.auth_generation, 2);
    assert_eq!(installed.reserved_qty, cash("0.1"));
    assert!(!installed.writer_started && !installed.handed_off);
    for (id, old) in prior.orders() {
        assert_eq!(old.auth_generation, 1);
        assert_eq!(core.order(id), Some(old));
        assert_eq!(
            core.capital().order_owner(id),
            prior.capital().order_owner(id)
        );
    }
    assert!(core.capital_domain_uncertain());
    assert_eq!(
        core.ledger()
            .allocated_reserved(&AssetId::new("USDT").unwrap())
            .unwrap(),
        cash("20.02")
    );
    let events = core.drain_events();
    let [accepted, installation] = events.as_slice() else {
        panic!("expected a decision and installation")
    };
    assert_eq!(accepted.event_type, DomainEventType::DecisionAccepted);
    assert_eq!(installation.event_type, DomainEventType::OrderInstalled);
    assert!(events
        .iter()
        .all(|e| e.auth_generation == 2 && e.stream_epoch == 2));
    let row = accepted.payload.get(FIELD).unwrap();
    assert_eq!(
        row.str_field("schema"),
        Ok("myrmeon-controlled-independent-spot-sale/3")
    );
    let context = row.get("recovery").unwrap();
    assert_eq!(context.str_field("approval").unwrap(), approval.hex());
    assert_eq!(
        context.str_field("head").unwrap(),
        prior.last_event_id().unwrap().hex()
    );
    assert_eq!(context.int_field("previous_generation"), Ok(1));
    assert_eq!(context.int_field("target_generation"), Ok(2));
    assert_eq!(context.int_field("prior_epoch"), Ok(1));
    assert_eq!(context.int_field("stream_epoch"), Ok(2));
    let old = context.get("historical_orders").unwrap();
    for name in ["A", "B", "C"] {
        assert_ne!(
            Digest::parse_hex(old.str_field(name).unwrap()).unwrap(),
            Digest::ZERO
        );
    }

    let mut replay = prior.clone();
    for (key, replacement) in [
        ("approval", Json::str(Digest::of(b"changed approval").hex())),
        ("previous_generation", Json::int(2)),
        ("target_generation", Json::int(3)),
        ("stream_epoch", Json::int(3)),
        ("head", Json::str(Digest::of(b"other head").hex())),
        ("grant", Json::str(Digest::of(b"other grant").hex())),
        (
            "historical_orders",
            old.clone().set("A", old.get("B").unwrap().clone()),
        ),
    ] {
        let mut changed = accepted.clone();
        let forged = row
            .clone()
            .set("recovery", context.clone().set(key, replacement));
        changed.payload = changed.payload.set(FIELD, forged);
        rehash(&mut changed);
        assert!(
            replay.replay_event(&changed).is_err(),
            "accepted altered {key}"
        );
        assert_eq!(replay.semantic_digest(), prior.semantic_digest());
    }
    replay.replay_event(accepted).unwrap();
    let pending = replay.semantic_digest();
    let mut changed = installation.clone();
    changed.auth_generation = 3;
    rehash(&mut changed);
    assert!(replay.replay_event(&changed).is_err());
    assert_eq!(pending, replay.semantic_digest());
    let mut changed = installation.clone();
    changed.stream_epoch = 3;
    rehash(&mut changed);
    assert!(replay.replay_event(&changed).is_err());
    assert_eq!(pending, replay.semantic_digest());
    replay.replay_event(installation).unwrap();
    assert_eq!(core.semantic_digest(), replay.semantic_digest());
    assert!(replay
        .take_independent_spot_sale(order, &bound, &mono)
        .is_err());
    let mut rotated = core.clone();
    rotated.set_auth_generation(3);
    assert!(rotated
        .take_independent_spot_sale(order, &bound, &mono)
        .is_err());
    core.take_independent_spot_sale(order, &bound, &mono)
        .unwrap();
    assert!(core
        .take_independent_spot_sale(order, &bound, &mono)
        .is_err());
    books.assert_receipts(None);
}

#[test]
fn rc4_recovered_generation_requires_replayed_head_and_matching_original_identities() {
    let books = Books::unresolved();
    let prior = replayed(&books);
    let cut = VenueCut::read(&books);
    let raw = counted(cut.clone());
    let approval = Digest::of(b"controlled Core recovery test");
    let mut same_epoch = prior.clone();
    same_epoch.set_auth_generation(2);
    let mut skipped = advance(prior.clone());
    skipped.set_auth_generation(3);
    let checkpoint = EconomicCore::from_recovery_image(prior.recovery_image().unwrap()).unwrap();
    for refused in [same_epoch, skipped, advance(checkpoint)] {
        assert!(refused.bind_recovered_spot_sale(&raw, 1, approval).is_err());
    }
    let core = advance(prior);
    assert!(core.bind_recovered_spot_sale(&raw, 2, approval).is_err());
    assert!(core
        .bind_recovered_spot_sale(&raw, 1, Digest::ZERO)
        .is_err());
    assert!(core
        .bind_recovered_spot_sale(&cut.clone().evidence().unwrap(), 1, approval)
        .is_err());
    let bound = core.bind_recovered_spot_sale(&raw, 1, approval).unwrap();
    assert!(core.bind_recovered_spot_sale(&bound, 1, approval).is_err());
    let mut changed = cut;
    let trade = changed.history[1]
        .get("trades")
        .unwrap()
        .as_array()
        .unwrap()[0]
        .clone();
    changed.history[1] = changed.history[1].clone().set(
        "trades",
        Json::array(vec![trade.set("commission", Json::str("0.02"))]),
    );
    assert!(core
        .bind_recovered_spot_sale(&counted(changed), 1, approval)
        .is_err());

    // The economic payload digest is unchanged by a generation change.
    // Replay can still fold these old events, but they cannot support /3.
    for name in ["A", "B", "C"] {
        let mut log = books.sim.recorded_appends.clone().unwrap();
        let accepted = log
            .iter_mut()
            .find(|event| {
                event.event_type == DomainEventType::DecisionAccepted
                    && event
                        .strategy_instance
                        .as_ref()
                        .is_some_and(|owner| owner.as_str() == name)
            })
            .unwrap();
        let proposal = accepted
            .payload
            .get("original_proposal")
            .unwrap()
            .clone()
            .set("auth_generation", Json::int(2));
        accepted.payload = accepted.payload.clone().set("original_proposal", proposal);
        rehash(accepted);
        let mut mixed = opening(&books);
        mixed.replay_events(&log).unwrap();
        assert_eq!(mixed.last_event_id(), core.last_event_id());
        assert!(advance(mixed)
            .bind_recovered_spot_sale(&raw, 1, approval)
            .is_err());
    }
    books.assert_receipts(None);
}
