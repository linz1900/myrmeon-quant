// This diagnostic feed is restricted to the full stopped-owner fee handoff.
fn steps_lane() -> bool {
    if std::env::var("MYRMEON_RV5_STEPS").as_deref() != Ok("1") {
        return false;
    }
    assert!(fee_lane());
    for key in [
        "MYRMEON_RV5_SERVICE",
        "MYRMEON_RV5_CAPTURE",
        "MYRMEON_RV5_HANDOFF",
    ] {
        assert_eq!(std::env::var(key).as_deref(), Ok("1"), "{key}");
    }
    true
}

// read_batch has already authenticated the full history, replayed Core and
// selected this contract's observations. Revisit that same tail one event at
// a time for the Journal's rolling anchors, including rows with no callback.
fn row_batches(
    config: &myrmeon_platform::pg::PgConfig,
    pin: Pin,
    mut after: Anchor,
    source: &[DurableEpoch],
    reference: &Json,
) -> Json {
    use crate::journal::prefix::replay;
    use myrmeon_platform::pg::PgConnection;

    let start = after.position.sequence;
    assert_eq!((start, pin.head.sequence), (23, 34));
    assert_eq!(reference.get("after"), Some(&after.to_json()));
    assert_eq!(reference.get("through"), Some(&pin.anchor.to_json()));
    let stream = reference.str_field("stream_id").unwrap();
    let mut pg = PgConnection::connect(config).unwrap();
    pg.simple_query("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .unwrap();
    let mut steps = Vec::new();
    let mut callbacks = observations(reference).iter().peekable();
    for event in source
        .iter()
        .flat_map(|epoch| &epoch.events)
        .filter(|e| e.sequence > start)
    {
        assert_eq!(event.sequence, after.position.sequence + 1);
        // An intermediate visit has a one-row budget, not a new Journal
        // head. Require the original full pin on the final visit.
        let range = replay::visit(
            &mut pg,
            stream,
            pin.admission,
            (event.sequence == pin.head.sequence).then_some(pin),
            Some(after),
            None,
            None,
            replay::Limits {
                events: 1,
                canonical_bytes: 2 << 20,
                private_publisher: false,
            },
            |page| {
                assert_eq!(page.as_slice(), std::slice::from_ref(event));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(range.head, pin.head);
        assert_eq!(range.events, 1);
        assert_eq!(range.anchor.position.sequence, event.sequence);
        let mut rows = Vec::new();
        if let Some(row) =
            callbacks.next_if(|row| row.uint_field::<u64>("sequence") == Ok(event.sequence))
        {
            assert_eq!(row.uint_field::<u64>("epoch"), Ok(event.stream_epoch));
            assert_eq!(row.str_field("event_id").unwrap(), event.event_id.hex());
            assert_eq!(
                row.str_field("payload_digest").unwrap(),
                event.payload_digest.hex()
            );
            rows.push(row.clone());
        }
        steps.push(
            reference
                .clone()
                .set("after", after.to_json())
                .set("through", range.anchor.to_json())
                .set("observations", Json::array(rows)),
        );
        after = range.anchor;
    }
    assert!(callbacks.next().is_none());
    assert_eq!(after, pin.anchor);
    pg.simple_query("COMMIT").unwrap();
    Json::array(steps)
}

fn publish_steps(output: &Path, batches: &Json, steps: &Json) -> Digest {
    let rows = steps.as_array().unwrap();
    assert_eq!(rows.len(), 11);
    for pair in rows.windows(2) {
        assert_eq!(pair[0].get("through"), pair[1].get("after"));
    }
    for (key, segment) in [
        ("first", &rows[..4]),
        ("handoff", &rows[4..9]),
        ("empty", &rows[9..]),
        ("reference", &rows[..]),
    ] {
        let last = segment.last().unwrap();
        let callbacks = segment.iter().flat_map(observations).cloned().collect();
        let combined = segment[0]
            .clone()
            .set("through", last.get("through").unwrap().clone())
            .set("observations", Json::array(callbacks));
        assert_eq!(batches.get(key), Some(&combined), "{key}");
    }
    let file = output.join("steps.json");
    assert!(!file.try_exists().unwrap());
    jsonutil::save_durable(&file, steps).unwrap();
    assert_eq!(&jsonutil::load(&file).unwrap(), steps);
    let digest = Digest::of_json(steps);
    eprintln!("RV5_STEPS_SHA256 {}", digest.hex());
    digest
}
