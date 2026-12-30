//! Read-only listing selection. Legacy configuration and local definitions
//! are separate inputs. Neither reader creates an order sink or a grant.

mod custody;
pub use custody::{CustodyMap, NativeTrade, PoolId};

use crate::core::{EconomicCore, EconomicCoreConfig};
use crate::ids::{AssetId, Product};
use crate::time::TimelineId;
use crate::{Bps, Cash, Digest, EconError, InstrumentId, Json, Mode, Price, Qty, Result, VenueId};
use std::collections::BTreeMap;

/// Require the independently retained original configuration, including any
/// legacy optional fields. Never feed it to the current listing resolver.
pub fn legacy_config(original: &Json, pinned: Digest) -> Result<EconomicCoreConfig> {
    if Digest::of_json(original) != pinned {
        return Err(EconError::Conflict {
            what: "historical configuration changed",
        });
    }
    // Compare against the original reader's encoding so unsupported fields
    // cannot silently select the default policy. Preserve both historical
    // explicit defaults that the canonical writer omits.
    let cfg = EconomicCoreConfig::from_json(original)?;
    let mut encoded = cfg.to_json();
    let descriptor = original.get("descriptor").expect("decoded");
    if let Some(fees) = descriptor.get("spot_fees") {
        if fees == &Json::object().set("basis", Json::str("QUOTE")) {
            let with_default = cfg.descriptor.to_json().set("spot_fees", fees.clone());
            encoded = encoded.set("descriptor", with_default);
        }
    }
    let limits = original.get("limits").expect("decoded");
    if limits.get("max_account_position_notional").is_some()
        && cfg.limits.max_account_position_notional.is_zero()
    {
        let with_default = encoded
            .get("limits")
            .expect("canonical")
            .clone()
            .set("max_account_position_notional", Json::str("0"));
        encoded = encoded.set("limits", with_default);
    }
    if &encoded != original {
        return Err(EconError::Conflict {
            what: "lossy historical configuration decode",
        });
    }
    EconomicCore::new(cfg.clone(), TimelineId::new("legacy-check")?)?;
    let d = &cfg.descriptor;
    if d.stream_epoch == 0 || d.stream_epoch > i64::MAX as u64 {
        return Err(EconError::InvalidInput(
            "invalid historical stream epoch".into(),
        ));
    }
    Ok(cfg)
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ListingId {
    pub venue: VenueId,
    pub product: Product,
    pub listing: InstrumentId,
}

/// Only the local cash exchange model is enabled in this reader. Other
/// products retain their own existing readers and never inherit these terms.
#[derive(Debug)]
pub struct SpotTerms {
    id: ListingId,
    native: InstrumentId,
    base: AssetId,
    quote: AssetId,
    revision: u64,
    start: i64,
    end: i64,
    available: i64,
    tick: Price,
    step: Qty,
    min: Qty,
    max: Qty,
    min_notional: Cash,
    max_notional: Cash,
    fee_bps: Bps,
    digest: Digest,
}

impl SpotTerms {
    fn decode(row: &Json) -> Result<Self> {
        row.config_fields(
            "local listing",
            &[
                "schema",
                "venue",
                "product",
                "listing",
                "native",
                "base",
                "quote",
                "settlement",
                "revision",
                "from_ns",
                "until_ns",
                "available_ns",
                "tick",
                "step",
                "min_qty",
                "max_qty",
                "min_notional",
                "max_notional",
                "model",
                "fee_rule",
                "fee_bps",
            ],
        )?;
        if row.str_field("schema")? != "myrmeon-local-listing/1"
            || row.str_field("model")? != "cash-spot/1"
            || row.str_field("fee_rule")? != "quote-bps/1"
            || Product::parse(row.str_field("product")?)? != Product::Spot
        {
            return Err(EconError::Unsupported(
                "local listing or economic rule version",
            ));
        }
        let terms = Self {
            id: ListingId {
                venue: VenueId::new(row.str_field("venue")?)?,
                product: Product::Spot,
                listing: InstrumentId::new(row.str_field("listing")?)?,
            },
            native: InstrumentId::new(row.str_field("native")?)?,
            base: AssetId::new(row.str_field("base")?)?,
            quote: AssetId::new(row.str_field("quote")?)?,
            revision: row.uint_field("revision")?,
            start: row.int_field("from_ns")?,
            end: row.int_field("until_ns")?,
            available: row.int_field("available_ns")?,
            tick: Price::parse(row.str_field("tick")?)?,
            step: Qty::parse(row.str_field("step")?)?,
            min: Qty::parse(row.str_field("min_qty")?)?,
            max: Qty::parse(row.str_field("max_qty")?)?,
            min_notional: Cash::parse(row.str_field("min_notional")?)?,
            max_notional: Cash::parse(row.str_field("max_notional")?)?,
            fee_bps: Bps::new(row.int_field("fee_bps")?)?,
            digest: Digest::of_json(row),
        };
        let t = &terms;
        if t.base == t.quote
            || row.str_field("settlement")? != t.quote.as_str()
            || t.revision == 0
            || t.start >= t.end
            || t.available >= t.end
            || !t.tick.is_positive()
            || t.step.is_zero()
            || t.min.is_zero()
            || t.min > t.max
            || t.min.raw() % t.step.raw() != 0
            || t.max.raw() % t.step.raw() != 0
            || !t.min_notional.is_positive()
            || t.min_notional > t.max_notional
        {
            return Err(EconError::InvalidInput(
                "invalid local listing terms".into(),
            ));
        }
        Ok(terms)
    }

    pub fn id(&self) -> &ListingId {
        &self.id
    }
    pub fn native(&self) -> &InstrumentId {
        &self.native
    }
    pub fn assets(&self) -> (&AssetId, &AssetId) {
        (&self.base, &self.quote)
    }
    pub fn fee_bps(&self) -> Bps {
        self.fee_bps
    }
    pub fn digest(&self) -> Digest {
        self.digest
    }

    /// A displayed level may be smaller than the minimum order after a partial fill.
    pub fn check_level(&self, price: Price, qty: Qty) -> Result<()> {
        if !price.is_positive()
            || qty.is_zero()
            || price.raw() % self.tick.raw() != 0
            || qty.raw() % self.step.raw() != 0
        {
            return Err(EconError::InvalidInput(
                "level outside listing precision".into(),
            ));
        }
        Ok(())
    }

    /// Dry-run only. The exact notional must fit both inclusive limits.
    pub fn check_order(&self, mode: Mode, price: Price, qty: Qty) -> Result<()> {
        if mode.uses_native_venue() {
            return Err(EconError::Unsupported(
                "local listing has no external route",
            ));
        }
        self.check_level(price, qty)?;
        if qty < self.min
            || qty > self.max
            || price.mul_qty_floor(qty)? < self.min_notional
            || price.mul_qty_ceil(qty)? > self.max_notional
        {
            return Err(EconError::InvalidInput(
                "order outside recorded listing terms".into(),
            ));
        }
        Ok(())
    }
}

type Alias = (VenueId, Product, InstrumentId);

/// Immutable, scoped and time-indexed. A change to tick or fees changes the
/// terms digest only. A reused ticker must resolve at the original event time.
#[derive(Debug)]
pub struct LocalListings {
    history: BTreeMap<Alias, Vec<SpotTerms>>,
    digest: Digest,
}

impl LocalListings {
    pub fn read(rows: &Json, pinned: Digest) -> Result<Self> {
        let entries = rows
            .as_array()
            .ok_or(EconError::Unsupported("listing history"))?;
        if entries.is_empty() || entries.len() > 65_536 || Digest::of_json(rows) != pinned {
            return Err(EconError::Conflict {
                what: "invalid or unpinned listing history",
            });
        }
        let mut versions = entries
            .iter()
            .map(SpotTerms::decode)
            .collect::<Result<Vec<_>>>()?;
        versions.sort_by_key(|v| v.start);
        let mut last = BTreeMap::new();
        let mut history = BTreeMap::<Alias, Vec<SpotTerms>>::new();
        for v in versions {
            let scope = (v.id.venue.clone(), v.id.product, v.native.clone());
            let aliases = history.entry(scope).or_default();
            if aliases.last().is_some_and(|prior| prior.end > v.start) {
                return Err(EconError::Conflict {
                    what: "overlapping native symbol intervals",
                });
            }
            if let Some((end, revision, base, quote)) = last.insert(
                v.id.clone(),
                (v.end, v.revision, v.base.clone(), v.quote.clone()),
            ) {
                if end != v.start || revision >= v.revision || base != v.base || quote != v.quote {
                    return Err(EconError::Conflict {
                        what: "discontinuous or redefined listing",
                    });
                }
            }
            aliases.push(v);
        }
        Ok(Self {
            history,
            digest: pinned,
        })
    }

    pub fn digest(&self) -> Digest {
        self.digest
    }

    pub fn resolve(
        &self,
        venue: &VenueId,
        product: Product,
        native: &InstrumentId,
        event_ns: i64,
        visible_ns: i64,
    ) -> Result<&SpotTerms> {
        let missing = || EconError::NotFound {
            what: "eligible historical listing",
        };
        let versions = self
            .history
            .get(&(venue.clone(), product, native.clone()))
            .ok_or_else(missing)?;
        let index = versions.partition_point(|v| v.end <= event_ns);
        versions
            .get(index)
            .filter(|v| v.start <= event_ns && event_ns <= visible_ns && v.available <= visible_ns)
            .ok_or_else(missing)
    }
}
