//! Account-free synthetic cash books. Each tape is one contiguous, single-revision
//! source epoch. A new epoch or revision requires a separate explicit load.
use myrmeon_core::{
    event::{Level, MAX_CUT_DEPTH},
    ids::Product,
    listing::{LocalListings, SpotTerms},
    market::{
        AdapterCapability, ChannelKind, Continuity, HistoricalMarketAdapter, MarketDataAdapter,
        MarketPayload, NormalizedMarketEvent, SourceBinding,
    },
    time::LogicalTime,
    EconError, InstrumentId, Json, Result,
};
use std::collections::BTreeSet;

const SCHEMA: &str = "local-depth/1";
const MAX_ROWS: usize = 4096;

#[cfg(all(test, feature = "capital-controlled-fixtures", feature = "local-covered-journal"))]
mod dated_pg;
mod incremental;
pub mod market_table;
pub use incremental::IncrementalDepth;
mod inspect;
pub(crate) mod simulation;
pub use simulation::{catalog, committed, run_pinned, run_stream, run_worker_stream};
pub use simulation::run_cash_paper;
pub mod placement;
pub use inspect::inspect_reference;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepthRole {
    Reference,
    Simulation,
}

impl DepthRole {
    pub fn scope(self) -> &'static str {
        match self {
            Self::Reference => "local:reference",
            Self::Simulation => "local:simulation",
        }
    }
}

pub struct LocalDepth {
    capability: AdapterCapability,
    binding: SourceBinding,
    role: DepthRole,
    events: std::vec::IntoIter<NormalizedMarketEvent>,
}

impl LocalDepth {
    fn validate_binding(binding: &SourceBinding, role: DepthRole) -> Result<()> {
        binding.validate()?;
        if binding.product != Product::Spot
            || binding.channel != ChannelKind::BookSnapshot
            || binding.schema_version != SCHEMA
            || binding.required_fields != ["bids", "asks"]
            || binding.required_depth == 0
            || binding.freshness_ns < 0
            || binding.alias.trim() != binding.alias
            || binding.authorized_scope != role.scope()
        {
            return Err(EconError::InvalidInput(
                "invalid local depth binding or batch size".into(),
            ));
        }
        Ok(())
    }

    /// Validate the entire batch before publishing anything. The caller supplies
    /// the visibility ceiling and binding independently of the source rows.
    pub fn load(
        listings: &LocalListings,
        binding: SourceBinding,
        role: DepthRole,
        as_of: LogicalTime,
        rows: &[Json],
    ) -> Result<Self> {
        Self::validate_binding(&binding, role)?;
        if rows.is_empty() || rows.len() > MAX_ROWS {
            return Err(EconError::InvalidInput(
                "invalid local depth binding or batch size".into(),
            ));
        }
        let mut seen = BTreeSet::new();
        let mut events: Vec<NormalizedMarketEvent> = Vec::with_capacity(rows.len());
        for row in rows {
            let event = decode(listings, &binding, &as_of, row)?;
            if !seen.insert(row.str_field("occurrence")?) {
                return Err(EconError::Conflict {
                    what: "repeated depth occurrence",
                });
            }
            if let Some(prev) = events.last() {
                if event.source_generation != prev.source_generation
                    || event.source_sequence != prev.source_sequence + 1
                    || event.occurred_at_ns < prev.occurred_at_ns
                    || event.received_at_ns < prev.received_at_ns
                    || event.available_at_ns < prev.available_at_ns
                    || event.rules_version != prev.rules_version
                {
                    return Err(EconError::Conflict {
                        what: "discontinuous local depth tape",
                    });
                }
            }
            events.push(event);
        }
        Ok(Self {
            capability: AdapterCapability {
                venue: binding.venue.clone(),
                product: binding.product,
                channels: vec![binding.channel],
                max_depth: MAX_CUT_DEPTH as u32,
                supports_history: true,
                schema_version: SCHEMA.into(),
            },
            binding,
            role,
            events: events.into_iter(),
        })
    }

    /// Eligibility for a local depth input only. Confers no order authority.
    pub fn simulation_binding(&self) -> Result<&SourceBinding> {
        match self.role {
            DepthRole::Simulation => Ok(&self.binding),
            DepthRole::Reference => Err(EconError::Unsupported("reference-only depth")),
        }
    }
}

fn levels(row: &Json, side: &str, terms: &SpotTerms, minimum: u32) -> Result<Vec<Level>> {
    row.config_array(side)?
        .filter(|values| (minimum as usize..=MAX_CUT_DEPTH).contains(&values.len()))
        .ok_or_else(|| EconError::InvalidInput(format!("invalid depth for {side}")))?
        .iter()
        .map(|value| {
            value.config_fields("depth level", &["price", "qty"])?;
            let level = Level::from_json(value)?;
            terms.check_level(level.price, level.qty)?;
            Ok(level)
        })
        .collect()
}

fn decode(
    listings: &LocalListings,
    binding: &SourceBinding,
    as_of: &LogicalTime,
    row: &Json,
) -> Result<NormalizedMarketEvent> {
    row.config_fields(
        "local depth",
        &[
            "schema",
            "venue",
            "product",
            "native",
            "alias",
            "occurrence",
            "source_generation",
            "source_sequence",
            "occurred_at_ns",
            "received_at_ns",
            "available_at_ns",
            "bids",
            "asks",
        ],
    )?;
    let occurred = row.int_field("occurred_at_ns")?;
    let received = row.int_field("received_at_ns")?;
    let available = row.int_field("available_at_ns")?;
    let generation = row.uint_field::<u64>("source_generation")?;
    let sequence = row.uint_field::<u64>("source_sequence")?;
    let occurrence = row.str_field("occurrence")?;
    if row.str_field("schema")? != SCHEMA
        || row.str_field("venue")? != binding.venue.as_str()
        || row.str_field("product")? != binding.product.as_str()
        || row.str_field("alias")? != binding.alias
        || generation == 0
        || sequence == 0
        || occurrence.len() > 128
        || occurrence.trim().is_empty()
        || occurrence.trim() != occurrence
        || occurred < 0
        || occurred > received
        || received > available
        || available > as_of.ticks_ns
    {
        return Err(EconError::InvalidInput(
            "invalid local depth source or clock".into(),
        ));
    }
    let native = InstrumentId::new(row.str_field("native")?)?;
    let resolve = |at| listings.resolve(&binding.venue, binding.product, &native, at, available);
    let terms = resolve(occurred)?;
    if terms.id().listing != binding.instrument || resolve(available)?.digest() != terms.digest() {
        return Err(EconError::Conflict {
            what: "depth target or revision mismatch",
        });
    }
    let payload = MarketPayload::Book {
        image: None,
        is_snapshot: true,
        bids: levels(row, "bids", terms, binding.required_depth)?,
        asks: levels(row, "asks", terms, binding.required_depth)?,
        update_id: Some(sequence),
    };
    if payload.absolute_book().is_none() {
        return Err(EconError::InvalidInput(
            "invalid absolute depth ordering or spread".into(),
        ));
    }
    let event = NormalizedMarketEvent {
        binding: binding.clone(),
        kind: binding.channel,
        schema_version: SCHEMA.into(),
        native_occurrence_id: occurrence.into(),
        source_generation: generation,
        source_sequence: sequence,
        occurred_at_ns: Some(occurred),
        received_at_ns: received,
        available_at_ns: available,
        logical_time: LogicalTime::new(as_of.timeline_id.clone(), available),
        provenance: format!(
            "synthetic/{SCHEMA}/{}/{}",
            listings.digest().hex(),
            native.as_str()
        ),
        rules_version: terms.digest().hex(),
        continuity: Continuity::complete(),
        payload,
    };
    event.validate()?;
    Ok(event)
}

impl MarketDataAdapter for LocalDepth {
    fn capability(&self) -> &AdapterCapability {
        &self.capability
    }
    fn discover(&self) -> Vec<SourceBinding> {
        vec![self.binding.clone()]
    }
    // Each occurrence is already an absolute snapshot. Consume it exactly once.
    fn snapshot(&mut self, binding: &SourceBinding) -> Result<NormalizedMarketEvent> {
        if binding != &self.binding {
            return Err(EconError::Conflict {
                what: "local depth binding mismatch",
            });
        }
        self.events.next().ok_or(EconError::NotFound {
            what: "local depth snapshot",
        })
    }
    fn next_event(&mut self) -> Result<Option<NormalizedMarketEvent>> {
        Ok(self.events.next())
    }
}

impl HistoricalMarketAdapter for LocalDepth {
    fn capability(&self) -> &AdapterCapability {
        &self.capability
    }
    fn bindings(&self) -> Vec<SourceBinding> {
        self.discover()
    }
    fn next_event(&mut self) -> Result<Option<NormalizedMarketEvent>> {
        MarketDataAdapter::next_event(self)
    }
}

#[cfg(test)]
mod tests;
