fn reseal_image(mut body: Json) -> Json {
    let Json::Object(fields) = &mut body else {
        panic!("recovery image fixture must be an object")
    };
    fields.remove("image_digest");
    let digest = Digest::of_json(&body);
    body.set("image_digest", Json::str(digest.hex()))
}

mod account_count_recovery {
    use super::*;

    #[test]
    fn exact_count_and_admission_survive_full_and_compact_images() {
        for raw in [0, 2, 9_007_199_254_740_993, i64::MAX] {
            let Ok(count) = usize::try_from(raw) else { continue };
            let mut f = fixture();
            f.core.config.limits.max_open_orders = count;
            if count > 0 {
                accepted_order(&mut f, 0);
                accepted_order(&mut f, 1);
            }
            f.core.drain_events();
            let full = f.core.recovery_image().unwrap();
            let compact = f.core.compact_recovery_image().unwrap();
            let proposal = make_proposal(&f, 2, Side::Buy, "100", "1");
            for image in [full, compact] {
                let parsed = Json::parse_persisted_economic_state(&image.canonical_string()).unwrap();
                let mut restored = EconomicCore::from_recovery_image(parsed).unwrap();
                assert_eq!(restored.to_state_json(), f.core.to_state_json());
                assert_eq!(restored.config().limits.max_open_orders, count);
                let receipt = restored.admit(&proposal, &f.logical, &f.mono, None).unwrap();
                if count <= 2 {
                    assert_eq!(receipt.disposition, Disposition::Rejected { code: "RISK_LIMIT".into() });
                    assert_eq!(restored.risk_view(&f.strategy).unwrap().open_orders, count);
                    assert!(receipt.order_refs.is_empty());
                } else {
                    assert_eq!(receipt.disposition, Disposition::Accepted);
                }
            }
        }
    }

    #[test]
    fn sealed_negative_counts_overflow_and_corrupt_digests_are_rejected() {
        let mut f = fixture();
        f.core.config.limits.max_open_orders = 2;
        f.core.drain_events();
        let body = f.core.state_body_json();
        let config = body.get("config").unwrap();
        let limits = config.get("limits").unwrap().clone().set("max_open_orders", Json::int(-1));
        let negative = config.clone().set("limits", limits);
        let digest = Digest::of_json(&body.clone().set("config", negative.clone()));
        for image in [f.core.recovery_image().unwrap(), f.core.compact_recovery_image().unwrap()] {
            let state = image.get("state").unwrap().clone();
            let invalid = state.clone().set("config", negative.clone()).set("digest", Json::str(digest.hex()));
            let sealed = reseal_image(image.clone().set("state", invalid));
            assert!(matches!(EconomicCore::from_recovery_image(sealed),
                Err(EconError::InvalidJson(message)) if message.contains("max_open_orders")));

            // JSON has no integer above i64::MAX. Reject at the persisted document boundary.
            let overflow = image.canonical_string().replace(
                r#""max_open_orders":2"#, r#""max_open_orders":9223372036854775808"#);
            assert!(matches!(Json::parse_persisted_economic_state(&overflow),
                Err(EconError::InvalidJson(message)) if message.contains("integer out of range")));

            let corrupt = Json::str(Digest::of(b"corrupt").hex());
            let damaged = image.clone().set("image_digest", corrupt.clone());
            assert!(matches!(EconomicCore::from_recovery_image(damaged),
                Err(EconError::Conflict { what: "economic recovery image digest mismatch" })));
            let damaged = reseal_image(image.set("state", state.set("digest", corrupt)));
            assert!(matches!(EconomicCore::from_recovery_image(damaged),
                Err(EconError::Conflict { what: "semantic state digest mismatch" })));
        }
    }
}

#[test]
fn round9_compact_recovery_image_spot_and_perp_preserve_identity_and_economics() {
    let mark = Price::parse("100").unwrap();
    for product in [Product::Spot, Product::Perpetual] {
        let mut f = fixture_for(Mode::Paper, "sim", product);
        let mut last = None;
        for slot in 0..16 {
            let side = if slot % 2 == 0 { Side::Buy } else { Side::Sell };
            let price = if side == Side::Buy { "100" } else { "101" };
            let mut proposal = make_proposal(&f, slot, side, price, "1");
            let Action::PlaceIoc {
                product: action_product,
                ..
            } = &mut proposal.actions[0]
            else {
                unreachable!()
            };
            *action_product = product;
            let receipt = f
                .core
                .admit(&proposal, &f.logical, &f.mono, Some(mark))
                .unwrap();
            assert_eq!(receipt.disposition, Disposition::Accepted);
            assert!(
                f.core.compact_recovery_image().is_err(),
                "unpublished outbox cannot be checkpointed"
            );
            let approved = &receipt.order_refs[0];
            let fact = transport_start(&f, approved, u64::from(slot) + 1);
            f.core
                .install_transport_fact(&fact, &f.logical, &f.mono)
                .unwrap();
            let report = fill_report(
                &f,
                approved,
                VenueReportKind::Filled,
                "1",
                price,
                "0.1",
                &format!("compact-{slot}"),
            );
            f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
            last = Some((proposal, fact, report));
        }
        f.core.drain_events();
        let (last_proposal, last_fact, last_report) = last.unwrap();
        let original_state = f.core.to_state_json();
        let original_origins = f.core.decision_identity_state_json();
        let original = f.core.recovery_image().unwrap();
        let compact = f.core.compact_recovery_image().unwrap();
        let old_bytes = original.canonical_bytes().len();
        let compact_bytes = compact.canonical_bytes().len();
        println!("{product:?} orders=16 image_v1_bytes={old_bytes} image_v2_bytes={compact_bytes}");
        assert!(compact_bytes < old_bytes);
        let encoded_state = compact.get("state").unwrap();
        for field in [
            "transport_seen",
            "client_index",
            "venue_index",
            "fill_index",
            "writer_sequences",
        ] {
            assert!(
                encoded_state.get(field).is_none(),
                "{field} should be exactly derivable"
            );
        }
        assert!(compact
            .get("decision_identity")
            .unwrap()
            .get("origins")
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty());
        let mut restored = EconomicCore::from_recovery_image(compact.clone()).unwrap();
        assert_eq!(restored.to_state_json(), original_state);
        assert_eq!(restored.decision_identity_state_json(), original_origins);
        assert_eq!(restored.transport_seen, f.core.transport_seen);
        assert_eq!(restored.recovery_image().unwrap(), original);
        assert_eq!(restored.compact_recovery_image().unwrap(), compact);
        assert_eq!(
            EconomicCore::from_recovery_image(original)
                .unwrap()
                .to_state_json(),
            original_state
        );
        restored
            .install_transport_fact(&last_fact, &f.logical, &f.mono)
            .unwrap();
        let mut conflicting = last_fact.clone();
        conflicting.causal_ref = Some(Digest::of(b"different writer fact"));
        assert!(matches!(
            restored.install_transport_fact(&conflicting, &f.logical, &f.mono),
            Err(EconError::DuplicateConflict { .. })
        ));
        let duplicate = restored
            .admit(&last_proposal, &f.logical, &f.mono, Some(mark))
            .unwrap();
        assert_eq!(duplicate.disposition, Disposition::Duplicate);
        restored
            .apply_report(&last_report, &f.logical, &f.mono)
            .unwrap();
        assert_eq!(restored.to_state_json(), original_state);
        assert!(restored.drain_events().is_empty());
    }
}

#[test]
fn round9_compact_recovery_image_keeps_legacy_unknowns_and_non_derivable_indexes() {
    let mut f = fixture();
    let proposal = make_proposal(&f, 0, Side::Buy, "100", "1");
    let receipt = f
        .core
        .admit(
            &proposal,
            &f.logical,
            &f.mono,
            Some(Price::parse("100").unwrap()),
        )
        .unwrap();
    let order = &receipt.order_refs[0];
    let fact = transport_start(&f, order, 1);
    f.core
        .install_transport_fact(&fact, &f.logical, &f.mono)
        .unwrap();
    f.core.drain_events();
    let mut legacy = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    legacy
        .decisions
        .get_mut(receipt.decision_key.as_str())
        .unwrap()
        .original_proposal = None;
    legacy.reconstruct_decision_origins().unwrap();
    legacy
        .client_index
        .insert("legacy-client-alias".into(), order.logical_order_id);
    legacy.writer_sequences.insert(fact.writer_id.clone(), 15);
    assert_eq!(legacy.unproven_decision_origins(), 1);
    assert!(
        legacy.recovery_image().is_err(),
        "v1 transport digest requirement remains unchanged"
    );
    let image = legacy.compact_recovery_image().unwrap();
    assert_eq!(
        image.get("transport_identity").unwrap().as_array().unwrap()[0].get("fact_digest"),
        Some(&Json::Null)
    );
    let state = image.get("state").unwrap();
    assert!(state.get("client_index").is_some());
    assert!(state.get("writer_sequences").is_some());
    let mut restored = EconomicCore::from_recovery_image(image).unwrap();
    assert_eq!(restored.to_state_json(), legacy.to_state_json());
    assert_eq!(restored.unproven_decision_origins(), 1);
    assert!(restored
        .install_transport_fact(&fact, &f.logical, &f.mono)
        .is_err());
    assert!(restored
        .decision_for_origin(&decision_origin_digest(&proposal))
        .is_none());

    // A legacy origin retained by the existing additive sidecar remains covered.
    legacy
        .merge_decision_identity_state(&f.core.decision_identity_state_json())
        .unwrap();
    let covered = legacy.compact_recovery_image().unwrap();
    let recovered = EconomicCore::from_recovery_image(covered.clone()).unwrap();
    assert_eq!(
        recovered.decision_identity_state_json(),
        f.core.decision_identity_state_json()
    );
    assert_eq!(recovered.unproven_decision_origins(), 0);
    let incomplete = covered.set(
        "decision_identity",
        Json::object()
            .set("schema", Json::str(DECISION_IDENTITY_SCHEMA))
            .set("origins", Json::array(vec![])),
    );
    assert!(EconomicCore::from_recovery_image(reseal_image(incomplete)).is_err());
}

#[test]
fn round9_compact_recovery_image_rejects_corrupt_duplicate_and_foreign_scope() {
    let mut f = fixture();
    let proposal = make_proposal(&f, 0, Side::Buy, "100", "1");
    let receipt = f
        .core
        .admit(
            &proposal,
            &f.logical,
            &f.mono,
            Some(Price::parse("100").unwrap()),
        )
        .unwrap();
    let fact = transport_start(&f, &receipt.order_refs[0], 1);
    f.core
        .install_transport_fact(&fact, &f.logical, &f.mono)
        .unwrap();
    f.core.drain_events();
    let image = f.core.compact_recovery_image().unwrap();
    let reseal_transport =
        |rows| reseal_image(image.clone().set("transport_identity", Json::array(rows)));
    let row = image.get("transport_identity").unwrap().as_array().unwrap()[0].clone();
    assert!(
        EconomicCore::from_recovery_image(reseal_transport(vec![row.clone(), row.clone()]))
            .is_err()
    );
    assert!(EconomicCore::from_recovery_image(reseal_transport(vec![])).is_err());
    assert!(EconomicCore::from_recovery_image(reseal_transport(vec![
        row.set("fact_digest", Json::str("corrupt"))
    ]))
    .is_err());
    assert!(EconomicCore::from_recovery_image(
        image
            .clone()
            .set("image_digest", Json::str(Digest::ZERO.hex()))
    )
    .is_err());

    let mut state = image.get("state").unwrap().clone();
    let Json::Object(fields) = &mut state else {
        unreachable!()
    };
    let config = fields.get_mut("config").unwrap();
    *config = config.clone().set("logical_run", Json::str("foreign-run"));
    let mut complete_state = f.core.state_body_json();
    let Json::Object(fields) = &mut complete_state else {
        unreachable!()
    };
    let config = fields.get_mut("config").unwrap();
    *config = config.clone().set("logical_run", Json::str("foreign-run"));
    let foreign = state.set("digest", Json::str(Digest::of_json(&complete_state).hex()));
    let err = EconomicCore::from_recovery_image(reseal_image(image.set("state", foreign)))
        .err()
        .expect("foreign logical run must fail despite independently sealed economic bytes");
    assert!(err.to_string().contains("identity scope mismatch"), "{err}");
}
