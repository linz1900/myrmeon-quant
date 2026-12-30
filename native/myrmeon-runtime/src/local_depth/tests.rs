use super::*;
use myrmeon_core::{time::TimelineId, Digest, VenueId};

fn listings() -> LocalListings {
    let rows = Json::parse(include_str!(
        "../../../myrmeon-core/tests/fixtures/local-listings.json"
    ))
    .unwrap();
    LocalListings::read(&rows, Digest::of_json(&rows)).unwrap()
}

fn binding(role: DepthRole) -> SourceBinding {
    SourceBinding {
        alias: "btc".into(),
        venue: VenueId::new("local-cash").unwrap(),
        product: Product::Spot,
        instrument: InstrumentId::new("asset-171").unwrap(),
        channel: ChannelKind::BookSnapshot,
        schema_version: SCHEMA.into(),
        required_fields: vec!["bids".into(), "asks".into()],
        required_depth: 1,
        freshness_ns: 0,
        authorized_scope: role.scope().into(),
    }
}

fn at(ns: i64) -> LogicalTime {
    LogicalTime::new(TimelineId::new("local").unwrap(), ns)
}

fn row(seq: i64, ns: i64) -> Json {
    Json::parse(
        r#"{
        "schema":"local-depth/1","venue":"local-cash","product":"SPOT",
        "native":"BTC-USD","alias":"btc","source_generation":1,
        "bids":[{"price":"99","qty":"0.001"}],"asks":[{"price":"100","qty":"1"}]
    }"#,
    )
    .unwrap()
    .set("occurrence", Json::str(format!("u{seq}")))
    .set("source_sequence", Json::int(seq))
    .set("occurred_at_ns", Json::int(ns))
    .set("received_at_ns", Json::int(ns + 1))
    .set("available_at_ns", Json::int(ns + 2))
}

fn simulation(rows: &[Json]) -> Result<LocalDepth> {
    let role = DepthRole::Simulation;
    LocalDepth::load(&listings(), binding(role), role, at(199), rows)
}

#[test]
fn historical_and_snapshot_consumers_share_exact_events() {
    let rows = [row(1, 10), row(2, 20)];
    let mut stream = simulation(&rows).unwrap();
    let mut history = simulation(&rows).unwrap();
    let target = binding(DepthRole::Simulation);
    assert_eq!(stream.simulation_binding().unwrap(), &target);
    assert_eq!(stream.discover(), history.bindings());
    assert_eq!(
        MarketDataAdapter::capability(&stream),
        HistoricalMarketAdapter::capability(&history)
    );
    assert!(stream.snapshot(&binding(DepthRole::Reference)).is_err());
    let first = stream.snapshot(&target).unwrap();
    assert_eq!(first.logical_time, at(12));
    assert_eq!(first.occurred_at_ns, Some(10));
    assert_eq!(first.received_at_ns, 11);
    assert_eq!(first.binding, target);
    assert!(first.provenance.ends_with("/BTC-USD"));
    let terms = listings()
        .resolve(
            &target.venue,
            Product::Spot,
            &InstrumentId::new("BTC-USD").unwrap(),
            10,
            12,
        )
        .unwrap()
        .digest();
    assert_eq!(first.rules_version, terms.hex());
    assert_eq!(
        NormalizedMarketEvent::from_json(&first.to_json()).unwrap(),
        first
    );
    assert_eq!(
        HistoricalMarketAdapter::next_event(&mut history).unwrap(),
        Some(first)
    );
    assert_eq!(
        MarketDataAdapter::next_event(&mut stream).unwrap(),
        HistoricalMarketAdapter::next_event(&mut history).unwrap()
    );
    assert!(stream.snapshot(&target).is_err());
    assert!(HistoricalMarketAdapter::next_event(&mut history)
        .unwrap()
        .is_none());
}

#[test]
fn reference_cannot_select_the_simulation_binding() {
    let rows = [row(1, 10)];
    let role = DepthRole::Reference;
    let mut source = LocalDepth::load(&listings(), binding(role), role, at(12), &rows).unwrap();
    assert!(source.simulation_binding().is_err());
    let event = source.snapshot(&binding(role)).unwrap();
    assert!(!binding(DepthRole::Simulation).matches_event_identity(&event));
    assert!(LocalDepth::load(
        &listings(),
        binding(role),
        DepthRole::Simulation,
        at(12),
        &rows
    )
    .is_err());
    assert!(simulation(&[rows[0].clone().set("role", Json::str("simulation"))]).is_err());
}

#[test]
fn native_collision_is_scoped_to_venue_and_stable_target() {
    let role = DepthRole::Reference;
    let mut target = binding(role);
    target.venue = VenueId::new("other-cash").unwrap();
    let rows = [row(1, 10).set("venue", Json::str("other-cash"))];
    assert!(simulation(&rows).is_err());
    assert!(LocalDepth::load(&listings(), target.clone(), role, at(12), &rows).is_err());
    target.instrument = InstrumentId::new("opaque-9").unwrap();
    let mut source = LocalDepth::load(&listings(), target.clone(), role, at(12), &rows).unwrap();
    assert_eq!(source.snapshot(&target).unwrap().binding, target);
}

#[test]
fn every_wire_field_is_required_and_book_must_match_the_grid() {
    let sample = row(1, 10);
    let Json::Object(fields) = &sample else {
        unreachable!()
    };
    for key in fields.keys() {
        let mut copy = fields.clone();
        copy.remove(key);
        assert!(simulation(&[Json::Object(copy)]).is_err(), "{key}");
    }
    for (key, value) in [
        ("alias", "other"),
        ("product", "PERP"),
        ("native", "asset-171"),
        ("schema", "local-depth/2"),
    ] {
        assert!(simulation(&[sample.clone().set(key, Json::str(value))]).is_err());
    }
    for bad in [
        r#"[]"#,
        r#"[{"price":"100","qty":"1"}]"#,
        r#"[{"price":"99.001","qty":"1"}]"#,
        r#"[{"price":"99","qty":"0.0001"}]"#,
        r#"[{"price":"99","qty":"1"},{"price":"99","qty":"2"}]"#,
    ] {
        assert!(simulation(&[sample.clone().set("bids", Json::parse(bad).unwrap())]).is_err());
    }
}

#[test]
fn no_lookahead_or_revision_bridging() {
    let role = DepthRole::Simulation;
    assert!(LocalDepth::load(&listings(), binding(role), role, at(11), &[row(1, 10)]).is_err());
    assert!(simulation(&[row(1, 10).set("received_at_ns", Json::int(13))]).is_err());
    assert!(simulation(&[row(1, 99).set("available_at_ns", Json::int(103))]).is_err());
    assert!(simulation(&[row(1, 100)]).is_err());
    assert!(simulation(&[row(1, 101)]).is_ok());
    assert!(simulation(&[row(1, 10), row(2, 101)]).is_err());
}

#[test]
fn duplicate_conflict_gap_epoch_and_clock_regression_fail_closed() {
    for next in [
        row(1, 10),
        row(2, 11).set("occurrence", Json::str("u1")),
        row(3, 11),
        row(2, 11).set("source_generation", Json::int(2)),
        row(2, 9),
        row(2, 11).set("source_sequence", Json::int(1)),
    ] {
        assert!(simulation(&[row(1, 10), next]).is_err());
    }
}
