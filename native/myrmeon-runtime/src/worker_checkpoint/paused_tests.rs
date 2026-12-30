fn managed_boundary(clean: bool) -> Json {
    use myrmeon_core::{
        core::cut_ref,
        event::MarketCut,
        ids::{InstrumentId, Product, VenueId},
        market::{ChannelKind, SourceBinding},
        strategy::cut_events,
        time::TimelineId,
    };

    let header = managed_metadata(12, 4);
    let resume = header
        .get("resume")
        .unwrap()
        .clone()
        .set("clean_close", Json::Bool(clean));
    let cut = MarketCut {
        venue: VenueId::new("fixture").unwrap(),
        instrument: InstrumentId::new("SAMPLE").unwrap(),
        cut_ref: cut_ref("test", 12, &TimelineId::new("test").unwrap()).unwrap(),
        bids: vec![crate::reader::level("99", "1").unwrap()],
        asks: vec![crate::reader::level("100", "1").unwrap()],
        last_price: None,
    };
    let binding = SourceBinding {
        alias: "book".into(),
        venue: cut.venue.clone(),
        product: Product::Spot,
        instrument: cut.instrument.clone(),
        channel: ChannelKind::BookSnapshot,
        schema_version: "fixture/1".into(),
        required_fields: vec![],
        required_depth: 1,
        freshness_ns: 0,
        authorized_scope: "test".into(),
    };
    let event = cut_events(&cut, &[binding]).unwrap().pop().unwrap();
    let occurrence = Json::str(&event.native_occurrence_id);
    let source = Json::object()
        .set("generation", Json::int(1))
        .set("sequence", Json::int(12))
        .set("occurrence", occurrence.clone());
    let dedup = Json::object()
        .set("duplicate_events", Json::int(2))
        .set("stale_generation_events", Json::int(1))
        .set("window", Json::int(8192))
        .set("last_by_source", Json::object().set("book", source))
        .set(
            "recent",
            Json::array(vec![Json::array(vec![Json::str("book"), occurrence])]),
        );
    let quality = Json::object()
        .set("schema", Json::str("myrmeon-worker-gap-checkpoint/1"))
        .set("manifest", header.get("manifest_digest").unwrap().clone())
        .set("gaps", Json::array(vec![]))
        .set("repairs", Json::object().set("book", event.to_json()));
    let book = Json::object()
        .set("product", Json::str("SPOT"))
        .set("cut", cut.to_json());
    header
        .set("resume", resume)
        .set("dedup", dedup)
        .set("quality", quality)
        .set("source_cuts", Json::array(vec![book]))
}

#[test]
fn paused_continuity_rejects_resealed_market_changes_even_with_fresh_acks() {
    const KEY: &str = "paused_continuity_digest";
    let dir = std::env::temp_dir().join(format!(
        "myrmeon-continuity-{}-{}",
        std::process::id(),
        jsonutil::now_ns()
    ));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join(MANAGED_PRIVATE_STATE_FILE);
    let seal = |header: Json, generation| {
        let ack = PreparedCheckpoint::new(header, br#"{"samples":4}"#.to_vec())
            .encode_generation(generation)
            .unwrap()
            .commit(&path)
            .unwrap()
            .ack
            .unwrap();
        assert!(ack.get(KEY).is_none());
        assert!(jsonutil::load(&path).unwrap().get(KEY).is_none());
        ack
    };
    let old = seal(managed_boundary(true), 4);
    let verified = verify_committed_file(&path, &old).unwrap();
    let pin = verified.get(KEY).unwrap().clone();
    let next = managed_boundary(false);
    let valid = seal(next.clone(), 5);
    let pinned = valid.clone().set(KEY, pin.clone());
    let fresh = verify_committed_file(&path, &pinned).unwrap();
    assert!(fresh.get(KEY).is_none());
    assert_eq!(fresh.get("state_digest"), verified.get("state_digest"));
    assert!(verify_committed_file(&path, &valid.set(KEY, Json::Null)).is_err());

    let dedup = next.get("dedup").unwrap().clone();
    let quality = next.get("quality").unwrap().clone();
    for (key, value) in [
        ("dedup", dedup.clone().set("recent", Json::array(vec![]))),
        ("dedup", dedup.clone().set("last_by_source", Json::object())),
        ("dedup", dedup.set("duplicate_events", Json::int(0))),
        ("source_cuts", Json::array(vec![])),
        ("quality", quality.set("repairs", Json::object())),
        ("warmup_samples", Json::int(5)),
        ("state_schema", Json::str("another-state/1")),
    ] {
        let altered = next.clone().set(key, value);
        assert!(paused_continuity_digest(&altered).is_some());
        let ack = seal(altered, 6);
        let facts = verify_committed_file(&path, &ack).unwrap();
        assert_eq!(facts.get("state_digest"), verified.get("state_digest"));
        assert!(
            matches!(verify_committed_file(&path, &ack.set(KEY, pin.clone())),
            Err(EconError::InvalidJson(reason)) if reason == "paused PAPER checkpoint continuity mismatch"),
            "{key}"
        );
    }

    // Legacy and incomplete metadata can still serve ordinary verification,
    // but neither a missing value nor explicit null can satisfy a pause pin.
    for partial in [
        managed_metadata(12, 4),
        next.clone().set("dedup", Json::object()),
        next.clone().set("quality", Json::Null),
        next.set("source_cuts", Json::array(vec![Json::object()])),
    ] {
        let resume = partial
            .get("resume")
            .unwrap()
            .clone()
            .set("clean_close", Json::Bool(true));
        let ack = seal(partial.set("resume", resume), 7);
        assert!(verify_committed_file(&path, &ack)
            .unwrap()
            .get(KEY)
            .is_none());
        assert!(verify_committed_file(&path, &ack.set(KEY, pin.clone())).is_err());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
#[test]
fn paused_observer_matches_only_the_exact_sealed_value() {
    let dir = std::env::temp_dir().join(format!(
        "myrmeon-observer-{}-{}",
        std::process::id(),
        jsonutil::now_ns()
    ));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join(MANAGED_PRIVATE_STATE_FILE);
    let observer = Json::object().set("sequence", Json::int(34));
    let expected = |metadata| {
        PreparedCheckpoint::new(metadata, b"{}".to_vec())
            .encode_generation(5)
            .unwrap()
            .commit(&path)
            .unwrap()
            .ack
            .unwrap()
            .set("paused_observer", observer.clone())
    };
    for actual in [
        None,
        Some(Json::object().set("sequence", Json::int(33))),
        Some(observer.clone()),
    ] {
        let mut header = managed_metadata(12, 5);
        if let Some(value) = &actual {
            header = header.set("paused_observer", value.clone());
        }
        assert_eq!(
            verify_committed_file(&path, &expected(header)).is_ok(),
            actual.as_ref() == Some(&observer)
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}
