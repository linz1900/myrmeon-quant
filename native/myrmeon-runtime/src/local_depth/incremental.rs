//! A finite synthetic input stream. Neither role grants execution authority.
use super::*;
use myrmeon_core::time::TimelineId;

pub struct IncrementalDepth {
    binding: SourceBinding,
    role: DepthRole,
    timeline: TimelineId,
    last: Option<(NormalizedMarketEvent, i64)>,
    seen: BTreeSet<String>,
}

impl IncrementalDepth {
    pub fn new(binding: SourceBinding, role: DepthRole, timeline: TimelineId) -> Self {
        Self {
            binding,
            role,
            timeline,
            last: None,
            seen: BTreeSet::new(),
        }
    }

    /// The first absolute snapshot may start at any positive sequence, like
    /// historical tapes. Only accepted rows consume a sequence or an occurrence.
    pub fn push(
        &mut self,
        catalog: &LocalListings,
        raw: &Json,
        now: &LogicalTime,
    ) -> Result<NormalizedMarketEvent> {
        if self.seen.len() >= MAX_ROWS || now.timeline_id != self.timeline {
            return Err(EconError::InvalidInput(
                "local depth limit or timeline mismatch".into(),
            ));
        }
        let event = LocalDepth::load(
            catalog,
            self.binding.clone(),
            self.role,
            now.clone(),
            std::slice::from_ref(raw),
        )?
        .snapshot(&self.binding)?;
        let expires = event
            .occurred_at_ns
            .and_then(|t| t.checked_add(self.binding.freshness_ns));
        if expires.is_none_or(|limit| now.ticks_ns > limit) {
            return Err(EconError::InvalidInput(
                "expired or invalid local depth deadline".into(),
            ));
        }
        let current = catalog.resolve(
            &self.binding.venue,
            self.binding.product,
            &InstrumentId::new(raw.str_field("native")?)?,
            now.ticks_ns,
            now.ticks_ns,
        )?;
        if current.digest().hex() != event.rules_version {
            return Err(EconError::Conflict {
                what: "local depth revision expired",
            });
        }
        if let Some((prev, observed)) = &self.last {
            if now.ticks_ns < *observed
                || prev.source_generation != event.source_generation
                || prev.source_sequence.checked_add(1) != Some(event.source_sequence)
                || prev.occurred_at_ns > event.occurred_at_ns
                || prev.received_at_ns > event.received_at_ns
                || prev.available_at_ns > event.available_at_ns
                || prev.rules_version != event.rules_version
                || prev.provenance != event.provenance
            {
                return Err(EconError::Conflict {
                    what: "discontinuous incremental depth",
                });
            }
        }
        if !self.seen.insert(event.native_occurrence_id.clone()) {
            return Err(EconError::Conflict {
                what: "repeated depth occurrence",
            });
        }
        self.last = Some((event.clone(), now.ticks_ns));
        Ok(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use myrmeon_core::{Digest, VenueId};

    fn catalog() -> LocalListings {
        let rows = Json::parse(include_str!(
            "../../../myrmeon-core/tests/fixtures/local-listings.json"
        ))
        .unwrap();
        LocalListings::read(&rows, Digest::of_json(&rows)).unwrap()
    }

    fn at(ns: i64) -> LogicalTime {
        LogicalTime::new(TimelineId::new("local").unwrap(), ns)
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
            freshness_ns: 5,
            authorized_scope: role.scope().into(),
        }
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

    #[test]
    fn matches_batch_for_both_roles_and_checks_binding() {
        let catalog = catalog();
        for role in [DepthRole::Simulation, DepthRole::Reference] {
            let target = binding(role);
            let rows = [row(41, 10), row(42, 20)];
            let mut batch =
                LocalDepth::load(&catalog, target.clone(), role, at(22), &rows).unwrap();
            let mut reader = IncrementalDepth::new(target.clone(), role, at(0).timeline_id);
            for (raw, now) in rows.iter().zip([at(15), at(22)]) {
                assert_eq!(
                    reader.push(&catalog, raw, &now).unwrap(),
                    batch.snapshot(&target).unwrap()
                );
            }
            let mut invalid = target.clone();
            invalid.required_fields.reverse();
            for bad in [
                invalid,
                SourceBinding {
                    authorized_scope: "wrong".into(),
                    ..target
                },
            ] {
                assert!(IncrementalDepth::new(bad, role, at(0).timeline_id)
                    .push(&catalog, &rows[0], &at(12))
                    .is_err());
            }
        }
    }

    #[test]
    fn failed_pushes_preserve_the_last_accepted_boundary() {
        let catalog = catalog();
        let role = DepthRole::Simulation;
        let mut reader = IncrementalDepth::new(binding(role), role, at(0).timeline_id);
        reader.push(&catalog, &row(1, 9), &at(11)).unwrap();
        reader.push(&catalog, &row(2, 10), &at(14)).unwrap();
        for (raw, now) in [
            (
                row(3, 11),
                LogicalTime::new(TimelineId::new("other").unwrap(), 15),
            ),
            (row(3, 11), at(13)),
            (row(3, 11), at(17)),
            (row(3, 14), at(15)),
            (row(3, 11).set("occurrence", Json::str("u1")), at(15)),
            (row(3, 11).set("source_generation", Json::int(2)), at(15)),
            (row(4, 11), at(15)),
            (
                row(3, 9)
                    .set("received_at_ns", Json::int(11))
                    .set("available_at_ns", Json::int(12)),
                at(14),
            ),
            (row(3, 101), at(103)),
        ] {
            assert!(reader.push(&catalog, &raw, &now).is_err());
        }
        reader.push(&catalog, &row(3, 11), &at(15)).unwrap();
        reader.push(&catalog, &row(4, 12), &at(16)).unwrap();
    }

    #[test]
    fn revision_must_still_apply_when_observed() {
        let catalog = catalog();
        let role = DepthRole::Reference;
        let mut target = binding(role);
        target.freshness_ns = 10;
        let mut reader = IncrementalDepth::new(target, role, at(0).timeline_id);
        assert!(reader.push(&catalog, &row(7, 97), &at(103)).is_err());
        reader.push(&catalog, &row(7, 101), &at(103)).unwrap();
    }

    #[test]
    fn row_limit_applies_across_calls() {
        let catalog = catalog();
        let role = DepthRole::Reference;
        let mut reader = IncrementalDepth::new(binding(role), role, at(0).timeline_id);
        for seq in 1..=MAX_ROWS as i64 {
            reader.push(&catalog, &row(seq, 10), &at(12)).unwrap();
        }
        assert!(reader
            .push(&catalog, &row(MAX_ROWS as i64 + 1, 10), &at(12))
            .is_err());
    }
}
