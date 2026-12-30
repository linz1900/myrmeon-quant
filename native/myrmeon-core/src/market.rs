//! Unified market data interface (supplement MC/1, MC-01).
//!
//! A `MarketDataAdapter` (venue/product specific) normalizes real wire data into
//! `NormalizedMarketEvent` values. The typed payload keeps product-specific fields
//! explicit instead of a padded "all fields" struct. Strategy-specific calculations are
//! never performed here; the Reader only publishes market facts and exact cuts.

use crate::error::{EconError, Result};
use crate::event::{Level, MarketCut};
use std::sync::Arc;
use crate::fixed::{Cash, Price, Qty};
use crate::ids::{Digest, InstrumentId, Mode, Product, Side, VenueId};
use crate::json::Json;
use crate::time::LogicalTime;
pub mod custom;

/// Market channel kinds a source binding can declare.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChannelKind {
    BookSnapshot,
    BookDelta,
    Trade,
    IndividualTrade,
    Quote,
    PerpMark,
    PerpIndex,
    PerpFunding,
    PerpOpenInterest,
    Observation,
    Custom,
}

impl ChannelKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ChannelKind::BookSnapshot => "BOOK_SNAPSHOT",
            ChannelKind::BookDelta => "BOOK_DELTA",
            ChannelKind::Trade => "TRADE",
            ChannelKind::IndividualTrade => "INDIVIDUAL_TRADE",
            ChannelKind::Quote => "QUOTE",
            ChannelKind::PerpMark => "PERP_MARK",
            ChannelKind::PerpIndex => "PERP_INDEX",
            ChannelKind::PerpFunding => "PERP_FUNDING",
            ChannelKind::PerpOpenInterest => "PERP_OPEN_INTEREST",
            ChannelKind::Observation => "OBSERVATION",
            ChannelKind::Custom => "CUSTOM",
        }
    }

    pub fn parse(text: &str) -> Result<ChannelKind> {
        Ok(match text {
            "BOOK_SNAPSHOT" => ChannelKind::BookSnapshot,
            "BOOK_DELTA" => ChannelKind::BookDelta,
            "TRADE" => ChannelKind::Trade,
            "INDIVIDUAL_TRADE" => ChannelKind::IndividualTrade,
            "QUOTE" => ChannelKind::Quote,
            "PERP_MARK" => ChannelKind::PerpMark,
            "PERP_INDEX" => ChannelKind::PerpIndex,
            "PERP_FUNDING" => ChannelKind::PerpFunding,
            "PERP_OPEN_INTEREST" => ChannelKind::PerpOpenInterest,
            "OBSERVATION" => ChannelKind::Observation,
            "CUSTOM" => ChannelKind::Custom,
            other => return Err(EconError::InvalidInput(format!("unknown market channel {other}"))),
        })
    }

    /// Whether the channel is a market-data-only product-specific channel.
    pub fn is_product_specific(self) -> bool {
        matches!(
            self,
            ChannelKind::PerpMark
                | ChannelKind::PerpIndex
                | ChannelKind::PerpFunding
                | ChannelKind::PerpOpenInterest
        )
    }
}

/// Data authorization is separate from execution authorization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceBinding {
    pub alias: String,
    pub venue: VenueId,
    pub product: Product,
    pub instrument: InstrumentId,
    pub channel: ChannelKind,
    pub schema_version: String,
    pub required_fields: Vec<String>,
    pub required_depth: u32,
    /// Maximum age (logical ns) of a value usable by a component; 0 = must be current cut.
    pub freshness_ns: i64,
    /// Approved data scope identifier (never an execution permission).
    pub authorized_scope: String,
}

impl SourceBinding {
    /// Match a Reader event to a declared source. Field, depth and freshness
    /// requirements belong to the consumer and are checked separately.
    pub fn matches_event_identity(&self, event: &NormalizedMarketEvent) -> bool {
        self.alias == event.binding.alias
            && self.venue == event.binding.venue
            && self.product == event.binding.product
            && self.instrument == event.binding.instrument
            && self.authorized_scope == event.binding.authorized_scope
            && self.channel == event.kind
            && self.channel == event.binding.channel
            && self.schema_version == event.schema_version
            && self.schema_version == event.binding.schema_version
    }

    pub fn validate(&self) -> Result<()> {
        if self.channel == ChannelKind::Custom {
            custom::check_binding(self)?;
        } else if self.venue.as_str() == "custom" {
            return Err(EconError::Unsupported("custom sources are read-only observations"));
        }
        if self.alias.is_empty() || self.alias.len() > 64 {
            return Err(EconError::InvalidInput("invalid source alias".into()));
        }
        if self.schema_version.is_empty() {
            return Err(EconError::InvalidInput("missing source schema version".into()));
        }
        if self.authorized_scope.is_empty() {
            return Err(EconError::InvalidInput("missing data authorization scope".into()));
        }
        if self.required_depth > crate::event::MAX_CUT_DEPTH as u32 {
            return Err(EconError::InvalidInput(
                "required depth exceeds the bounded compact publication".into(),
            ));
        }
        Ok(())
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-source-binding/1"))
            .set("alias", Json::str(self.alias.clone()))
            .set("venue", Json::str(self.venue.as_str()))
            .set("product", Json::str(self.product.as_str()))
            .set("instrument", Json::str(self.instrument.as_str()))
            .set("channel", Json::str(self.channel.as_str()))
            .set("schema_version", Json::str(self.schema_version.clone()))
            .set(
                "required_fields",
                Json::array(
                    self.required_fields
                        .iter()
                        .map(|f| Json::str(f.clone()))
                        .collect(),
                ),
            )
            .set("required_depth", Json::int(self.required_depth as i64))
            .set("freshness_ns", Json::int(self.freshness_ns))
            .set("authorized_scope", Json::str(self.authorized_scope.clone()))
    }

    pub fn from_json(value: &Json) -> Result<SourceBinding> {
        Ok(SourceBinding {
            alias: value.str_field("alias")?.to_string(),
            venue: VenueId::new(value.str_field("venue")?)?,
            product: Product::parse(value.str_field("product")?)?,
            instrument: InstrumentId::new(value.str_field("instrument")?)?,
            channel: ChannelKind::parse(value.str_field("channel")?)?,
            schema_version: value.str_field("schema_version")?.to_string(),
            required_fields: value.config_array("required_fields")?
                .map(|items| {
                    items
                        .iter()
                        .map(|item| {
                            item.as_str()
                                .map(|s| s.to_string())
                                .ok_or_else(|| {
                                    EconError::InvalidJson("required field not a string".into())
                                })
                        })
                        .collect::<Result<Vec<_>>>()
                })
                .unwrap_or_else(|| Ok(Vec::new()))?,
            required_depth: value.uint_field("required_depth")?,
            freshness_ns: value.int_field("freshness_ns")?,
            authorized_scope: value.str_field("authorized_scope")?.to_string(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualityStatus {
    Complete,
    Partial,
    Gap,
}

impl QualityStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            QualityStatus::Complete => "COMPLETE",
            QualityStatus::Partial => "PARTIAL",
            QualityStatus::Gap => "GAP",
        }
    }

    pub fn parse(text: &str) -> Result<QualityStatus> {
        Ok(match text {
            "COMPLETE" => QualityStatus::Complete,
            "PARTIAL" => QualityStatus::Partial,
            "GAP" => QualityStatus::Gap,
            other => return Err(EconError::InvalidInput(format!("unknown quality status {other}"))),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Continuity {
    pub status: QualityStatus,
    pub reason: String,
}

impl Continuity {
    pub fn complete() -> Continuity {
        Continuity {
            status: QualityStatus::Complete,
            reason: String::new(),
        }
    }
}

/// Typed payload. Product-specific channels have their own variants; no padded fake
/// unified struct is used and unavailable fields are simply absent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarketPayload {
    Custom(Arc<custom::Fields>),
    Book {
        /// Compact immutable view produced by applying this occurrence at the source.
        /// Only calculation and its private checkpoint use this sidecar. The wire
        /// payload and its authenticated digest always retain the original edits.
        image: Option<Arc<MarketCut>>,
        is_snapshot: bool,
        bids: Vec<Level>,
        asks: Vec<Level>,
        update_id: Option<u64>,
    },
    Trade {
        price: Price,
        qty: Qty,
        side: Option<Side>,
    },
    AggregateTrade {
        price: Price,
        qty: Qty,
        side: Option<Side>,
        first_trade_id: Option<i64>,
        last_trade_id: Option<i64>,
    },
    IndividualTrade {
        price: Price,
        qty: Qty,
        side: Option<Side>,
    },
    Quote {
        bid: Option<Price>,
        ask: Option<Price>,
    },
    PerpMark {
        price: Price,
    },
    PerpIndex {
        price: Price,
    },
    PerpFunding {
        rate: Cash,
        next_funding_ns: Option<i64>,
    },
    PerpOpenInterest {
        qty: Qty,
    },
    Observation {
        close: Price,
        volume: Option<Qty>,
    },
    Empty,
}

impl MarketPayload {
    pub fn trade_values(&self) -> Option<(Price, Qty, Option<Side>)> {
        match *self {
            Self::Trade { price, qty, side } | Self::AggregateTrade { price, qty, side, .. }
            | Self::IndividualTrade { price, qty, side } => Some((price, qty, side)),
            _ => None,
        }
    }

    pub fn absolute_book(&self) -> Option<(&[Level], &[Level])> {
        match self {
            Self::Book { image: Some(cut), .. } => Some((&cut.bids, &cut.asks)),
            Self::Book { is_snapshot: true, bids, asks, .. }
                if MarketCut::validate_levels(bids, asks).is_ok() => Some((bids, asks)),
            _ => None,
        }
    }

    pub fn to_json(&self) -> Json {
        match self {
            MarketPayload::Book {
                is_snapshot,
                bids,
                asks,
                update_id,
                ..
            } => Json::object()
                .set("kind", Json::str("BOOK"))
                .set("is_snapshot", Json::Bool(*is_snapshot))
                .set("bids", Json::array(bids.iter().map(|l| l.to_json()).collect()))
                .set("asks", Json::array(asks.iter().map(|l| l.to_json()).collect()))
                .set(
                    "update_id",
                    match update_id {
                        Some(v) => Json::int(*v as i64),
                        None => Json::Null,
                    },
                ),
            MarketPayload::Trade { price, qty, side }
            | MarketPayload::IndividualTrade { price, qty, side }
            | MarketPayload::AggregateTrade { price, qty, side, .. } => {
                let mut json = Json::object()
                    .set("price", Json::str(price.to_canonical()))
                    .set("qty", Json::str(qty.to_canonical()))
                    .set("side", side.map(|s| Json::str(s.as_str())).unwrap_or(Json::Null));
                if let MarketPayload::AggregateTrade { first_trade_id, last_trade_id, .. } = self {
                    if let Some(id) = first_trade_id {
                        json = json.set("first_trade_id", Json::int(*id));
                    }
                    if let Some(id) = last_trade_id {
                        json = json.set("last_trade_id", Json::int(*id));
                    }
                    json.set("kind", Json::str("AGG_TRADE"))
                } else {
                    json.set("kind", Json::str(self.channel().as_str()))
                }
            }
            MarketPayload::Quote { bid, ask } => Json::object()
                .set("kind", Json::str("QUOTE"))
                .set(
                    "bid",
                    match bid {
                        Some(p) => Json::str(p.to_canonical()),
                        None => Json::Null,
                    },
                )
                .set(
                    "ask",
                    match ask {
                        Some(p) => Json::str(p.to_canonical()),
                        None => Json::Null,
                    },
                ),
            MarketPayload::PerpMark { price } => Json::object()
                .set("kind", Json::str("PERP_MARK"))
                .set("price", Json::str(price.to_canonical())),
            MarketPayload::PerpIndex { price } => Json::object()
                .set("kind", Json::str("PERP_INDEX"))
                .set("price", Json::str(price.to_canonical())),
            MarketPayload::PerpFunding {
                rate,
                next_funding_ns,
            } => Json::object()
                .set("kind", Json::str("PERP_FUNDING"))
                .set("rate", Json::str(rate.to_canonical()))
                .set(
                    "next_funding_ns",
                    match next_funding_ns {
                        Some(v) => Json::int(*v),
                        None => Json::Null,
                    },
                ),
            MarketPayload::PerpOpenInterest { qty } => Json::object()
                .set("kind", Json::str("PERP_OPEN_INTEREST"))
                .set("qty", Json::str(qty.to_canonical())),
            MarketPayload::Observation { close, volume } => Json::object()
                .set("kind", Json::str("OBSERVATION"))
                .set("close", Json::str(close.to_canonical()))
                .set(
                    "volume",
                    match volume {
                        Some(v) => Json::str(v.to_canonical()),
                        None => Json::Null,
                    },
                ),
            MarketPayload::Empty => Json::object().set("kind", Json::str("EMPTY")),
            MarketPayload::Custom(fields) => Json::object().set("kind", Json::str("CUSTOM")).set("fields",fields.json().clone()),
        }
    }

    pub fn from_json(value: &Json) -> Result<MarketPayload> {
        let levels = |key: &str| -> Result<Vec<Level>> {
            value
                .get(key)
                .and_then(Json::as_array)
                .ok_or_else(|| EconError::InvalidJson(format!("book {key} must be an array")))?
                .iter().map(Level::from_json).collect()
        };
        Ok(match value.str_field("kind")? {
            "BOOK" => MarketPayload::Book {
                image: None,
                is_snapshot: value.bool_field("is_snapshot")?,
                bids: levels("bids")?,
                asks: levels("asks")?,
                update_id: value.get("update_id").and_then(Json::as_i64).map(|v| v as u64),
            },
            kind @ ("TRADE" | "INDIVIDUAL_TRADE" | "AGG_TRADE") => {
                let price = Price::parse(value.str_field("price")?)?;
                let qty = Qty::parse(value.str_field("qty")?)?;
                let side = match value.get("side") {
                    Some(Json::Str(text)) => Some(Side::parse(text)?),
                    _ => None,
                };
                match kind {
                    "AGG_TRADE" => MarketPayload::AggregateTrade {
                        price, qty, side,
                        first_trade_id: value.get("first_trade_id").map(|_| value.int_field("first_trade_id")).transpose()?,
                        last_trade_id: value.get("last_trade_id").map(|_| value.int_field("last_trade_id")).transpose()?,
                    },
                    "INDIVIDUAL_TRADE" => MarketPayload::IndividualTrade { price, qty, side },
                    // Old normalized rows carried no native trade type. Keep their bytes and digest.
                    _ => MarketPayload::Trade { price, qty, side },
                }
            }
            "QUOTE" => MarketPayload::Quote {
                bid: match value.get("bid") {
                    Some(Json::Str(text)) => Some(Price::parse(text)?),
                    _ => None,
                },
                ask: match value.get("ask") {
                    Some(Json::Str(text)) => Some(Price::parse(text)?),
                    _ => None,
                },
            },
            "PERP_MARK" => MarketPayload::PerpMark {
                price: Price::parse(value.str_field("price")?)?,
            },
            "PERP_INDEX" => MarketPayload::PerpIndex {
                price: Price::parse(value.str_field("price")?)?,
            },
            "PERP_FUNDING" => MarketPayload::PerpFunding {
                rate: Cash::parse(value.str_field("rate")?)?,
                next_funding_ns: value.get("next_funding_ns").and_then(Json::as_i64),
            },
            "PERP_OPEN_INTEREST" => MarketPayload::PerpOpenInterest {
                qty: Qty::parse(value.str_field("qty")?)?,
            },
            "OBSERVATION" => MarketPayload::Observation {
                close: Price::parse(value.str_field("close")?)?,
                volume: match value.get("volume") {
                    Some(Json::Str(text)) => Some(Qty::parse(text)?),
                    _ => None,
                },
            },
            "EMPTY" => MarketPayload::Empty,
            "CUSTOM" => MarketPayload::Custom(Arc::new(custom::Fields::parse(value.get("fields")
                .ok_or_else(||EconError::InvalidInput("missing custom fields".into()))?)?)),
            other => return Err(EconError::InvalidInput(format!("unknown payload kind {other}"))),
        })
    }

    /// Channel this payload belongs to; a binding that declares another channel is invalid.
    pub fn channel(&self) -> ChannelKind {
        match self {
            MarketPayload::Book { is_snapshot, .. } => {
                if *is_snapshot {
                    ChannelKind::BookSnapshot
                } else {
                    ChannelKind::BookDelta
                }
            }
            MarketPayload::Trade { .. } | MarketPayload::AggregateTrade { .. } => ChannelKind::Trade,
            MarketPayload::IndividualTrade { .. } => ChannelKind::IndividualTrade,
            MarketPayload::Quote { .. } => ChannelKind::Quote,
            MarketPayload::PerpMark { .. } => ChannelKind::PerpMark,
            MarketPayload::PerpIndex { .. } => ChannelKind::PerpIndex,
            MarketPayload::PerpFunding { .. } => ChannelKind::PerpFunding,
            MarketPayload::PerpOpenInterest { .. } => ChannelKind::PerpOpenInterest,
            MarketPayload::Observation { .. } => ChannelKind::Observation,
            MarketPayload::Empty => ChannelKind::Observation,
            MarketPayload::Custom(_) => ChannelKind::Custom,
        }
    }
}

/// One immutable normalized market event. Identity includes the authorized source
/// binding and a native occurrence id whose stability is guaranteed by the adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedMarketEvent {
    pub binding: SourceBinding,
    pub kind: ChannelKind,
    pub schema_version: String,
    pub native_occurrence_id: String,
    pub source_sequence: u64,
    pub source_generation: u64,
    pub occurred_at_ns: Option<i64>,
    pub received_at_ns: i64,
    pub available_at_ns: i64,
    pub logical_time: LogicalTime,
    pub provenance: String,
    pub rules_version: String,
    pub continuity: Continuity,
    pub payload: MarketPayload,
}

impl NormalizedMarketEvent {
    /// Binance's typed trades carry aggressor side from isBuyerMaker. Generic
    /// TRADE rows (including Polymarket's source-reported OrderSide) do not
    /// establish the same role.
    pub fn aggressor_side(&self) -> Option<Side> {
        match (&self.payload, self.binding.venue.as_str()) {
            (MarketPayload::AggregateTrade { side, .. } | MarketPayload::IndividualTrade { side, .. },
                "binance-spot" | "binance-usdm" | "binance-perp") => *side,
            _ => None,
        }
    }

    /// The caller supplies a cut from the same producer's application of this specific
    /// event, never a retained execution book. Replay and Reader number cuts differently.
    pub fn attach_book_image(&mut self, cut: &MarketCut) -> bool {
        let MarketPayload::Book { image, .. } = &mut self.payload else { return false };
        let identity = &cut.cut_ref;
        *image = None;
        if self.continuity.status == QualityStatus::Gap
            || self.binding.venue != cut.venue || self.binding.instrument != cut.instrument
            || self.native_occurrence_id != identity.source_identity
            || self.source_generation != identity.source_generation
            || self.rules_version != identity.rules_version || self.logical_time != identity.logical_time
            || self.occurred_at_ns != identity.occurred_at_ns
            || self.received_at_ns != identity.received_at_ns || self.available_at_ns != identity.available_at_ns
        {
            return false;
        }
        *image = Some(Arc::new(cut.clone()));
        true
    }

    pub(crate) fn checkpoint_json(&self) -> Json {
        let raw = self.to_json();
        match &self.payload {
            MarketPayload::Book { image: Some(cut), .. } => raw.set("calculation_book", cut.to_json()),
            _ => raw,
        }
    }

    pub(crate) fn from_checkpoint(value: &Json) -> Result<Self> {
        let mut event = Self::from_json(value)?;
        if let Some(image) = value.get("calculation_book") {
            let cut = MarketCut::from_json(image)?;
            cut.validate()?;
            if !event.attach_book_image(&cut) {
                return Err(EconError::InvalidInput("checkpoint book does not belong to the source occurrence".into()));
            }
        }
        Ok(event)
    }

    /// Native economic occurrence, independent of delivery alias, sequence and connection epoch.
    pub fn logical_occurrence(&self) -> String {
        Json::array(vec![
            Json::str(self.binding.venue.as_str()),
            Json::str(self.binding.product.as_str()),
            Json::str(self.binding.instrument.as_str()),
            Json::str(self.kind.as_str()),
            Json::str(&self.native_occurrence_id),
        ])
        .canonical_string()
    }

    pub fn validate(&self) -> Result<()> {
        self.binding.validate()?;
        if self.binding.channel == ChannelKind::Custom || self.kind == ChannelKind::Custom {
            if self.kind != ChannelKind::Custom || self.binding.channel != self.kind
                || self.schema_version != self.binding.schema_version
                || self.source_generation == 0 || self.source_sequence == 0
                || self.source_generation > i64::MAX as u64 || self.source_sequence > i64::MAX as u64
                || self.received_at_ns < 0 || self.received_at_ns > self.available_at_ns
                || self.occurred_at_ns.is_some_and(|v|v < 0)
                || !matches!(&self.payload, MarketPayload::Custom(f) if f.matches(&self.binding)) {
                return Err(EconError::InvalidInput("custom event does not match binding or clock".into()));
            }
        }
        if self.kind != self.payload.channel()
            && !(self.kind == ChannelKind::BookSnapshot
                && matches!(self.payload, MarketPayload::Book { .. }))
            && !(self.kind == ChannelKind::BookDelta
                && matches!(self.payload, MarketPayload::Book { .. }))
        {
            return Err(EconError::InvalidInput(format!(
                "payload channel {} does not match binding channel {}",
                self.payload.channel().as_str(),
                self.kind.as_str()
            )));
        }
        if self.native_occurrence_id.is_empty() {
            return Err(EconError::InvalidInput("missing native occurrence id".into()));
        }
        if self.occurred_at_ns.is_some_and(|t| self.available_at_ns < t) {
            return Err(EconError::InvalidInput(
                "availability precedes occurrence".into(),
            ));
        }
        if self.occurred_at_ns.is_some_and(|t| self.received_at_ns < t) {
            return Err(EconError::InvalidInput("receipt precedes occurrence".into()));
        }
        Ok(())
    }

    pub fn canonical(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-normalized-market-event/1"))
            .set("binding", self.binding.to_json())
            .set("channel", Json::str(self.kind.as_str()))
            .set("schema_version", Json::str(self.schema_version.clone()))
            .set("occurrence", Json::str(self.native_occurrence_id.clone()))
            .set("source_sequence", Json::int(self.source_sequence as i64))
            .set("source_generation", Json::int(self.source_generation as i64))
            .set("occurred_at_ns", self.occurred_at_ns.map(Json::int).unwrap_or(Json::Null))
            .set("received_at_ns", Json::int(self.received_at_ns))
            .set("available_at_ns", Json::int(self.available_at_ns))
            .set("provenance", Json::str(self.provenance.clone()))
            .set("rules_version", Json::str(self.rules_version.clone()))
            .set("continuity", Json::str(self.continuity.status.as_str()))
            .set("continuity_reason", Json::str(self.continuity.reason.clone()))
            .set("payload", self.payload.to_json())
    }

    pub fn digest(&self) -> Digest {
        Digest::of_json(&self.canonical())
    }

    pub fn to_json(&self) -> Json {
        self.canonical()
            .set("logical_time", {
                Json::object()
                    .set("timeline", Json::str(self.logical_time.timeline_id.as_str()))
                    .set("ticks_ns", Json::int(self.logical_time.ticks_ns))
            })
            .set("digest", Json::str(self.digest().hex()))
    }

    pub fn from_json(value: &Json) -> Result<NormalizedMarketEvent> {
        let lt = value
            .get("logical_time")
            .ok_or_else(|| EconError::InvalidJson("missing logical_time".into()))?;
        let event = NormalizedMarketEvent {
            binding: SourceBinding::from_json(
                value
                    .get("binding")
                    .ok_or_else(|| EconError::InvalidJson("missing binding".into()))?,
            )?,
            kind: ChannelKind::parse(value.str_field("channel")?)?,
            schema_version: value.str_field("schema_version")?.to_string(),
            native_occurrence_id: value.str_field("occurrence")?.to_string(),
            source_sequence: value.uint_field("source_sequence")?,
            source_generation: value.uint_field("source_generation")?,
            occurred_at_ns: match value.get("occurred_at_ns") {
                Some(Json::Null) => None,
                _ => Some(value.int_field("occurred_at_ns")?),
            },
            received_at_ns: value.int_field("received_at_ns")?,
            available_at_ns: value.int_field("available_at_ns")?,
            logical_time: LogicalTime::new(
                crate::time::TimelineId::new(lt.str_field("timeline")?)?,
                lt.int_field("ticks_ns")?,
            ),
            provenance: value.str_field("provenance")?.to_string(),
            rules_version: value.str_field("rules_version")?.to_string(),
            continuity: Continuity {
                status: QualityStatus::parse(value.str_field("continuity")?)?,
                reason: value.str_field("continuity_reason").unwrap_or("").to_string(),
            },
            payload: MarketPayload::from_json(
                value
                    .get("payload")
                    .ok_or_else(|| EconError::InvalidJson("missing payload".into()))?,
            )?,
        };
        if event.kind == ChannelKind::Custom || event.binding.channel == ChannelKind::Custom
            || matches!(event.payload, MarketPayload::Custom(_)) {
            event.validate()?;
            if value.str_field("digest")? != event.digest().hex() {
                return Err(EconError::InvalidInput("custom event digest mismatch".into()));
            }
        }
        Ok(event)
    }
}

/// Adapter capabilities are declared, not inferred from the product label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterCapability {
    pub venue: VenueId,
    pub product: Product,
    pub channels: Vec<ChannelKind>,
    pub max_depth: u32,
    pub supports_history: bool,
    pub schema_version: String,
}

impl AdapterCapability {
    pub fn supports(&self, channel: ChannelKind, depth: u32) -> bool {
        self.channels.contains(&channel) && depth <= self.max_depth
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("venue", Json::str(self.venue.as_str()))
            .set("product", Json::str(self.product.as_str()))
            .set(
                "channels",
                Json::array(
                    self.channels
                        .iter()
                        .map(|c| Json::str(c.as_str()))
                        .collect(),
                ),
            )
            .set("max_depth", Json::int(self.max_depth as i64))
            .set("supports_history", Json::Bool(self.supports_history))
            .set("schema_version", Json::str(self.schema_version.clone()))
    }
}

/// Market data adapter boundary (venue/product specific). Implementations own wire
/// decoding, snapshots/bridges, reconnect and source sequencing; they never trade.
pub trait MarketDataAdapter: Send {
    fn capability(&self) -> &AdapterCapability;
    fn discover(&self) -> Vec<SourceBinding>;
    fn snapshot(&mut self, binding: &SourceBinding) -> Result<NormalizedMarketEvent>;
    fn next_event(&mut self) -> Result<Option<NormalizedMarketEvent>>;
}

/// Historical adapter boundary used by the backtest/replay driver.
pub trait HistoricalMarketAdapter: Send {
    fn capability(&self) -> &AdapterCapability;
    fn bindings(&self) -> Vec<SourceBinding>;
    fn next_event(&mut self) -> Result<Option<NormalizedMarketEvent>>;
}

/// Mode marker for data authorization (execution mode stays in the run namespace).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataScope {
    pub mode: Mode,
    pub scope: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::TimelineId;

    fn binding() -> SourceBinding {
        SourceBinding {
            alias: "spot-book".into(),
            venue: VenueId::new("binance-spot").unwrap(),
            product: Product::Spot,
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            channel: ChannelKind::BookSnapshot,
            schema_version: "binance-spot-book/1".into(),
            required_fields: vec!["bids".into(), "asks".into()],
            required_depth: 5,
            freshness_ns: 1_000_000,
            authorized_scope: "data:spot:read".into(),
        }
    }

    fn event(payload: MarketPayload) -> NormalizedMarketEvent {
        NormalizedMarketEvent {
            binding: binding(),
            kind: payload.channel(),
            schema_version: "binance-spot-book/1".into(),
            native_occurrence_id: "u-1".into(),
            source_sequence: 1,
            source_generation: 1,
            occurred_at_ns: Some(10),
            received_at_ns: 12,
            available_at_ns: 12,
            logical_time: LogicalTime::new(TimelineId::new("tl").unwrap(), 12),
            provenance: "fixture".into(),
            rules_version: "rules/1".into(),
            continuity: Continuity::complete(),
            payload,
        }
    }

    #[test]
    fn event_roundtrip_and_digest() {
        let ev = event(MarketPayload::Book {
            image: None,
            is_snapshot: true,
            bids: vec![Level {
                price: Price::parse("100").unwrap(),
                qty: Qty::parse("1").unwrap(),
            }],
            asks: vec![Level {
                price: Price::parse("101").unwrap(),
                qty: Qty::parse("2").unwrap(),
            }],
            update_id: Some(7),
        });
        ev.validate().unwrap();
        let decoded = NormalizedMarketEvent::from_json(&ev.to_json()).unwrap();
        assert_eq!(decoded.digest(), ev.digest());
        assert_eq!(decoded.payload, ev.payload);
    }

    #[test]
    fn product_specific_payload_is_typed() {
        let ev = event(MarketPayload::PerpFunding {
            rate: Cash::parse("0.0001").unwrap(),
            next_funding_ns: Some(1000),
        });
        ev.validate().unwrap();
        assert_eq!(ev.kind, ChannelKind::PerpFunding);
        let decoded = NormalizedMarketEvent::from_json(&ev.to_json()).unwrap();
        assert_eq!(decoded.payload, ev.payload);
    }

    #[test]
    fn mismatched_channel_is_rejected() {
        let mut ev = event(MarketPayload::Trade {
            price: Price::parse("100").unwrap(),
            qty: Qty::parse("1").unwrap(),
            side: None,
        });
        ev.kind = ChannelKind::PerpMark;
        assert!(ev.validate().is_err());
    }

    #[test]
    fn future_availability_is_rejected() {
        let mut ev = event(MarketPayload::Quote {
            bid: Some(Price::parse("99").unwrap()),
            ask: Some(Price::parse("100").unwrap()),
        });
        ev.available_at_ns = 1;
        assert!(ev.validate().is_err());
    }
}
