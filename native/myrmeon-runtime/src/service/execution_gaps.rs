//! A single execution book can be fed by the trading venue and its mapped
//! public channel. Removing a Reader must not discharge either feed's gap.
use super::*;
use myrmeon_core::market::MarketPayload;

#[derive(Default)]
pub(super) struct ExecutionGaps {
    // The owning lane has a fixed product. Only its authorized execution book
    // sources enter this map. No allocation is needed on the normal path.
    pending: BTreeMap<InstrumentId, Vec<Gap>>,
}

struct Gap {
    venue: myrmeon_core::ids::VenueId,
    scope: String,
    provenance: String,
    generation: u64,
    sequence: u64,
    available: i64,
}

impl Gap {
    fn same_feed(&self, e: &NormalizedMarketEvent) -> bool {
        self.venue == e.binding.venue
            && self.scope == e.binding.authorized_scope
            && self.provenance == e.provenance
    }

    fn follows(&self, e: &NormalizedMarketEvent) -> bool {
        (e.source_generation, e.source_sequence) > (self.generation, self.sequence)
            && e.available_at_ns >= self.available
    }
}

impl ExecutionGaps {
    pub(super) fn record(&mut self, event: &NormalizedMarketEvent) {
        let gaps = self
            .pending
            .entry(event.binding.instrument.clone())
            .or_default();
        if let Some(old) = gaps.iter_mut().find(|g| g.same_feed(event)) {
            (old.generation, old.sequence) = (old.generation, old.sequence)
                .max((event.source_generation, event.source_sequence));
            old.available = old.available.max(event.available_at_ns);
            return;
        }
        gaps.push(Gap {
            venue: event.binding.venue.clone(),
            scope: event.binding.authorized_scope.clone(),
            provenance: event.provenance.clone(),
            generation: event.source_generation,
            sequence: event.source_sequence,
            available: event.available_at_ns,
        });
    }

    pub(super) fn blocked(&self, instrument: &InstrumentId) -> bool {
        self.pending.contains_key(instrument)
    }

    // The caller checks the authenticated source binding and cut generation.
    // Reconnection, a new alias, an empty compact cut or a complete delta alone
    // cannot establish a fresh book baseline.
    pub(super) fn resolve(&mut self, cut: &MarketCut, events: &[NormalizedMarketEvent]) -> bool {
        let Some(gaps) = self.pending.get_mut(&cut.instrument) else {
            return false;
        };
        if cut.bids.is_empty() || cut.asks.is_empty() || cut.bids[0].price >= cut.asks[0].price {
            return false;
        }
        let restores = |e: &NormalizedMarketEvent| {
            e.continuity.status == QualityStatus::Complete
                && e.binding.instrument == cut.instrument
                && e.binding.venue == cut.venue
                && matches!(&e.payload, MarketPayload::Book { is_snapshot: true, bids, asks, .. }
                    if !bids.is_empty() && !asks.is_empty())
                && e.source_generation == cut.cut_ref.source_generation
                && e.available_at_ns <= cut.cut_ref.available_at_ns
        };
        gaps.retain(|gap| {
            !events
                .iter()
                .any(|e| restores(e) && gap.same_feed(e) && gap.follows(e))
        });
        if !gaps.is_empty() {
            return false;
        }
        self.pending.remove(&cut.instrument);
        true
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use myrmeon_core::event::{ExactCutRef, Level};
    use myrmeon_core::ids::VenueId;
    use myrmeon_core::market::Continuity;
    use myrmeon_core::wire_capabilities::{BINANCE_SPOT_SCHEMA, RULES_VERSION};

    pub(in crate::service) fn sample(venue: &str) -> (MarketCut, NormalizedMarketEvent) {
        let venue = VenueId::new(venue).unwrap();
        let instrument = InstrumentId::new("ETHUSDT").unwrap();
        let logical = LogicalTime::new(TimelineId::new("book").unwrap(), 30);
        let level = |p| Level {
            price: Price::parse(p).unwrap(),
            qty: Qty::parse("1").unwrap(),
        };
        let cut = MarketCut {
            venue: venue.clone(),
            instrument: instrument.clone(),
            bids: vec![level("100")],
            asks: vec![level("101")],
            last_price: None,
            cut_ref: ExactCutRef {
                scope: ScopeId::new("spot").unwrap(),
                source_generation: 2,
                apply_sequence: 7,
                source_identity: "snapshot:7".into(),
                schedule_digest: Digest::of(b"snapshot"),
                rules_version: RULES_VERSION.into(),
                occurred_at_ns: Some(30),
                received_at_ns: 30,
                available_at_ns: 30,
                logical_time: logical.clone(),
                original_deadline_ns: 40,
            },
        };
        let binding = SourceBinding {
            alias: "book".into(),
            venue,
            product: Product::Spot,
            instrument,
            channel: ChannelKind::BookSnapshot,
            schema_version: BINANCE_SPOT_SCHEMA.into(),
            required_fields: vec!["bids".into(), "asks".into()],
            required_depth: 1,
            freshness_ns: 0,
            authorized_scope: "controlled".into(),
        };
        let event = NormalizedMarketEvent {
            kind: binding.channel,
            schema_version: binding.schema_version.clone(),
            binding,
            native_occurrence_id: "snapshot:7".into(),
            source_generation: 2,
            source_sequence: 7,
            occurred_at_ns: Some(30),
            received_at_ns: 30,
            available_at_ns: 30,
            logical_time: logical,
            provenance: "spot:wire".into(),
            rules_version: RULES_VERSION.into(),
            continuity: Continuity::complete(),
            payload: MarketPayload::Book {
                image: None,
                is_snapshot: true,
                bids: cut.bids.clone(),
                asks: cut.asks.clone(),
                update_id: Some(7),
            },
        };
        (cut, event)
    }

    #[test]
    fn direct_and_mapped_gaps_need_individual_new_snapshots() {
        let (direct, fresh) = sample("binance");
        let (mapped, alternate) = sample("binance-spot");
        let mut pending = ExecutionGaps::default();
        for source in [&fresh, &alternate] {
            let mut gap = source.clone();
            gap.source_sequence = 6;
            gap.continuity.status = QualityStatus::Gap;
            pending.record(&gap);
            gap.source_sequence = 4;
            pending.record(&gap);
        }
        let before = |p: &mut ExecutionGaps, e| {
            assert!(!p.resolve(&direct, &[e]));
            assert!(p.blocked(&direct.instrument));
            assert!(!p.blocked(&InstrumentId::new("BTCUSDT").unwrap()));
        };
        assert!(!pending.resolve(&direct, &[]));
        let mut stale = fresh.clone();
        stale.source_sequence = 5;
        before(&mut pending, stale);
        let mut old = fresh.clone();
        old.source_generation = 1;
        before(&mut pending, old);
        let mut delayed = fresh.clone();
        delayed.available_at_ns = 31;
        before(&mut pending, delayed);
        let mut changed = fresh.clone();
        changed.provenance = "other".into();
        before(&mut pending, changed);
        let mut delta = fresh.clone();
        if let MarketPayload::Book { is_snapshot, .. } = &mut delta.payload {
            *is_snapshot = false;
        }
        before(&mut pending, delta);
        assert!(!pending.resolve(&mapped, &[alternate]));
        assert!(pending.blocked(&direct.instrument));
        assert!(pending.resolve(&direct, &[fresh]));
        assert!(!pending.blocked(&direct.instrument));
    }
}
