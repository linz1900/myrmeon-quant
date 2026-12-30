//! Typed protocol records fixed by `contracts/INTERFACE-LOCK.json`.
//!
//! All records have an explicit canonical JSON encoding used for IPC, the journal
//! and identity digests. Unknown fields are rejected on decode.

use crate::error::{EconError, Result};
use crate::fixed::{Cash, Price, Qty};
use crate::ids::{
    AccountId, AssetId, ChannelId, ClientOrderId, DecisionKey, DecisionSlot, Digest,
    DomainId, InstrumentId, LogicalOrderId, LogicalRunId, Mode, Product, RiskDomainId, ScopeId,
    SendAttemptId, Side, StrategyId, TriggerKey, VenueId,
};
use crate::json::Json;
use crate::time::{LogicalTime, MonoTime, TimelineId};

fn parse_time(value: &Json, key: &str) -> Result<i64> {
    value.int_field(key)
}

fn digest_field(value: &Json, key: &str) -> Result<Digest> {
    Digest::parse_hex(value.str_field(key)?)
}

fn opt_digest_field(value: &Json, key: &str) -> Result<Option<Digest>> {
    match value.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(v) => Ok(Some(Digest::parse_hex(v.as_str().ok_or_else(|| {
            EconError::InvalidJson(format!("{key} is not a string"))
        })?)?)),
    }
}

fn opt_str_field(value: &Json, key: &str) -> Result<Option<String>> {
    match value.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(v) => Ok(Some(
            v.as_str()
                .ok_or_else(|| EconError::InvalidJson(format!("{key} is not a string")))?
                .to_string(),
        )),
    }
}

fn logical_time_json(time: &LogicalTime) -> Json {
    Json::object()
        .set("timeline", Json::str(time.timeline_id.as_str()))
        .set("ticks_ns", Json::int(time.ticks_ns))
}

fn logical_time_from(value: &Json) -> Result<LogicalTime> {
    Ok(LogicalTime::new(
        TimelineId::new(value.str_field("timeline")?)?,
        value.int_field("ticks_ns")?,
    ))
}

fn mono_time_json(time: &MonoTime) -> Json {
    Json::object()
        .set("boot", Json::str(time.boot_namespace.clone()))
        .set("ticks_ns", Json::int(time.ticks_ns))
}

fn mono_time_from(value: &Json) -> Result<MonoTime> {
    Ok(MonoTime::new(
        value.str_field("boot")?,
        value.int_field("ticks_ns")?,
    ))
}

fn price_json(price: Price) -> Json {
    Json::str(price.to_canonical())
}

fn qty_json(qty: Qty) -> Json {
    Json::str(qty.to_canonical())
}

fn cash_json(cash: Cash) -> Json {
    Json::str(cash.to_canonical())
}

fn price_field(value: &Json, key: &str) -> Result<Price> {
    Price::parse(value.str_field(key)?)
}

fn qty_field(value: &Json, key: &str) -> Result<Qty> {
    Qty::parse(value.str_field(key)?)
}

fn cash_field(value: &Json, key: &str) -> Result<Cash> {
    Cash::parse(value.str_field(key)?)
}

/// One immutable market cut reference (ExactCutRef).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExactCutRef {
    pub scope: ScopeId,
    pub source_generation: u64,
    pub apply_sequence: u64,
    pub source_identity: String,
    pub schedule_digest: Digest,
    pub rules_version: String,
    pub occurred_at_ns: Option<i64>,
    pub received_at_ns: i64,
    pub available_at_ns: i64,
    pub logical_time: LogicalTime,
    pub original_deadline_ns: i64,
}

impl ExactCutRef {
    pub fn canonical(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-exact-cut/1"))
            .set("scope", Json::str(self.scope.as_str()))
            .set("source_generation", Json::int(self.source_generation as i64))
            .set("apply_sequence", Json::int(self.apply_sequence as i64))
            .set("source_identity", Json::str(self.source_identity.clone()))
            .set("schedule_digest", Json::str(self.schedule_digest.hex()))
            .set("rules_version", Json::str(self.rules_version.clone()))
            .set("occurred_at_ns", self.occurred_at_ns.map(Json::int).unwrap_or(Json::Null))
            .set("received_at_ns", Json::int(self.received_at_ns))
            .set("available_at_ns", Json::int(self.available_at_ns))
            .set("logical_time", logical_time_json(&self.logical_time))
            .set(
                "original_deadline_ns",
                Json::int(self.original_deadline_ns),
            )
    }

    pub fn digest(&self) -> Digest {
        Digest::of_json(&self.canonical())
    }

    pub fn to_json(&self) -> Json {
        self.canonical()
            .set("digest", Json::str(self.digest().hex()))
    }

    pub fn from_json(value: &Json) -> Result<ExactCutRef> {
        Ok(ExactCutRef {
            scope: ScopeId::new(value.str_field("scope")?)?,
            source_generation: value.int_field("source_generation")? as u64,
            apply_sequence: value.int_field("apply_sequence")? as u64,
            source_identity: value.str_field("source_identity")?.to_string(),
            schedule_digest: digest_field(value, "schedule_digest")?,
            rules_version: value.str_field("rules_version")?.to_string(),
            occurred_at_ns: match value.get("occurred_at_ns") {
                Some(Json::Null) => None,
                _ => Some(parse_time(value, "occurred_at_ns")?),
            },
            received_at_ns: parse_time(value, "received_at_ns")?,
            available_at_ns: parse_time(value, "available_at_ns")?,
            logical_time: logical_time_from(value.get("logical_time").ok_or_else(|| {
                EconError::InvalidJson("missing logical_time".into())
            })?)?,
            original_deadline_ns: parse_time(value, "original_deadline_ns")?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Level {
    pub price: Price,
    pub qty: Qty,
}

impl Level {
    pub fn to_json(self) -> Json {
        Json::object()
            .set("price", price_json(self.price))
            .set("qty", qty_json(self.qty))
    }

    pub fn from_json(value: &Json) -> Result<Level> {
        Ok(Level {
            price: price_field(value, "price")?,
            qty: qty_field(value, "qty")?,
        })
    }
}

/// Bounded exact market cut published by the Reader; depth is explicitly limited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketCut {
    pub venue: VenueId,
    pub instrument: InstrumentId,
    pub cut_ref: ExactCutRef,
    pub bids: Vec<Level>,
    pub asks: Vec<Level>,
    pub last_price: Option<Price>,
}

pub const MAX_CUT_DEPTH: usize = 20;

impl MarketCut {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-market-cut/1"))
            .set("venue", Json::str(self.venue.as_str()))
            .set("instrument", Json::str(self.instrument.as_str()))
            .set("cut_ref", self.cut_ref.to_json())
            .set(
                "bids",
                Json::array(self.bids.iter().map(|l| l.to_json()).collect()),
            )
            .set(
                "asks",
                Json::array(self.asks.iter().map(|l| l.to_json()).collect()),
            )
            .set(
                "last_price",
                match self.last_price {
                    Some(p) => price_json(p),
                    None => Json::Null,
                },
            )
    }

    pub fn from_json(value: &Json) -> Result<MarketCut> {
        let bids = value
            .get("bids")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing bids".into()))?;
        let asks = value
            .get("asks")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing asks".into()))?;
        if bids.len() > MAX_CUT_DEPTH || asks.len() > MAX_CUT_DEPTH {
            return Err(EconError::InvalidInput("market cut depth exceeds bound".into()));
        }
        Ok(MarketCut {
            venue: VenueId::new(value.str_field("venue")?)?,
            instrument: InstrumentId::new(value.str_field("instrument")?)?,
            cut_ref: ExactCutRef::from_json(
                value
                    .get("cut_ref")
                    .ok_or_else(|| EconError::InvalidJson("missing cut_ref".into()))?,
            )?,
            bids: bids.iter().map(Level::from_json).collect::<Result<_>>()?,
            asks: asks.iter().map(Level::from_json).collect::<Result<_>>()?,
            last_price: match value.get("last_price") {
                None | Some(Json::Null) => None,
                Some(_) => Some(price_field(value, "last_price")?),
            },
        })
    }

    /// Structural validation: sorted, non-crossed, positive prices/quantities.
    pub fn validate(&self) -> Result<()> {
        Self::validate_levels(&self.bids, &self.asks)
    }

    pub(crate) fn validate_levels(bids: &[Level], asks: &[Level]) -> Result<()> {
        let mut previous: Option<Price> = None;
        for level in bids {
            if !level.price.is_positive() || !level.qty.is_positive() {
                return Err(EconError::InvalidInput("bid level is not positive".into()));
            }
            if let Some(prev) = previous {
                if level.price >= prev {
                    return Err(EconError::InvalidInput(
                        "bids are not strictly descending".into(),
                    ));
                }
            }
            previous = Some(level.price);
        }
        previous = None;
        for level in asks {
            if !level.price.is_positive() || !level.qty.is_positive() {
                return Err(EconError::InvalidInput("ask level is not positive".into()));
            }
            if let Some(prev) = previous {
                if level.price <= prev {
                    return Err(EconError::InvalidInput(
                        "asks are not strictly ascending".into(),
                    ));
                }
            }
            previous = Some(level.price);
        }
        if let (Some(bid), Some(ask)) = (bids.first(), asks.first()) {
            if bid.price >= ask.price {
                return Err(EconError::InvalidInput("market cut is crossed".into()));
            }
        }
        Ok(())
    }
}

/// Worker action intent. Carries no capital or authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Explicit maximum collateral debit, including fees. It never authorizes a share-sized buy.
    BuyFakBudget { venue: VenueId, instrument: InstrumentId, product: Product, price: Price, total: Cash },
    PlaceIoc {
        venue: VenueId,
        instrument: InstrumentId,
        product: Product,
        side: Side,
        price: Price,
        qty: Qty,
    },
    PlaceNative {
        venue: VenueId,
        instrument: InstrumentId,
        product: Product,
        side: Side,
        price: Price,
        qty: Qty,
        total_pusd: Option<Cash>,
        reduce_only: bool,
        native_order: crate::native_order::NativeOrder,
    },
    Cancel {
        venue: VenueId,
        instrument: InstrumentId,
        target: LogicalOrderId,
    },
    NoOrder,
}

impl Action {
    pub fn to_json(&self) -> Json {
        match self {
            Action::BuyFakBudget {venue,instrument,product,price,total} => Json::object()
                .set("kind",Json::str("BUY_FAK_BUDGET")).set("venue",Json::str(venue.as_str()))
                .set("instrument",Json::str(instrument.as_str())).set("product",Json::str(product.as_str()))
                .set("price",price_json(*price)).set("total_pusd",cash_json(*total)),
            Action::PlaceIoc {
                venue,
                instrument,
                product,
                side,
                price,
                qty,
            } => Json::object()
                .set("kind", Json::str("PLACE_IOC"))
                .set("venue", Json::str(venue.as_str()))
                .set("instrument", Json::str(instrument.as_str()))
                .set("product", Json::str(product.as_str()))
                .set("side", Json::str(side.as_str()))
                .set("price", price_json(*price))
                .set("qty", qty_json(*qty)),
            Action::PlaceNative { venue, instrument, product, side, price, qty, total_pusd, reduce_only, native_order } => {
                let row = native_order.write(Json::object())
                    .set("kind", Json::str("PLACE_NATIVE"))
                    .set("venue", Json::str(venue.as_str()))
                    .set("instrument", Json::str(instrument.as_str()))
                    .set("product", Json::str(product.as_str()))
                    .set("side", Json::str(side.as_str()))
                    .set("price", price_json(*price))
                    .set("qty", qty_json(*qty));
                let row = if *reduce_only { row.set("reduce_only", Json::Bool(true)) } else { row };
                match total_pusd {
                    Some(total) => row.set("total_pusd", cash_json(*total)),
                    None => row,
                }
            }
            Action::Cancel {
                venue,
                instrument,
                target,
            } => Json::object()
                .set("kind", Json::str("CANCEL"))
                .set("venue", Json::str(venue.as_str()))
                .set("instrument", Json::str(instrument.as_str()))
                .set("target", Json::str(target.hex())),
            Action::NoOrder => Json::object().set("kind", Json::str("NO_ORDER")),
        }
    }

    pub fn from_json(value: &Json) -> Result<Action> {
        match value.str_field("kind")? {
            "BUY_FAK_BUDGET" => Ok(Action::BuyFakBudget { venue:VenueId::new(value.str_field("venue")?)?,
                instrument:InstrumentId::new(value.str_field("instrument")?)?,product:Product::parse(value.str_field("product")?)?,
                price:price_field(value,"price")?,total:cash_field(value,"total_pusd")? }),
            "PLACE_IOC" => Ok(Action::PlaceIoc {
                venue: VenueId::new(value.str_field("venue")?)?,
                instrument: InstrumentId::new(value.str_field("instrument")?)?,
                product: Product::parse(value.str_field("product")?)?,
                side: Side::parse(value.str_field("side")?)?,
                price: price_field(value, "price")?,
                qty: qty_field(value, "qty")?,
            }),
            "PLACE_NATIVE" => {
                value.config_fields("PLACE_NATIVE", &["kind", "venue", "instrument", "product", "side", "price", "qty", "total_pusd", "reduce_only", "native_order"])?;
                Ok(Action::PlaceNative {
                    venue: VenueId::new(value.str_field("venue")?)?,
                    instrument: InstrumentId::new(value.str_field("instrument")?)?,
                    product: Product::parse(value.str_field("product")?)?,
                    side: Side::parse(value.str_field("side")?)?,
                    price: price_field(value, "price")?,
                    qty: qty_field(value, "qty")?,
                    total_pusd: value.config_str("total_pusd")?.map(Cash::parse).transpose()?,
                    reduce_only: value.config_bool("reduce_only")?.unwrap_or(false),
                    native_order: crate::native_order::NativeOrder::read(value)?
                        .ok_or_else(|| EconError::InvalidJson("missing native_order".into()))?,
                })
            }
            "CANCEL" => Ok(Action::Cancel {
                venue: VenueId::new(value.str_field("venue")?)?,
                instrument: InstrumentId::new(value.str_field("instrument")?)?,
                target: LogicalOrderId(Digest::parse_hex(value.str_field("target")?)?),
            }),
            "NO_ORDER" => Ok(Action::NoOrder),
            other => Err(EconError::InvalidInput(format!("unknown action {other}"))),
        }
    }

    pub fn is_place_ioc(&self) -> bool {
        matches!(self, Action::PlaceIoc { .. } | Action::BuyFakBudget { .. })
    }

    pub fn is_placement(&self) -> bool {
        self.is_place_ioc() || matches!(self, Action::PlaceNative { .. })
    }
}

/// Deterministic worker proposal; Core either installs it atomically or rejects it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionProposal {
    /// Only a target-position action depends on this observation. The Core compares
    /// this instrument's projection again while it owns admission and reservation.
    pub position_guard: Option<(InstrumentId, Cash)>,
    pub perp_options: Vec<crate::perp::PerpOrderOptions>,
    pub decision_key: DecisionKey,
    pub trigger_key: TriggerKey,
    pub cut_ref: ExactCutRef,
    pub predecessor_revision: u64,
    pub state_before_ref: Digest,
    pub proposed_state_after_ref: Digest,
    pub dependencies: Vec<Digest>,
    pub actions: Vec<Action>,
    pub strategy_instance: StrategyId,
    pub logical_run: LogicalRunId,
    pub auth_generation: u64,
}

impl DecisionProposal {
    /// Bind caller-specified reductions to the same proposal identity and Journal
    /// digest used by the standard Service, Worker and replay entry points.
    pub fn bind_perp_options<'a>(
        &'a self,
        supplied: &[crate::perp::PerpOrderOptions],
    ) -> Result<std::borrow::Cow<'a, DecisionProposal>> {
        let options = if supplied.is_empty() {
            &self.perp_options[..]
        } else {
            supplied
        };
        if options.len() > self.actions.len()
            || options.iter().zip(&self.actions).any(|(o, a)| {
                (o.close_only && !o.reduce_only)
                    || (o.reduce_only
                        && !matches!(
                            a,
                            Action::PlaceIoc {
                                product: Product::Perpetual,
                                ..
                            }
                        ))
            })
        {
            return Err(EconError::InvalidInput(
                "invalid per-action perpetual constraints".into(),
            ));
        }
        let len = options
            .iter()
            .rposition(|o| *o != crate::perp::PerpOrderOptions::default())
            .map_or(0, |i| i + 1);
        let normalized = &options[..len];
        if !supplied.is_empty() && !self.perp_options.is_empty() && self.perp_options != normalized
        {
            return Err(EconError::Conflict {
                what: "conflicting perpetual option sources",
            });
        }
        if self.perp_options == normalized {
            return Ok(std::borrow::Cow::Borrowed(self));
        }
        let mut proposal = self.clone();
        proposal.perp_options = normalized.to_vec();
        Ok(std::borrow::Cow::Owned(proposal))
    }

    fn with_execution_fields(&self, row: Json) -> Json {
        let row = match &self.position_guard {
            Some((instrument,position)) => row.set("position_guard",Json::object()
                .set("instrument",Json::str(instrument.as_str())).set("projected",Json::str(position.to_canonical()))),
            None => row,
        };
        if self.perp_options.is_empty() {
            row
        } else {
            row.set(
                "perp_options",
                Json::array(self.perp_options.iter().map(|o| o.to_json()).collect()),
            )
        }
    }

    pub fn payload_digest(&self) -> Digest {
        let mut doc = self
            .with_execution_fields(Json::object())
            .set("schema", Json::str("myrmeon-decision-payload/1"))
            .set("decision_key", Json::str(self.decision_key.as_string()))
            .set("trigger_key", Json::str(self.trigger_key.digest().hex()))
            .set("cut_ref", Json::str(self.cut_ref.digest().hex()))
            .set(
                "predecessor_revision",
                Json::int(self.predecessor_revision as i64),
            )
            .set("state_before_ref", Json::str(self.state_before_ref.hex()))
            .set(
                "proposed_state_after_ref",
                Json::str(self.proposed_state_after_ref.hex()),
            )
            .set(
                "dependencies",
                Json::array(
                    self.dependencies
                        .iter()
                        .map(|d| Json::str(d.hex()))
                        .collect(),
                ),
            )
            .set(
                "actions",
                Json::array(self.actions.iter().map(Action::to_json).collect()),
            )
            .set(
                "strategy_instance",
                Json::str(self.strategy_instance.as_str()),
            );
        // Logical run and auth generation are execution context, not economic payload.
        doc = doc.set("logical_run", Json::str(self.logical_run.as_str()));
        Digest::of_json(&doc)
    }

    pub fn to_json(&self) -> Json {
        self.encoded_with_digest().1
    }

    /// Encode this immutable, already-bound proposal and its matching identity once.
    /// Callers cannot supply a cached digest for different proposal contents.
    pub(crate) fn encoded_with_digest(&self) -> (Digest, Json) {
        let payload_digest = self.payload_digest();
        let encoded = self.with_execution_fields(Json::object())
            .set("schema", Json::str("myrmeon-decision-proposal/1"))
            .set("decision_key", self.decision_key.canonical())
            .set("trigger_key", self.trigger_key.canonical())
            .set("cut_ref", self.cut_ref.to_json())
            .set(
                "predecessor_revision",
                Json::int(self.predecessor_revision as i64),
            )
            .set("state_before_ref", Json::str(self.state_before_ref.hex()))
            .set(
                "proposed_state_after_ref",
                Json::str(self.proposed_state_after_ref.hex()),
            )
            .set(
                "dependencies",
                Json::array(
                    self.dependencies
                        .iter()
                        .map(|d| Json::str(d.hex()))
                        .collect(),
                ),
            )
            .set(
                "actions",
                Json::array(self.actions.iter().map(Action::to_json).collect()),
            )
            .set(
                "strategy_instance",
                Json::str(self.strategy_instance.as_str()),
            )
            .set("logical_run", Json::str(self.logical_run.as_str()))
            .set("auth_generation", Json::int(self.auth_generation as i64))
            .set("payload_digest", Json::str(payload_digest.hex()));
        (payload_digest, encoded)
    }

    pub fn from_json(value: &Json) -> Result<DecisionProposal> {
        let actions = value
            .get("actions")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing actions".into()))?;
        let dependencies = value
            .get("dependencies")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing dependencies".into()))?;
        let decision_key_json = value
            .get("decision_key")
            .ok_or_else(|| EconError::InvalidJson("missing decision_key".into()))?;
        let trigger_json = value
            .get("trigger_key")
            .ok_or_else(|| EconError::InvalidJson("missing trigger_key".into()))?;
        Ok(DecisionProposal {
            position_guard: value.get("position_guard").map(|guard| -> Result<_> {
                Ok((InstrumentId::new(guard.str_field("instrument")?)?,Cash::parse(guard.str_field("projected")?)?))
            }).transpose()?,
            perp_options: match value.get("perp_options") {
                None => vec![],
                Some(v) => v
                    .as_array()
                    .ok_or_else(|| EconError::InvalidJson("perp_options array".into()))?
                    .iter()
                    .map(crate::perp::PerpOrderOptions::from_json)
                    .collect::<Result<Vec<_>>>()?,
            },
            decision_key: DecisionKey {
                strategy_id: StrategyId::new(decision_key_json.str_field("strategy_id")?)?,
                strategy_version: decision_key_json.str_field("strategy_version")?.to_string(),
                trigger_digest: digest_field(decision_key_json, "trigger_digest")?,
                predecessor_revision: decision_key_json.int_field("predecessor_revision")? as u64,
                decision_slot: DecisionSlot(decision_key_json.int_field("decision_slot")? as u32),
            },
            trigger_key: TriggerKey {
                mode: Mode::parse(trigger_json.str_field("mode")?)?,
                logical_run: LogicalRunId::new(trigger_json.str_field("logical_run")?)?,
                scope: ScopeId::new(trigger_json.str_field("scope")?)?,
                schedule_digest: digest_field(trigger_json, "schedule_digest")?,
                channel: ChannelId::new(trigger_json.str_field("channel")?)?,
                canonical_occurrence_key: trigger_json
                    .str_field("canonical_occurrence_key")?
                    .to_string(),
            },
            cut_ref: ExactCutRef::from_json(
                value
                    .get("cut_ref")
                    .ok_or_else(|| EconError::InvalidJson("missing cut_ref".into()))?,
            )?,
            predecessor_revision: value.int_field("predecessor_revision")? as u64,
            state_before_ref: digest_field(value, "state_before_ref")?,
            proposed_state_after_ref: digest_field(value, "proposed_state_after_ref")?,
            dependencies: dependencies
                .iter()
                .map(|d| {
                    Digest::parse_hex(
                        d.as_str()
                            .ok_or_else(|| EconError::InvalidJson("dependency not string".into()))?,
                    )
                })
                .collect::<Result<_>>()?,
            actions: actions.iter().map(Action::from_json).collect::<Result<_>>()?,
            strategy_instance: StrategyId::new(value.str_field("strategy_instance")?)?,
            logical_run: LogicalRunId::new(value.str_field("logical_run")?)?,
            auth_generation: value.int_field("auth_generation")? as u64,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Disposition {
    Accepted,
    NoOrder,
    Rejected { code: String },
    Duplicate,
    Conflict { code: String },
}

impl Disposition {
    pub fn as_str(&self) -> &'static str {
        match self {
            Disposition::Accepted => "ACCEPTED",
            Disposition::NoOrder => "NO_ORDER",
            Disposition::Rejected { .. } => "REJECTED",
            Disposition::Duplicate => "DUPLICATE",
            Disposition::Conflict { .. } => "CONFLICT",
        }
    }

    pub fn code(&self) -> Option<&str> {
        match self {
            Disposition::Rejected { code } | Disposition::Conflict { code } => Some(code),
            _ => None,
        }
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("disposition", Json::str(self.as_str()))
            .set(
                "code",
                match self.code() {
                    Some(c) => Json::str(c),
                    None => Json::Null,
                },
            )
    }

    pub fn from_json(value: &Json) -> Result<Disposition> {
        let code = opt_str_field(value, "code")?.unwrap_or_default();
        match value.str_field("disposition")? {
            "ACCEPTED" => Ok(Disposition::Accepted),
            "NO_ORDER" => Ok(Disposition::NoOrder),
            "REJECTED" => Ok(Disposition::Rejected { code }),
            "DUPLICATE" => Ok(Disposition::Duplicate),
            "CONFLICT" => Ok(Disposition::Conflict { code }),
            other => Err(EconError::InvalidInput(format!(
                "unknown disposition {other}"
            ))),
        }
    }
}

/// Exact quote principal and the total reservation, including the quote fee allowance.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct BuyBudget { pub total: Cash, pub max_principal: Cash }

impl BuyBudget {
    /// Apply the same exact maker/counter grid as the prediction venue adapter.
    /// Keep the original fee-inclusive reservation. Only reduce the executable principal.
    pub fn on_prediction_grid(self, limit: Price, tick: Price) -> Result<Self> {
        let units = Self::maker_units(self.max_principal, limit, tick)?;
        Ok(Self { total: self.total, max_principal: Cash::from_raw(units * 100) })
    }

    pub fn counter_unit(tick: Price) -> Result<i128> {
        let mut digits = tick.raw();
        if digits <= 0 { return Err(EconError::InvalidInput("non-positive prediction tick".into())); }
        let mut frac = 8;
        while frac > 0 && digits % 10 == 0 { frac -= 1; digits /= 10; }
        Ok(10_i128.pow(6 - (frac + 2).min(6)))
    }

    pub fn maker_units(principal: Cash, limit: Price, tick: Price) -> Result<i128> {
        use crate::fixed::SCALE;
        let (p, step) = (i128::from(limit.raw()), i128::from(tick.raw()));
        if step <= 0 || p < step || p > SCALE - step || p % step != 0 ||
            !principal.is_positive() || principal.raw() % 100 != 0 {
            return Err(EconError::InvalidInput("prediction price or principal outside grid".into()));
        }
        let divisor = p * Self::counter_unit(tick)?;
        let (mut a, mut b) = (divisor, SCALE);
        while b != 0 { (a,b) = (b,a % b); }
        let increment = divisor / a;
        let units = principal.raw() / 100;
        let maker = units - units % increment;
        if maker == 0 { return Err(EconError::InvalidInput("budget below prediction grid".into())); }
        Ok(maker)
    }

    pub fn fund(total: Cash, fee_bps: crate::fixed::Bps) -> Result<Self> {
        crate::fixed::Bps::new(fee_bps.0)?;
        if !total.is_positive() || total.raw()%100!=0 {
            return Err(EconError::InvalidInput("budget must use positive whole pUSD micro-units".into()));
        }
        let units=total.raw()/100;
        let divisor = 10_000 + i128::from(fee_bps.0);
        // Dividing first keeps the product representable even at the Cash boundary.
        let principal_units = units / divisor * 10_000 + units % divisor * 10_000 / divisor;
        let max_principal = Cash::from_raw(principal_units * 100);
        if !max_principal.is_positive() {return Err(EconError::InvalidInput("budget too small for fee allowance".into()));}
        Ok(Self{total,max_principal})
    }
    pub fn fund_quote(max_principal: Cash, fee_bps: crate::fixed::Bps) -> Result<Self> {
        if !max_principal.is_positive() {
            return Err(EconError::InvalidInput("quote budget principal must be positive".into()));
        }
        let total = max_principal.checked_add(max_principal.fee_ceil(fee_bps)?)?;
        Ok(Self { total, max_principal })
    }
    pub fn write(self, row: Json) -> Json {
        row.set("buy_budget",Json::object().set("total_pusd",cash_json(self.total))
            .set("max_principal_pusd",cash_json(self.max_principal)))
    }
    pub fn write_for(self, product: Product, row: Json) -> Json {
        if product == Product::Spot {
            row.set("quote_budget", Json::object()
                .set("total", cash_json(self.total))
                .set("max_principal", cash_json(self.max_principal)))
        } else {
            self.write(row)
        }
    }
    pub fn read(row:&Json)->Result<Option<Self>> {
        if let Some(budget) = row.config_object("quote_budget")? {
            let total = cash_field(budget, "total")?;
            let max_principal = cash_field(budget, "max_principal")?;
            if row.get("buy_budget").is_some() || !max_principal.is_positive() || max_principal > total {
                return Err(EconError::InvalidJson("invalid Spot quote budget".into()));
            }
            return Ok(Some(Self { total, max_principal }));
        }
        let Some(b)=row.get("buy_budget") else {return Ok(None)};
        let total=cash_field(b,"total_pusd")?;
        let max_principal=cash_field(b,"max_principal_pusd")?;
        if !max_principal.is_positive() || max_principal>total || total.raw()%100!=0 || max_principal.raw()%100!=0 {
            return Err(EconError::InvalidJson("invalid quote budget".into()));
        }
        Ok(Some(Self{total,max_principal}))
    }
}

/// Trusted read-only order reference returned to the Gateway after atomic install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovedOrderRef {
    pub buy_budget: Option<BuyBudget>,
    pub native_order: Option<crate::native_order::NativeOrder>,
    pub perp_estimate: Option<crate::perp_execution::PerpEstimate>,
    pub close_authority_ref: Option<String>,
    pub mode: Mode,
    pub domain: RiskDomainId,
    pub logical_order_id: LogicalOrderId,
    pub client_order_id: ClientOrderId,
    pub logical_payload_digest: Digest,
    pub economic_revision: u64,
    pub deadline_mono_ns: i64,
    pub auth_generation: u64,
    pub risk_contract_version: String,
    pub strategy_instance: StrategyId,
    pub venue: VenueId,
    pub instrument: InstrumentId,
    pub product: Product,
    pub side: Side,
    pub price: Price,
    pub qty: Qty,
    pub reserved_cash: Cash,
    pub reserved_qty: Qty,
    pub perp_options: crate::perp::PerpOrderOptions,
    pub reserved_fee: Cash,
}

impl ApprovedOrderRef {
    pub fn to_json(&self) -> Json {
        let mut row = self.buy_budget.map_or_else(Json::object, |budget| budget.write_for(self.product, Json::object()));
        if let Some(terms) = &self.native_order {
            row = terms.write(row);
        }
        if let Some(estimate) = &self.perp_estimate {
            row = estimate.write(row);
        }
        if let Some(reference) = &self.close_authority_ref {
            row = row.set("close_authority_ref", Json::str(reference));
        }
        if self.reserved_fee.is_positive() {
            row = row.set("reserved_fee", cash_json(self.reserved_fee));
        }
        if self.perp_options != crate::perp::PerpOrderOptions::default() {
            row = row.set("perp_options", self.perp_options.to_json());
        }
        row.set("mode", Json::str(self.mode.as_str()))
            .set("domain", Json::str(self.domain.as_str()))
            .set("logical_order_id", Json::str(self.logical_order_id.hex()))
            .set("client_order_id", Json::str(self.client_order_id.as_str()))
            .set(
                "logical_payload_digest",
                Json::str(self.logical_payload_digest.hex()),
            )
            .set("economic_revision", Json::int(self.economic_revision as i64))
            .set("deadline_mono_ns", Json::int(self.deadline_mono_ns))
            .set("auth_generation", Json::int(self.auth_generation as i64))
            .set(
                "risk_contract_version",
                Json::str(self.risk_contract_version.clone()),
            )
            .set(
                "strategy_instance",
                Json::str(self.strategy_instance.as_str()),
            )
            .set("venue", Json::str(self.venue.as_str()))
            .set("instrument", Json::str(self.instrument.as_str()))
            .set("product", Json::str(self.product.as_str()))
            .set("side", Json::str(self.side.as_str()))
            .set("price", price_json(self.price))
            .set("qty", qty_json(self.qty))
            .set("reserved_cash", cash_json(self.reserved_cash))
            .set("reserved_qty", qty_json(self.reserved_qty))
    }

    pub fn from_json(value: &Json) -> Result<ApprovedOrderRef> {
        Ok(ApprovedOrderRef {
            buy_budget: BuyBudget::read(value)?,
            native_order: crate::native_order::NativeOrder::read(value)?,
            perp_estimate: crate::perp_execution::PerpEstimate::read(value)?,
            close_authority_ref: value.config_str("close_authority_ref")?.map(str::to_owned),
            reserved_fee: value
                .get("reserved_fee")
                .map(|_| cash_field(value, "reserved_fee"))
                .transpose()?
                .unwrap_or(Cash::ZERO),
            perp_options: value
                .get("perp_options")
                .map(crate::perp::PerpOrderOptions::from_json)
                .transpose()?
                .unwrap_or_default(),
            mode: Mode::parse(value.str_field("mode")?)?,
            domain: RiskDomainId::new(value.str_field("domain")?)?,
            logical_order_id: LogicalOrderId(Digest::parse_hex(
                value.str_field("logical_order_id")?,
            )?),
            client_order_id: ClientOrderId::from_encoded(value.str_field("client_order_id")?)?,
            logical_payload_digest: digest_field(value, "logical_payload_digest")?,
            economic_revision: value.int_field("economic_revision")? as u64,
            deadline_mono_ns: value.int_field("deadline_mono_ns")?,
            auth_generation: value.int_field("auth_generation")? as u64,
            risk_contract_version: value.str_field("risk_contract_version")?.to_string(),
            strategy_instance: StrategyId::new(value.str_field("strategy_instance")?)?,
            venue: VenueId::new(value.str_field("venue")?)?,
            instrument: InstrumentId::new(value.str_field("instrument")?)?,
            product: Product::parse(value.str_field("product")?)?,
            side: Side::parse(value.str_field("side")?)?,
            price: price_field(value, "price")?,
            qty: qty_field(value, "qty")?,
            reserved_cash: cash_field(value, "reserved_cash")?,
            reserved_qty: qty_field(value, "reserved_qty")?,
        })
    }
}

/// Economic receipt returned for a decision (memory confirmation, no R/D wait).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionReceipt {
    pub decision_key: String,
    pub disposition: Disposition,
    pub accepted_cursor: u64,
    pub economic_revision: u64,
    pub order_refs: Vec<ApprovedOrderRef>,
}

impl DecisionReceipt {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-decision-receipt/1"))
            .set("decision_key", Json::str(self.decision_key.clone()))
            .set("disposition", self.disposition.to_json())
            .set("accepted_cursor", Json::int(self.accepted_cursor as i64))
            .set(
                "economic_revision",
                Json::int(self.economic_revision as i64),
            )
            .set(
                "order_refs",
                Json::array(self.order_refs.iter().map(|o| o.to_json()).collect()),
            )
    }

    pub fn from_json(value: &Json) -> Result<DecisionReceipt> {
        let order_refs = value
            .get("order_refs")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing order_refs".into()))?;
        Ok(DecisionReceipt {
            decision_key: value.str_field("decision_key")?.to_string(),
            disposition: Disposition::from_json(
                value
                    .get("disposition")
                    .ok_or_else(|| EconError::InvalidJson("missing disposition".into()))?,
            )?,
            accepted_cursor: value.int_field("accepted_cursor")? as u64,
            economic_revision: value.int_field("economic_revision")? as u64,
            order_refs: order_refs
                .iter()
                .map(ApprovedOrderRef::from_json)
                .collect::<Result<_>>()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DomainEventType {
    #[cfg(feature = "local-covered-journal")]
    LocalCoveredTransition,
    PaperPerpMarginPolicyInstalled,
    DecisionAccepted,
    DecisionRejected,
    OrderInstalled,
    ReservationReleased,
    TransportInstalled,
    OrderSent,
    OrderAcknowledged,
    FillApplied,
    OrderTerminal,
    ReconciliationInstalled,
    ConflictObserved,
    PersonalMaintenanceEnded,
    StopEffective,
    ShutdownBoundaryRecorded,
    NoOrderRecorded,
    RecoveryObserved,
    CapitalManagementInstalled,
    RiskProtectionChanged,
    PersonalMarketRegistered,
    PersonalRequestChanged,
    IntervalPairRegistered,
    ClientRangeReserved,
}

impl DomainEventType {
    pub fn as_str(self) -> &'static str {
        match self {
            DomainEventType::PaperPerpMarginPolicyInstalled => "PAPER_PERP_MARGIN_POLICY_INSTALLED",
            DomainEventType::DecisionAccepted => "DECISION_ACCEPTED",
            DomainEventType::DecisionRejected => "DECISION_REJECTED",
            DomainEventType::OrderInstalled => "ORDER_INSTALLED",
            DomainEventType::ReservationReleased => "RESERVATION_RELEASED",
            DomainEventType::TransportInstalled => "TRANSPORT_INSTALLED",
            DomainEventType::OrderSent => "ORDER_SENT",
            DomainEventType::OrderAcknowledged => "ORDER_ACKNOWLEDGED",
            DomainEventType::FillApplied => "FILL_APPLIED",
            DomainEventType::OrderTerminal => "ORDER_TERMINAL",
            DomainEventType::ReconciliationInstalled => "RECONCILIATION_INSTALLED",
            DomainEventType::ConflictObserved => "CONFLICT_OBSERVED",
            DomainEventType::PersonalMaintenanceEnded => "PERSONAL_MAINTENANCE_ENDED",
            DomainEventType::StopEffective => "STOP_EFFECTIVE",
            DomainEventType::ShutdownBoundaryRecorded => "SHUTDOWN_BOUNDARY_RECORDED",
            DomainEventType::NoOrderRecorded => "NO_ORDER_RECORDED",
            DomainEventType::RecoveryObserved => "RECOVERY_OBSERVED",
            #[cfg(feature = "local-covered-journal")]
            DomainEventType::LocalCoveredTransition => "LOCAL_COVERED_TRANSITION_V1",
            DomainEventType::PersonalMarketRegistered => "PERSONAL_MARKET_REGISTERED",
            DomainEventType::PersonalRequestChanged => "PERSONAL_REQUEST_CHANGED",
            DomainEventType::ClientRangeReserved => "CLIENT_RANGE_RESERVED",
            DomainEventType::IntervalPairRegistered => "INTERVAL_PAIR_REGISTERED",
            DomainEventType::RiskProtectionChanged => "RISK_PROTECTION_CHANGED",
            DomainEventType::CapitalManagementInstalled => "CAPITAL_MANAGEMENT_INSTALLED",
        }
    }

    pub fn parse(text: &str) -> Result<DomainEventType> {
        Ok(match text {
            "PAPER_PERP_MARGIN_POLICY_INSTALLED" => DomainEventType::PaperPerpMarginPolicyInstalled,
            "DECISION_ACCEPTED" => DomainEventType::DecisionAccepted,
            "DECISION_REJECTED" => DomainEventType::DecisionRejected,
            "ORDER_INSTALLED" => DomainEventType::OrderInstalled,
            "RESERVATION_RELEASED" => DomainEventType::ReservationReleased,
            "TRANSPORT_INSTALLED" => DomainEventType::TransportInstalled,
            "ORDER_SENT" => DomainEventType::OrderSent,
            "ORDER_ACKNOWLEDGED" => DomainEventType::OrderAcknowledged,
            "FILL_APPLIED" => DomainEventType::FillApplied,
            "ORDER_TERMINAL" => DomainEventType::OrderTerminal,
            "RECONCILIATION_INSTALLED" => DomainEventType::ReconciliationInstalled,
            "CONFLICT_OBSERVED" => DomainEventType::ConflictObserved,
            "PERSONAL_MAINTENANCE_ENDED" => DomainEventType::PersonalMaintenanceEnded,
            "STOP_EFFECTIVE" => DomainEventType::StopEffective,
            "SHUTDOWN_BOUNDARY_RECORDED" => DomainEventType::ShutdownBoundaryRecorded,
            "NO_ORDER_RECORDED" => DomainEventType::NoOrderRecorded,
            "RECOVERY_OBSERVED" => DomainEventType::RecoveryObserved,
            #[cfg(feature = "local-covered-journal")]
            "LOCAL_COVERED_TRANSITION_V1" => DomainEventType::LocalCoveredTransition,
            "PERSONAL_MARKET_REGISTERED" => DomainEventType::PersonalMarketRegistered,
            "PERSONAL_REQUEST_CHANGED" => DomainEventType::PersonalRequestChanged,
            "CLIENT_RANGE_RESERVED" => DomainEventType::ClientRangeReserved,
            "INTERVAL_PAIR_REGISTERED" => DomainEventType::IntervalPairRegistered,
            "RISK_PROTECTION_CHANGED" => DomainEventType::RiskProtectionChanged,
            "CAPITAL_MANAGEMENT_INSTALLED" => DomainEventType::CapitalManagementInstalled,
            other => return Err(EconError::InvalidInput(format!("unknown event type {other}"))),
        })
    }
}

/// Immutable economic event; only the single Core owner issues `sequence`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainEvent {
    pub domain_id: RiskDomainId,
    pub stream_epoch: u64,
    pub sequence: u64,
    pub event_id: Digest,
    pub event_type: DomainEventType,
    pub payload: Json,
    pub payload_digest: Digest,
    pub order_ref: Option<LogicalOrderId>,
    pub attempt_ref: Option<SendAttemptId>,
    pub fill_ref: Option<Digest>,
    pub strategy_instance: Option<StrategyId>,
    pub logical_run: LogicalRunId,
    pub auth_generation: u64,
    pub financial_revision: u64,
    pub causal_refs: Vec<Digest>,
    pub logical_time: LogicalTime,
    pub mono_time: MonoTime,
    pub provenance: String,
}

impl DomainEvent {
    /// Supplemental evidence for a fill or an extension intent does not
    /// open another valuation cut for the same economic transition.
    pub fn changes_valuation(&self) -> bool {
        use DomainEventType::*;
        match self.event_type {
            RecoveryObserved => self.payload.str_field("disposition") != Ok("FILL_TIME_EVIDENCE"),
            CapitalManagementInstalled => self.payload.str_field("schema") != Ok(crate::capital::CONFIRMATION_SCHEMA),
            #[cfg(feature = "local-covered-journal")]
            LocalCoveredTransition => true,
            FillApplied | ReconciliationInstalled | ConflictObserved => true,
            _ => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn issue(
        domain_id: RiskDomainId,
        stream_epoch: u64,
        sequence: u64,
        event_type: DomainEventType,
        payload: Json,
        order_ref: Option<LogicalOrderId>,
        attempt_ref: Option<SendAttemptId>,
        fill_ref: Option<Digest>,
        strategy_instance: Option<StrategyId>,
        logical_run: LogicalRunId,
        auth_generation: u64,
        financial_revision: u64,
        causal_refs: Vec<Digest>,
        logical_time: LogicalTime,
        mono_time: MonoTime,
        provenance: &str,
    ) -> DomainEvent {
        let payload_digest = Digest::of_json(&payload);
        let mut event = DomainEvent {
            domain_id,
            stream_epoch,
            sequence,
            event_id: Digest::default(),
            event_type,
            payload,
            payload_digest,
            order_ref,
            attempt_ref,
            fill_ref,
            strategy_instance,
            logical_run,
            auth_generation,
            financial_revision,
            causal_refs,
            logical_time,
            mono_time,
            provenance: provenance.to_string(),
        };
        event.event_id = event.compute_event_id();
        event
    }

    fn identity_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str(crate::EVENT_SCHEMA))
            .set("domain_id", Json::str(self.domain_id.as_str()))
            .set("stream_epoch", Json::int(self.stream_epoch as i64))
            .set("sequence", Json::int(self.sequence as i64))
            .set("type", Json::str(self.event_type.as_str()))
            .set("payload_digest", Json::str(self.payload_digest.hex()))
            .set(
                "order_ref",
                match self.order_ref {
                    Some(id) => Json::str(id.hex()),
                    None => Json::Null,
                },
            )
            .set(
                "attempt_ref",
                match self.attempt_ref {
                    Some(id) => Json::str(id.hex()),
                    None => Json::Null,
                },
            )
            .set(
                "fill_ref",
                match self.fill_ref {
                    Some(id) => Json::str(id.hex()),
                    None => Json::Null,
                },
            )
            .set("financial_revision", Json::int(self.financial_revision as i64))
    }

    pub fn compute_event_id(&self) -> Digest {
        Digest::of_json(&self.identity_json())
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str(crate::EVENT_SCHEMA))
            .set("domain_id", Json::str(self.domain_id.as_str()))
            .set("stream_epoch", Json::int(self.stream_epoch as i64))
            .set("sequence", Json::int(self.sequence as i64))
            .set("event_id", Json::str(self.event_id.hex()))
            .set("type", Json::str(self.event_type.as_str()))
            .set("payload", self.payload.clone())
            .set("payload_digest", Json::str(self.payload_digest.hex()))
            .set(
                "order_ref",
                match self.order_ref {
                    Some(id) => Json::str(id.hex()),
                    None => Json::Null,
                },
            )
            .set(
                "attempt_ref",
                match self.attempt_ref {
                    Some(id) => Json::str(id.hex()),
                    None => Json::Null,
                },
            )
            .set(
                "fill_ref",
                match self.fill_ref {
                    Some(id) => Json::str(id.hex()),
                    None => Json::Null,
                },
            )
            .set(
                "strategy_instance",
                match &self.strategy_instance {
                    Some(s) => Json::str(s.as_str()),
                    None => Json::Null,
                },
            )
            .set("logical_run", Json::str(self.logical_run.as_str()))
            .set("auth_generation", Json::int(self.auth_generation as i64))
            .set("financial_revision", Json::int(self.financial_revision as i64))
            .set(
                "causal_refs",
                Json::array(
                    self.causal_refs
                        .iter()
                        .map(|d| Json::str(d.hex()))
                        .collect(),
                ),
            )
            .set("logical_time", logical_time_json(&self.logical_time))
            .set("mono_time", mono_time_json(&self.mono_time))
            .set("provenance", Json::str(self.provenance.clone()))
    }

    pub fn from_json(value: &Json) -> Result<DomainEvent> {
        match value.str_field("schema")? {
            crate::EVENT_SCHEMA => {}
            "myrmeon-domain-event/1" => return Err(EconError::Unsupported(
                "REINITIALIZE_REQUIRED: previous Journal event format; verify exchange state before creating a new profile",
            )),
            _ => return Err(EconError::Unsupported("unrecognized Journal event format")),
        }
        let causal = value
            .get("causal_refs")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing causal_refs".into()))?;
        let logical_run = LogicalRunId::new(value.str_field("logical_run")?)?;
        let event = DomainEvent {
            domain_id: RiskDomainId::new(value.str_field("domain_id")?)?,
            stream_epoch: value.int_field("stream_epoch")? as u64,
            sequence: value.int_field("sequence")? as u64,
            event_id: digest_field(value, "event_id")?,
            event_type: DomainEventType::parse(value.str_field("type")?)?,
            payload: value
                .get("payload")
                .cloned()
                .ok_or_else(|| EconError::InvalidJson("missing payload".into()))?,
            payload_digest: digest_field(value, "payload_digest")?,
            order_ref: opt_digest_field(value, "order_ref")?.map(LogicalOrderId),
            attempt_ref: opt_digest_field(value, "attempt_ref")?.map(SendAttemptId),
            fill_ref: opt_digest_field(value, "fill_ref")?,
            strategy_instance: opt_str_field(value, "strategy_instance")?
                .map(StrategyId::new)
                .transpose()?,
            logical_run,
            auth_generation: value.int_field("auth_generation")? as u64,
            financial_revision: value.int_field("financial_revision")? as u64,
            causal_refs: causal
                .iter()
                .map(|d| {
                    Digest::parse_hex(
                        d.as_str()
                            .ok_or_else(|| EconError::InvalidJson("causal ref not string".into()))?,
                    )
                })
                .collect::<Result<_>>()?,
            logical_time: logical_time_from(
                value
                    .get("logical_time")
                    .ok_or_else(|| EconError::InvalidJson("missing logical_time".into()))?,
            )?,
            mono_time: mono_time_from(
                value
                    .get("mono_time")
                    .ok_or_else(|| EconError::InvalidJson("missing mono_time".into()))?,
            )?,
            provenance: value.str_field("provenance")?.to_string(),
        };
        if event.event_id != event.compute_event_id() {
            return Err(EconError::InvalidInput(
                "event_id does not match event identity".into(),
            ));
        }
        #[cfg(feature = "local-covered-journal")]
        if event.event_type == DomainEventType::LocalCoveredTransition
            && (!crate::delivery::journal::valid_envelope(&event) || &event.to_json() != value)
        {
            return Err(EconError::InvalidInput("invalid local delivery envelope".into()));
        }
        Ok(event)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportKind {
    WriterStarted,
    HandedOff,
    ProvenNotSent,
    PossiblySent,
    WriteFailed,
    StopClosed,
    CancelRequested,
    CancelWriterStarted,
    CancelHandedOff,
    CancelPossiblySent,
    CancelProvenNotSent,
    CancelRefused,
    CancelRefusedOpen,
}

impl TransportKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TransportKind::WriterStarted => "WRITER_STARTED",
            TransportKind::HandedOff => "HANDED_OFF",
            TransportKind::ProvenNotSent => "PROVEN_NOT_SENT",
            TransportKind::PossiblySent => "POSSIBLY_SENT",
            TransportKind::WriteFailed => "WRITE_FAILED",
            TransportKind::StopClosed => "STOP_CLOSED",
            TransportKind::CancelRequested => "CANCEL_REQUESTED",
            TransportKind::CancelWriterStarted => "CANCEL_WRITER_STARTED",
            TransportKind::CancelHandedOff => "CANCEL_HANDED_OFF",
            TransportKind::CancelPossiblySent => "CANCEL_POSSIBLY_SENT",
            TransportKind::CancelProvenNotSent => "CANCEL_PROVEN_NOT_SENT",
            TransportKind::CancelRefused => "CANCEL_REFUSED",
            TransportKind::CancelRefusedOpen => "CANCEL_REFUSED_OPEN",
        }
    }

    pub fn parse(text: &str) -> Result<TransportKind> {
        Ok(match text {
            "WRITER_STARTED" => TransportKind::WriterStarted,
            "HANDED_OFF" => TransportKind::HandedOff,
            "PROVEN_NOT_SENT" => TransportKind::ProvenNotSent,
            "POSSIBLY_SENT" => TransportKind::PossiblySent,
            "WRITE_FAILED" => TransportKind::WriteFailed,
            "STOP_CLOSED" => TransportKind::StopClosed,
            "CANCEL_REQUESTED" => TransportKind::CancelRequested,
            "CANCEL_WRITER_STARTED" => TransportKind::CancelWriterStarted,
            "CANCEL_HANDED_OFF" => TransportKind::CancelHandedOff,
            "CANCEL_POSSIBLY_SENT" => TransportKind::CancelPossiblySent,
            "CANCEL_PROVEN_NOT_SENT" => TransportKind::CancelProvenNotSent,
            "CANCEL_REFUSED" => TransportKind::CancelRefused,
            "CANCEL_REFUSED_OPEN" => TransportKind::CancelRefusedOpen,
            other => return Err(EconError::InvalidInput(format!("unknown transport kind {other}"))),
        })
    }
}

/// Actual-writer fact. Carries no economic sequence number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportFact {
    pub writer_id: String,
    pub writer_sequence: u64,
    pub attempt_id: SendAttemptId,
    pub logical_order_id: LogicalOrderId,
    pub kind: TransportKind,
    pub wire_digest: Digest,
    pub clock: MonoTime,
    pub causal_ref: Option<Digest>,
}

impl TransportFact {
    /// Canonical full-fact payload digest: the transport identity *content* digest.
    ///
    /// Decision (R9 contract §06 / A08-A09): the identity compared for a repeated
    /// `(writer_id, writer_sequence)` covers the complete canonical
    /// `myrmeon-transport-fact/1` payload — writer identity, sequence, attempt id, logical
    /// order, kind, wire digest, writer clock and causal reference. A key-only hash is
    /// never substituted for it; two facts sharing the key but differing in any content
    /// field (including `clock`/`causal_ref`) are a conflict, not an idempotent repeat.
    pub fn content_digest(&self) -> Digest {
        Digest::of_json(&self.to_json())
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-transport-fact/1"))
            .set("writer_id", Json::str(self.writer_id.clone()))
            .set("writer_sequence", Json::int(self.writer_sequence as i64))
            .set("attempt_id", Json::str(self.attempt_id.hex()))
            .set("logical_order_id", Json::str(self.logical_order_id.hex()))
            .set("kind", Json::str(self.kind.as_str()))
            .set("wire_digest", Json::str(self.wire_digest.hex()))
            .set("clock", mono_time_json(&self.clock))
            .set(
                "causal_ref",
                match self.causal_ref {
                    Some(d) => Json::str(d.hex()),
                    None => Json::Null,
                },
            )
    }

    pub fn from_json(value: &Json) -> Result<TransportFact> {
        Ok(TransportFact {
            writer_id: value.str_field("writer_id")?.to_string(),
            writer_sequence: value.int_field("writer_sequence")? as u64,
            attempt_id: SendAttemptId(digest_field(value, "attempt_id")?),
            logical_order_id: LogicalOrderId(digest_field(value, "logical_order_id")?),
            kind: TransportKind::parse(value.str_field("kind")?)?,
            wire_digest: digest_field(value, "wire_digest")?,
            clock: mono_time_from(
                value
                    .get("clock")
                    .ok_or_else(|| EconError::InvalidJson("missing clock".into()))?,
            )?,
            causal_ref: opt_digest_field(value, "causal_ref")?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VenueReportKind {
    /// Final cumulative shares for an already independently settled order. No new fill.
    FilledCumulative,
    Accepted,
    Rejected,
    PartiallyFilled,
    Filled,
    Canceled,
    Expired,
    Unknown,
}

impl VenueReportKind {
    pub fn as_str(self) -> &'static str {
        match self {
            VenueReportKind::FilledCumulative => "FILLED_CUMULATIVE",
            VenueReportKind::Accepted => "ACCEPTED",
            VenueReportKind::Rejected => "REJECTED",
            VenueReportKind::PartiallyFilled => "PARTIALLY_FILLED",
            VenueReportKind::Filled => "FILLED",
            VenueReportKind::Canceled => "CANCELED",
            VenueReportKind::Expired => "EXPIRED",
            VenueReportKind::Unknown => "UNKNOWN",
        }
    }

    pub fn parse(text: &str) -> Result<VenueReportKind> {
        Ok(match text {
            "FILLED_CUMULATIVE"=>VenueReportKind::FilledCumulative,
            "ACCEPTED" => VenueReportKind::Accepted,
            "REJECTED" => VenueReportKind::Rejected,
            "PARTIALLY_FILLED" => VenueReportKind::PartiallyFilled,
            "FILLED" => VenueReportKind::Filled,
            "CANCELED" => VenueReportKind::Canceled,
            "EXPIRED" => VenueReportKind::Expired,
            "UNKNOWN" => VenueReportKind::Unknown,
            other => return Err(EconError::InvalidInput(format!("unknown venue report {other}"))),
        })
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            VenueReportKind::Rejected | VenueReportKind::FilledCumulative
                | VenueReportKind::Filled
                | VenueReportKind::Canceled
                | VenueReportKind::Expired
        )
    }
}

/// Finalized Polygon receipt coordinates. The native trade id still binds the
/// transaction and log. The block hash checks consistency at a shared height.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaimPosition {
    pub height: u64,
    pub log_index: u64,
    pub block_hash: Digest,
}

impl ClaimPosition {
    pub fn validate(&self, native_trade_id: &str) -> Result<()> {
        let invalid = || EconError::InvalidInput("invalid Polygon fill position".into());
        let (tx, index) = native_trade_id.strip_prefix("137:0x")
            .and_then(|id| id.split_once(':')).ok_or_else(invalid)?;
        if self.height == 0 || self.block_hash == Digest::ZERO
            || tx.len() != 64 || !tx.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            || tx.bytes().all(|b| b == b'0') || index != self.log_index.to_string()
        {
            return Err(invalid());
        }
        Ok(())
    }

    // Keep full unsigned range and omit the field entirely on legacy rows.
    fn to_json(self) -> Json {
        Json::object()
            .set("height", Json::str(self.height.to_string()))
            .set("log_index", Json::str(self.log_index.to_string()))
            .set("block_hash", Json::str(self.block_hash.hex()))
    }

    pub(crate) fn attach(row: Json, position: Option<Self>) -> Json {
        match position {
            Some(position) => row.set("claim_position_v1", position.to_json()),
            None => row,
        }
    }

    pub(crate) fn read(row: &Json) -> Result<Option<Self>> {
        let Some(value) = row.get("claim_position_v1") else { return Ok(None) };
        let invalid = || EconError::InvalidJson("invalid claim_position_v1".into());
        let hash = value.str_field("block_hash")?;
        if !hash.is_ascii() { return Err(invalid()); }
        let position = Self {
            height: value.str_field("height")?.parse().map_err(|_| invalid())?,
            log_index: value.str_field("log_index")?.parse().map_err(|_| invalid())?,
            block_hash: Digest::parse_hex(hash)?,
        };
        position.validate(row.str_field("native_trade_id")?)?;
        if position.to_json() != *value { return Err(invalid()); }
        Ok(Some(position))
    }
}

/// Venue report (execution fact). Fill fields are only meaningful for fill kinds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VenueReport {
    pub claim_position: Option<ClaimPosition>,
    /// Authoritative gross collateral amount when a venue reports base and quote independently.
    pub gross_quote: Option<Cash>,
    pub venue: VenueId,
    pub account: AccountId,
    pub instrument: InstrumentId,
    pub venue_order_id: String,
    pub client_order_id: String,
    pub native_trade_id: Option<String>,
    pub kind: VenueReportKind,
    pub qty: Qty,
    pub price: Price,
    pub fee: Cash,
    pub fee_asset: AssetId,
    pub time: LogicalTime,
    pub provenance: String,
}


impl VenueReport {
    /// Transport receipt times and provenance may differ for the same native fill.
    pub(crate) fn same_fill_economics(&self, other: &Self) -> bool {
        self.venue == other.venue && self.account == other.account && self.instrument == other.instrument
            && self.native_trade_id == other.native_trade_id && self.client_order_id == other.client_order_id
            && self.claim_position == other.claim_position
            && self.venue_order_id == other.venue_order_id && self.qty == other.qty && self.price == other.price
            && self.fee == other.fee && self.fee_asset == other.fee_asset
            && matches!(other.kind,VenueReportKind::PartiallyFilled | VenueReportKind::Filled)
    }
    pub fn to_json(&self) -> Json {
        let row = match self.gross_quote {
            Some(amount) => Json::object().set("gross_quote",cash_json(amount)),
            None => Json::object(),
        };
        ClaimPosition::attach(row, self.claim_position)
            .set("schema", Json::str("myrmeon-venue-report/1"))
            .set("venue", Json::str(self.venue.as_str()))
            .set("instrument", Json::str(self.instrument.as_str()))
            .set("account", Json::str(self.account.as_str()))
            .set("instrument", Json::str(self.instrument.as_str()))
            .set("venue_order_id", Json::str(self.venue_order_id.clone()))
            .set("client_order_id", Json::str(self.client_order_id.clone()))
            .set(
                "native_trade_id",
                match &self.native_trade_id {
                    Some(v) => Json::str(v.clone()),
                    None => Json::Null,
                },
            )
            .set("kind", Json::str(self.kind.as_str()))
            .set("qty", qty_json(self.qty))
            .set("price", price_json(self.price))
            .set("fee", cash_json(self.fee))
            .set("fee_asset", Json::str(self.fee_asset.as_str()))
            .set("time", logical_time_json(&self.time))
            .set("provenance", Json::str(self.provenance.clone()))
    }

    pub fn report_digest(&self) -> Digest {
        Digest::of_json(&self.to_json())
    }

    pub fn from_json(value: &Json) -> Result<VenueReport> {
        let claim_position = ClaimPosition::read(value)?;
        let kind = VenueReportKind::parse(value.str_field("kind")?)?;
        if claim_position.is_some() && (value.str_field("venue")? != "polymarket"
            || !matches!(kind, VenueReportKind::PartiallyFilled | VenueReportKind::Filled))
        {
            return Err(EconError::InvalidJson("position outside a Polymarket fill".into()));
        }
        Ok(VenueReport {
            claim_position,
            gross_quote: value.get("gross_quote").map(|_|cash_field(value,"gross_quote")).transpose()?,
            venue: VenueId::new(value.str_field("venue")?)?,
            account: AccountId::new(value.str_field("account")?)?,
            instrument: InstrumentId::new(value.str_field("instrument")?)?,
            venue_order_id: value.str_field("venue_order_id")?.to_string(),
            client_order_id: value.str_field("client_order_id")?.to_string(),
            native_trade_id: opt_str_field(value, "native_trade_id")?,
            kind,
            qty: qty_field(value, "qty")?,
            price: price_field(value, "price")?,
            fee: cash_field(value, "fee")?,
            fee_asset: AssetId::new(value.str_field("fee_asset")?)?,
            time: logical_time_from(
                value
                    .get("time")
                    .ok_or_else(|| EconError::InvalidJson("missing time".into()))?,
            )?,
            provenance: value.str_field("provenance")?.to_string(),
        })
    }
}

/// Journal acknowledgement with independent P/R/D watermarks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalAck {
    pub session_id: String,
    pub stream_id: String,
    pub epoch: u64,
    pub received_prefix: u64,
    pub durable_prefix: u64,
    pub verified_digest: Digest,
}

impl JournalAck {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-journal-ack/1"))
            .set("session_id", Json::str(self.session_id.clone()))
            .set("stream_id", Json::str(self.stream_id.clone()))
            .set("epoch", Json::int(self.epoch as i64))
            .set("received_prefix", Json::int(self.received_prefix as i64))
            .set("durable_prefix", Json::int(self.durable_prefix as i64))
            .set("verified_digest", Json::str(self.verified_digest.hex()))
    }

    pub fn from_json(value: &Json) -> Result<JournalAck> {
        Ok(JournalAck {
            session_id: value.str_field("session_id")?.to_string(),
            stream_id: value.str_field("stream_id")?.to_string(),
            epoch: value.int_field("epoch")? as u64,
            received_prefix: value.int_field("received_prefix")? as u64,
            durable_prefix: value.int_field("durable_prefix")? as u64,
            verified_digest: digest_field(value, "verified_digest")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlAction {
    Stop {
        scope: ScopeId,
        reason: String,
    },
    RequestRecovery {
        scope: ScopeId,
        approval_ref: Option<String>,
    },
    RequestModeStart {
        scope: ScopeId,
        approval_ref: Option<String>,
    },
    Status,
}

impl ControlAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            ControlAction::Stop { .. } => "STOP",
            ControlAction::RequestRecovery { .. } => "REQUEST_RECOVERY",
            ControlAction::RequestModeStart { .. } => "REQUEST_MODE_START",
            ControlAction::Status => "STATUS",
        }
    }

    pub fn to_json(&self) -> Json {
        match self {
            ControlAction::Stop { scope, reason } => Json::object()
                .set("action", Json::str("STOP"))
                .set("scope", Json::str(scope.as_str()))
                .set("reason", Json::str(reason.clone())),
            ControlAction::RequestRecovery { scope, approval_ref } => Json::object()
                .set("action", Json::str("REQUEST_RECOVERY"))
                .set("scope", Json::str(scope.as_str()))
                .set(
                    "approval_ref",
                    match approval_ref {
                        Some(v) => Json::str(v.clone()),
                        None => Json::Null,
                    },
                ),
            ControlAction::RequestModeStart { scope, approval_ref } => Json::object()
                .set("action", Json::str("REQUEST_MODE_START"))
                .set("scope", Json::str(scope.as_str()))
                .set(
                    "approval_ref",
                    match approval_ref {
                        Some(v) => Json::str(v.clone()),
                        None => Json::Null,
                    },
                ),
            ControlAction::Status => Json::object().set("action", Json::str("STATUS")),
        }
    }

    pub fn from_json(value: &Json) -> Result<ControlAction> {
        match value.str_field("action")? {
            "STOP" => Ok(ControlAction::Stop {
                scope: ScopeId::new(value.str_field("scope")?)?,
                reason: value.str_field("reason")?.to_string(),
            }),
            "REQUEST_RECOVERY" => Ok(ControlAction::RequestRecovery {
                scope: ScopeId::new(value.str_field("scope")?)?,
                approval_ref: opt_str_field(value, "approval_ref")?,
            }),
            "REQUEST_MODE_START" => Ok(ControlAction::RequestModeStart {
                scope: ScopeId::new(value.str_field("scope")?)?,
                approval_ref: opt_str_field(value, "approval_ref")?,
            }),
            "STATUS" => Ok(ControlAction::Status),
            other => Err(EconError::InvalidInput(format!("unknown control action {other}"))),
        }
    }
}

/// Management command. It never appears in the hot order path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlCommand {
    pub principal: String,
    pub command_id: String,
    pub mode: Mode,
    pub scope: ScopeId,
    pub expected_revision: u64,
    pub approval_ref: Option<String>,
    pub action: ControlAction,
    pub payload_digest: Digest,
}

impl ControlCommand {
    pub fn new(
        principal: impl Into<String>,
        command_id: impl Into<String>,
        mode: Mode,
        scope: ScopeId,
        expected_revision: u64,
        approval_ref: Option<String>,
        action: ControlAction,
    ) -> Result<ControlCommand> {
        let principal = principal.into();
        let command_id = command_id.into();
        if principal.is_empty() || command_id.is_empty() {
            return Err(EconError::InvalidInput(
                "principal and command_id are required".into(),
            ));
        }
        let payload_digest = Digest::of_json(&action.to_json());
        Ok(ControlCommand {
            principal,
            command_id,
            mode,
            scope,
            expected_revision,
            approval_ref,
            action,
            payload_digest,
        })
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-control-command/1"))
            .set("principal", Json::str(self.principal.clone()))
            .set("command_id", Json::str(self.command_id.clone()))
            .set("mode", Json::str(self.mode.as_str()))
            .set("scope", Json::str(self.scope.as_str()))
            .set("expected_revision", Json::int(self.expected_revision as i64))
            .set(
                "approval_ref",
                match &self.approval_ref {
                    Some(v) => Json::str(v.clone()),
                    None => Json::Null,
                },
            )
            .set("action", self.action.to_json())
            .set("payload_digest", Json::str(self.payload_digest.hex()))
    }

    pub fn from_json(value: &Json) -> Result<ControlCommand> {
        Ok(ControlCommand {
            principal: value.str_field("principal")?.to_string(),
            command_id: value.str_field("command_id")?.to_string(),
            mode: Mode::parse(value.str_field("mode")?)?,
            scope: ScopeId::new(value.str_field("scope")?)?,
            expected_revision: value.int_field("expected_revision")? as u64,
            approval_ref: opt_str_field(value, "approval_ref")?,
            action: ControlAction::from_json(
                value
                    .get("action")
                    .ok_or_else(|| EconError::InvalidJson("missing action".into()))?,
            )?,
            payload_digest: digest_field(value, "payload_digest")?,
        })
    }
}

/// Management job receipt; idempotent per command id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobReceipt {
    pub job_id: String,
    pub mode: Mode,
    pub command_id: String,
    pub status: String,
    pub artifact_refs: Vec<String>,
    pub error_or_unknown: Option<String>,
}

impl JobReceipt {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-job-receipt/1"))
            .set("job_id", Json::str(self.job_id.clone()))
            .set("mode", Json::str(self.mode.as_str()))
            .set("command_id", Json::str(self.command_id.clone()))
            .set("status", Json::str(self.status.clone()))
            .set(
                "artifact_refs",
                Json::array(
                    self.artifact_refs
                        .iter()
                        .map(|r| Json::str(r.clone()))
                        .collect(),
                ),
            )
            .set(
                "error_or_unknown",
                match &self.error_or_unknown {
                    Some(v) => Json::str(v.clone()),
                    None => Json::Null,
                },
            )
    }

    pub fn from_json(value: &Json) -> Result<JobReceipt> {
        let artifacts = value
            .get("artifact_refs")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing artifact_refs".into()))?;
        Ok(JobReceipt {
            job_id: value.str_field("job_id")?.to_string(),
            mode: Mode::parse(value.str_field("mode")?)?,
            command_id: value.str_field("command_id")?.to_string(),
            status: value.str_field("status")?.to_string(),
            artifact_refs: artifacts
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(|s| s.to_string())
                        .ok_or_else(|| EconError::InvalidJson("artifact ref not string".into()))
                })
                .collect::<Result<_>>()?,
            error_or_unknown: opt_str_field(value, "error_or_unknown")?,
        })
    }
}

/// Run namespace: immutable per run, never an auth generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunNamespace {
    pub mode: Mode,
    pub logical_run_id: LogicalRunId,
    pub actual_account_or_sim_id: AccountId,
    pub risk_domain_id: RiskDomainId,
    pub contract_revision: String,
}

impl RunNamespace {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-run-namespace/1"))
            .set("mode", Json::str(self.mode.as_str()))
            .set("logical_run_id", Json::str(self.logical_run_id.as_str()))
            .set(
                "actual_account_or_sim_id",
                Json::str(self.actual_account_or_sim_id.as_str()),
            )
            .set("risk_domain_id", Json::str(self.risk_domain_id.as_str()))
            .set("contract_revision", Json::str(self.contract_revision.clone()))
    }
}

/// Domain identity and ownership metadata used by install and journal streams.
/// Trusted fee funding basis. A third-asset bound is an absolute amount in
/// that asset per order; a quote FX rate is never inferred.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SpotFeePolicy {
    #[default]
    Quote,
    Base,
    Third {
        asset: AssetId,
        max_per_order: Cash,
    },
}
impl SpotFeePolicy {
    /// The service historically stores this policy in the domain, while replay
    /// and venue configs store it at the top level. Check both when supplied.
    pub fn from_config(config: &Json) -> Result<Self> {
        let top = config.get("spot_fees");
        let domain = config.get("domain").and_then(|row| row.get("spot_fees"));
        let policy = Self::read(top.or(domain))?;
        if top.is_some() && domain.is_some() && policy != Self::read(domain)? {
            return Err(EconError::InvalidInput("contradictory fee currency policies".into()));
        }
        Ok(policy)
    }

    pub fn read(value: Option<&Json>) -> Result<Self> {
        let Some(v) = value else {
            return Ok(Self::Quote);
        };
        match v.str_field("basis")? {
            "QUOTE" => Ok(Self::Quote),
            "BASE" => Ok(Self::Base),
            "THIRD" => {
                let limit = cash_field(v, "max_per_order")?;
                if !limit.is_positive() {
                    return Err(EconError::InvalidInput(
                        "missing third-asset fee bound".into(),
                    ));
                }
                Ok(Self::Third {
                    asset: AssetId::new(v.str_field("asset")?)?,
                    max_per_order: limit,
                })
            }
            _ => Err(EconError::Unsupported("spot fee funding basis")),
        }
    }
    pub fn add_to(&self, row: Json) -> Json {
        match self {
            Self::Quote => row,
            Self::Base => row.set("spot_fees", Json::object().set("basis", Json::str("BASE"))),
            Self::Third {
                asset,
                max_per_order,
            } => row.set(
                "spot_fees",
                Json::object()
                    .set("basis", Json::str("THIRD"))
                    .set("asset", Json::str(asset.as_str()))
                    .set("max_per_order", cash_json(*max_per_order)),
            ),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainDescriptor {
    pub spot_fees: SpotFeePolicy,
    pub domain_id: DomainId,
    pub risk_domain: RiskDomainId,
    pub mode: Mode,
    pub product: Product,
    pub venue: VenueId,
    pub instrument: InstrumentId,
    pub account: AccountId,
    pub settlement_assets: Vec<AssetId>,
    pub contract_revision: String,
    pub stream_epoch: u64,
}

impl DomainDescriptor {
    pub fn to_json(&self) -> Json {
        self.spot_fees
            .add_to(Json::object())
            .set("schema", Json::str("myrmeon-domain-descriptor/1"))
            .set("domain_id", Json::str(self.domain_id.as_str()))
            .set("risk_domain", Json::str(self.risk_domain.as_str()))
            .set("mode", Json::str(self.mode.as_str()))
            .set("product", Json::str(self.product.as_str()))
            .set("venue", Json::str(self.venue.as_str()))
            .set("instrument", Json::str(self.instrument.as_str()))
            .set("account", Json::str(self.account.as_str()))
            .set(
                "settlement_assets",
                Json::array(
                    self.settlement_assets
                        .iter()
                        .map(|a| Json::str(a.as_str()))
                        .collect(),
                ),
            )
            .set(
                "contract_revision",
                Json::str(self.contract_revision.clone()),
            )
            .set("stream_epoch", Json::int(self.stream_epoch as i64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest(byte: u8) -> Digest {
        Digest::from_bytes([byte; 32])
    }

    #[test]
    fn market_cut_validation() {
        let cut = MarketCut {
            venue: VenueId::new("sim").unwrap(),
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            cut_ref: ExactCutRef {
                scope: ScopeId::new("sim-BTCUSDT").unwrap(),
                source_generation: 1,
                apply_sequence: 7,
                source_identity: "sim:1:7".into(),
                schedule_digest: digest(1),
                rules_version: "rules-1".into(),
                occurred_at_ns: Some(10),
                received_at_ns: 11,
                available_at_ns: 12,
                logical_time: LogicalTime::new(TimelineId::new("tl").unwrap(), 10),
                original_deadline_ns: 1000,
            },
            bids: vec![Level {
                price: Price::parse("100").unwrap(),
                qty: Qty::parse("1").unwrap(),
            }],
            asks: vec![Level {
                price: Price::parse("101").unwrap(),
                qty: Qty::parse("1").unwrap(),
            }],
            last_price: Some(Price::parse("100.5").unwrap()),
        };
        cut.validate().unwrap();
        let encoded = cut.to_json();
        let decoded = MarketCut::from_json(&encoded).unwrap();
        assert_eq!(decoded, cut);
        assert_eq!(decoded.cut_ref.digest(), cut.cut_ref.digest());
    }

    #[test]
    fn domain_event_roundtrip_and_tamper_detection() {
        let event = DomainEvent::issue(
            RiskDomainId::new("dom-1").unwrap(),
            1,
            42,
            DomainEventType::FillApplied,
            Json::object().set("qty", Json::str("1.5")),
            Some(LogicalOrderId(digest(9))),
            Some(SendAttemptId(digest(8))),
            Some(digest(7)),
            Some(StrategyId::new("s1").unwrap()),
            LogicalRunId::new("run-1").unwrap(),
            3,
            5,
            vec![digest(6)],
            LogicalTime::new(TimelineId::new("tl").unwrap(), 100),
            MonoTime::new("boot", 200),
            "core",
        );
        let encoded = event.to_json();
        let decoded = DomainEvent::from_json(&encoded).unwrap();
        assert_eq!(decoded.event_id, event.event_id);
        let mut tampered = encoded.clone();
        if let Json::Object(ref mut map) = tampered {
            map.insert("sequence".into(), Json::int(43));
        }
        assert!(DomainEvent::from_json(&tampered).is_err());
    }

    #[test]
    fn disposition_and_receipt_roundtrip() {
        let receipt = DecisionReceipt {
            decision_key: "abc".into(),
            disposition: Disposition::Rejected {
                code: "RISK_LIMIT".into(),
            },
            accepted_cursor: 3,
            economic_revision: 9,
            order_refs: vec![],
        };
        let decoded = DecisionReceipt::from_json(&receipt.to_json()).unwrap();
        assert_eq!(decoded, receipt);
    }

    #[test]
    fn control_command_roundtrip() {
        let cmd = ControlCommand::new(
            "parent",
            "cmd-1",
            Mode::Paper,
            ScopeId::new("sim-BTCUSDT").unwrap(),
            4,
            None,
            ControlAction::Stop {
                scope: ScopeId::new("sim-BTCUSDT").unwrap(),
                reason: "operator".into(),
            },
        )
        .unwrap();
        let decoded = ControlCommand::from_json(&cmd.to_json()).unwrap();
        assert_eq!(decoded, cmd);
    }

    #[test]
    fn transport_fact_roundtrip() {
        let fact = TransportFact {
            writer_id: "gw-1".into(),
            writer_sequence: 7,
            attempt_id: SendAttemptId(digest(1)),
            logical_order_id: LogicalOrderId(digest(2)),
            kind: TransportKind::HandedOff,
            wire_digest: digest(3),
            clock: MonoTime::new("boot", 1000),
            causal_ref: Some(digest(4)),
        };
        assert_eq!(
            TransportFact::from_json(&fact.to_json()).unwrap(),
            fact
        );
    }
}
