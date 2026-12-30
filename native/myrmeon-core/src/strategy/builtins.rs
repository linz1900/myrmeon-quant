//! Statically registered built-in calculation components (supplement MC/1, MC-03).
//!
//! Every component here is a pure, side-effect-free local computation over typed
//! market facts. Registration is a reviewed source change in [`registry`]; there is no
//! dynamic loading, no shared indicator service and no per-strategy shared state.
//!
//! Financial semantics are declared, not invented:
//! * raw source fields keep the b13 L1 book feature domain (`best_bid`, `best_ask`,
//!   `mid`, `spread`, depth sums, `imbalance`) with exact fixed-point arithmetic in the
//!   candidate numeric context `exact-fixed-1e-8`; missing values stay `UNKNOWN` and are
//!   never defaulted to zero.
//! * `legacy_n_ema@1` preserves the old candidate `prev + (price - prev) / N` integer
//!   truncation semantics only as an explicit legacy component/version.
//! * `ema.standard@1` is a separate version: `alpha = 2 / (N + 1)`, first valid sample
//!   seeds the average, `READY` only after `N` valid samples, integer arithmetic with
//!   round-half-even at the declared 8-digit output precision.
//! * `spread@1` / `spread_ratio@1` / `funding_rate@1` implement the supplement's
//!   minimal cross-source composition examples.

use crate::component::{
    CalculationComponent, ComponentDescriptor, ComponentFactory, ComponentInput,
    ComponentInstance, ComponentRegistry, ComponentUnit, ComponentValue, InputPortSpec,
    InputSource, SourceVersion, ValueState,
};
use crate::error::{EconError, Result};
use crate::fixed::{Cash, SCALE};
use crate::ids::{Digest, Side};
use crate::json::Json;
use crate::event::{Level, MAX_CUT_DEPTH};
use crate::market::{ChannelKind, MarketPayload, NormalizedMarketEvent, QualityStatus};
use std::collections::BTreeMap;

/// Fixed-point scale used by every built-in numeric output (1e-8, candidate
/// `exact-fixed-1e-8` numeric context).
pub const BUILTIN_VALUE_SCALE: i128 = SCALE;

/// Raw field names this static registry knows how to read from typed payloads.
pub const KNOWN_FIELDS: &[&str] = &[
    "best_bid",
    "best_ask",
    "best_bid_qty",
    "best_ask_qty",
    "book_valid",
    "mid",
    "spread",
    "bid_depth",
    "ask_depth",
    "imbalance",
    "last_trade_price",
    "trade_qty",
    "aggregate_trade_qty",
    "trade_notional",
    "trade_side",
    "aggressor_side",
    "close",
    "volume",
    "mark_price",
    "index_price",
    "funding_rate",
    "open_interest",
];

const BOOK_CHANNELS: &[ChannelKind] = &[ChannelKind::BookSnapshot, ChannelKind::BookDelta];
const TRADE_CHANNELS: &[ChannelKind] = &[ChannelKind::Trade, ChannelKind::IndividualTrade];

fn book_level(field: &str) -> Option<(bool, bool, usize)> {
    let (side, rest) = field.split_once('_')?;
    let bid = match side { "bid" => true, "ask" => false, _ => return None };
    let (metric, index) = rest.split_once('_')?;
    let price = match metric { "price" => true, "qty" => false, _ => return None };
    let level = index.parse::<usize>().ok()?;
    (level.to_string() == index && (1..=MAX_CUT_DEPTH).contains(&level)).then_some((bid, price, level))
}

pub fn raw_fields() -> impl Iterator<Item = String> {
    KNOWN_FIELDS.iter().map(|name| (*name).to_string()).chain(
        ["bid_price", "ask_price", "bid_qty", "ask_qty"].into_iter()
            .flat_map(|metric| (1..=MAX_CUT_DEPTH).map(move |level| format!("{metric}_{level}"))),
    )
}

pub fn required_book_depth(field: &str) -> u32 {
    book_level(field).map_or(0, |(_, _, level)| level as u32)
}

/// Unit of a raw typed field; unknown field names are rejected at install time.
pub fn field_unit(field: &str) -> Option<ComponentUnit> {
    if field.starts_with("custom.") {
        return match crate::market::custom::kind(field)? {
            "integer" => Some(ComponentUnit::Count),
            "decimal" | "boolean" => Some(ComponentUnit::Ratio),
            _ => None,
        };
    }
    Some(match field {
        "best_bid" | "best_ask" | "mid" | "spread" | "last_trade_price" | "close"
        | "mark_price" | "index_price" => ComponentUnit::Price,
        "best_bid_qty" | "best_ask_qty" | "bid_depth" | "ask_depth" | "volume" | "trade_qty" | "aggregate_trade_qty" | "open_interest" => ComponentUnit::Quantity,
        "imbalance" | "book_valid" | "trade_side" | "aggressor_side" => ComponentUnit::Ratio,
        "trade_notional" => ComponentUnit::Cash,
        "funding_rate" => ComponentUnit::Rate,
        _ => if book_level(field)?.1 { ComponentUnit::Price } else { ComponentUnit::Quantity },
    })
}

/// Declared update channels for a raw field.
pub fn field_channels(field: &str) -> &'static [ChannelKind] {
    if field.starts_with("custom.") && field_unit(field).is_some() {
        return &[ChannelKind::Custom];
    }
    match field {
        "best_bid" | "best_ask" | "mid" | "spread" =>
            &[ChannelKind::BookSnapshot, ChannelKind::BookDelta, ChannelKind::Quote],
        "best_bid_qty" | "best_ask_qty" | "bid_depth" | "ask_depth" | "imbalance" | "book_valid" => BOOK_CHANNELS,
        "last_trade_price" | "trade_qty" | "trade_notional" | "trade_side" | "aggressor_side" => TRADE_CHANNELS,
        "aggregate_trade_qty" => &[ChannelKind::Trade],
        "close" | "volume" => &[ChannelKind::Observation],
        "mark_price" => &[ChannelKind::PerpMark],
        "index_price" => &[ChannelKind::PerpIndex],
        "funding_rate" => &[ChannelKind::PerpFunding],
        "open_interest" => &[ChannelKind::PerpOpenInterest],
        _ if book_level(field).is_some() => BOOK_CHANNELS,
        _ => &[],
    }
}

/// Channels a raw field can be read from (used to validate source bindings).
pub fn field_channel(field: &str) -> Option<ChannelKind> {
    field_channels(field).first().copied()
}

/// Deterministic round-half-even division (the declared output rounding rule).
/// `denominator` must be positive; returns `None` on overflow.
pub fn div_round_half_even(numerator: i128, denominator: i128) -> Option<i128> {
    if denominator <= 0 {
        return None;
    }
    let quotient = numerator / denominator;
    let remainder = numerator % denominator;
    let twice = remainder.abs().checked_mul(2)?;
    let away = if remainder < 0 { -1 } else { 1 };
    if twice > denominator {
        quotient.checked_add(away)
    } else if twice < denominator {
        Some(quotient)
    } else if quotient % 2 == 0 {
        Some(quotient)
    } else {
        quotient.checked_add(away)
    }
}

fn book_best_bid(event: &NormalizedMarketEvent) -> Option<i128> {
    match &event.payload {
        MarketPayload::Quote { bid, .. } => bid.map(|p| p.raw() as i128),
        payload => payload.absolute_book()?.0.first().map(|l| l.price.raw() as i128),
    }
}

fn book_best_ask(event: &NormalizedMarketEvent) -> Option<i128> {
    match &event.payload {
        MarketPayload::Quote { ask, .. } => ask.map(|p| p.raw() as i128),
        payload => payload.absolute_book()?.1.first().map(|l| l.price.raw() as i128),
    }
}

fn depth_sum(event: &NormalizedMarketEvent, bid_side: bool, depth: u32) -> Option<i128> {
    let (bids, asks) = event.payload.absolute_book()?;
    let levels = if bid_side { bids } else { asks };
    levels.get(..depth.max(1) as usize)?.iter()
        .try_fold(0i128, |sum, level| sum.checked_add(i128::from(level.qty.raw())))
}

fn level_at(event: &NormalizedMarketEvent, bid: bool, level: usize) -> Option<&Level> {
    let (bids, asks) = event.payload.absolute_book()?;
    (if bid { bids } else { asks }).get(level - 1)
}

fn signed_side(side: Side) -> i128 {
    match side { Side::Buy => SCALE, Side::Sell => -SCALE }
}

fn quote_mid(event: &NormalizedMarketEvent) -> Option<i128> {
    let bid = book_best_bid(event)?;
    let ask = book_best_ask(event)?;
    div_round_half_even(bid.checked_add(ask)?, 2)
}

/// Typed raw field value from a normalized event payload. `None` means the value is
/// absent from this payload (UNKNOWN), never zero.
pub fn field_value(event: &NormalizedMarketEvent, field: &str) -> Option<i128> {
    field_value_with_depth(event, field, 1)
}

pub fn field_value_with_depth(
    event: &NormalizedMarketEvent,
    field: &str,
    depth: u32,
) -> Option<i128> {
    if let MarketPayload::Custom(fields) = &event.payload {
        return (event.continuity.status == QualityStatus::Complete).then(|| fields.scalar(field)).flatten();
    }
    if field == "book_valid" && matches!(event.payload, MarketPayload::Book { .. }) {
        return Some(if event.continuity.status == QualityStatus::Complete
            && event.payload.absolute_book().is_some_and(|(bids, asks)| !bids.is_empty() && !asks.is_empty())
        { SCALE } else { 0 });
    }
    match field {
        "best_bid" => book_best_bid(event),
        "best_ask" => book_best_ask(event),
        "best_bid_qty" => Some(level_at(event, true, 1)?.qty.raw() as i128),
        "best_ask_qty" => Some(level_at(event, false, 1)?.qty.raw() as i128),
        "mid" => quote_mid(event),
        "spread" => {
            let bid = book_best_bid(event)?;
            let ask = book_best_ask(event)?;
            ask.checked_sub(bid)
        }
        "bid_depth" => depth_sum(event, true, depth),
        "ask_depth" => depth_sum(event, false, depth),
        "imbalance" => {
            let bid = depth_sum(event, true, depth)?;
            let ask = depth_sum(event, false, depth)?;
            let total = bid.checked_add(ask)?;
            if total == 0 {
                return None;
            }
            div_round_half_even(bid.checked_sub(ask)?.checked_mul(SCALE)?, total)
        }
        "last_trade_price" => Some(event.payload.trade_values()?.0.raw() as i128),
        "trade_qty" => Some(event.payload.trade_values()?.1.raw() as i128),
        "trade_notional" => {
            let (price, qty, _) = event.payload.trade_values()?;
            div_round_half_even(i128::from(price.raw()) * i128::from(qty.raw()), SCALE)
        }
        "trade_side" => event.payload.trade_values()?.2.map(signed_side),
        "aggressor_side" => event.aggressor_side().map(signed_side),
        "aggregate_trade_qty" => match &event.payload {
            MarketPayload::AggregateTrade { qty, .. } => Some(qty.raw() as i128),
            _ => None,
        },
        "close" => match &event.payload {
            MarketPayload::Observation { close, .. } => Some(close.raw() as i128),
            _ => None,
        },
        "volume" => match &event.payload {
            MarketPayload::Observation { volume, .. } => volume.map(|q| q.raw() as i128),
            _ => None,
        },
        "mark_price" => match &event.payload {
            MarketPayload::PerpMark { price } => Some(price.raw() as i128),
            _ => None,
        },
        "index_price" => match &event.payload {
            MarketPayload::PerpIndex { price } => Some(price.raw() as i128),
            _ => None,
        },
        "funding_rate" => match &event.payload {
            MarketPayload::PerpFunding { rate, .. } => Some(rate.raw() as i128),
            _ => None,
        },
        "open_interest" => match &event.payload {
            MarketPayload::PerpOpenInterest { qty } => Some(qty.raw() as i128),
            _ => None,
        },
        _ => {
            let (bid, price, level) = book_level(field)?;
            let entry = level_at(event, bid, level)?;
            Some(if price { entry.price.raw() as i128 } else { entry.qty.raw() as i128 })
        }
    }
}

/// Declared parameter helpers.
fn int_parameter(instance: &ComponentInstance, name: &str, default: Option<i64>) -> Result<i64> {
    match instance.parameters.get(name) {
        Some(Json::Int(value)) => Ok(*value),
        Some(Json::Str(text)) => text
            .parse::<i64>()
            .map_err(|_| EconError::InvalidInput(format!("parameter {name} is not an integer"))),
        Some(_) => Err(EconError::InvalidInput(format!(
            "parameter {name} must be an integer"
        ))),
        None => default.ok_or_else(|| EconError::InvalidInput(format!("missing parameter {name}"))),
    }
}

fn string_parameter(instance: &ComponentInstance, name: &str) -> Result<String> {
    instance
        .parameters
        .get(name)
        .and_then(Json::as_str)
        .map(str::to_string)
        .ok_or_else(|| EconError::InvalidInput(format!("missing parameter {name}")))
}

/// Narrow a component's declared update channels from its actually bound source fields.
///
/// A component instance whose input is bound to a concrete source field only updates on
/// the channels that field can be read from (e.g. `last_trade_price` -> TRADE). This is
/// how "an unrelated depth update must not update the trade EMA" is enforced without any
/// per-event registry scan: the compiled plan skips the instance entirely.
fn narrow_channels(
    base: &[ChannelKind],
    ports: &BTreeMap<String, ResolvedPort>,
) -> Vec<ChannelKind> {
    let mut channels: Vec<ChannelKind> = Vec::new();
    let mut saw_source_field = false;
    let mut saw_upstream = false;
    for port in ports.values() {
        match &port.source {
            InputSource::SourceField { field, .. } => {
                saw_source_field = true;
                for channel in field_channels(field) {
                    if !channels.contains(channel) {
                        channels.push(*channel);
                    }
                }
            }
            InputSource::Upstream { .. } => saw_upstream = true,
        }
    }
    if saw_upstream || !saw_source_field || channels.is_empty() {
        return base.to_vec();
    }
    // Keep the intersection with the component's semantic channel domain as a safety net.
    let narrowed: Vec<ChannelKind> = channels
        .into_iter()
        .filter(|channel| base.contains(channel))
        .collect();
    if narrowed.is_empty() {
        base.to_vec()
    } else {
        narrowed
    }
}

/// One resolved input port of a component instance.
#[derive(Debug, Clone)]
struct ResolvedPort {
    source: InputSource,
}

fn resolve_ports(
    instance: &ComponentInstance,
    descriptor: &ComponentDescriptor,
) -> Result<BTreeMap<String, ResolvedPort>> {
    let mut ports: BTreeMap<String, ResolvedPort> = BTreeMap::new();
    for binding in &instance.inputs {
        if ports.contains_key(&binding.port) {
            return Err(EconError::DuplicateConflict {
                key: format!("component input port {}", binding.port),
            });
        }
        let spec = descriptor
            .input_ports
            .iter()
            .find(|port| port.name == binding.port)
            .ok_or_else(|| {
                EconError::InvalidInput(format!(
                    "component {} has no input port {}",
                    instance.component_id, binding.port
                ))
            })?;
        let unit = match &binding.source {
            InputSource::SourceField { alias, field } => {
                if alias.is_empty() {
                    return Err(EconError::InvalidInput("empty source alias".into()));
                }
                field_unit(field).ok_or_else(|| {
                    EconError::Unsupported("unknown raw market field for component input")
                })?
            }
            InputSource::Upstream { instance_id, .. } => {
                if instance_id.is_empty() {
                    return Err(EconError::InvalidInput("empty upstream instance".into()));
                }
                // Upstream unit is validated at plan install against the producer descriptor;
                // the component itself only needs the declared port unit.
                spec.accepted_units
                    .first()
                    .copied()
                    .unwrap_or(ComponentUnit::Ratio)
            }
        };
        if !spec.accepted_units.is_empty() && !spec.accepted_units.contains(&unit) {
            return Err(EconError::InvalidInput(format!(
                "component input port {} does not accept unit {}",
                binding.port,
                unit.as_str()
            )));
        }
        ports.insert(binding.port.clone(), ResolvedPort { source: binding.source.clone() });
    }
    for spec in &descriptor.input_ports {
        if spec.required && !ports.contains_key(&spec.name) {
            return Err(EconError::InvalidInput(format!(
                "component input port {} is not bound",
                spec.name
            )));
        }
    }
    Ok(ports)
}

/// Resolve the numeric value of one bound input port from the current event or an
/// upstream component output. `Ok(None)` means the value is not currently available.
fn resolve_port(
    port: &ResolvedPort,
    event: &NormalizedMarketEvent,
    upstream: &BTreeMap<String, ComponentValue>,
    expected_unit: ComponentUnit,
) -> Result<Option<i128>> {
    match &port.source {
        InputSource::SourceField { alias, field } => {
            if event.binding.alias != *alias {
                return Ok(None);
            }
            Ok(field_value(event, field))
        }
        InputSource::Upstream { instance_id, .. } => {
            let Some(value) = upstream.get(instance_id) else {
                return Ok(None);
            };
            if value.state != ValueState::Ready || value.unit != expected_unit {
                return Ok(None);
            }
            Ok(value.numeric)
        }
    }
}

fn base_descriptor(
    component_id: &str,
    semantic_version: &str,
    implementation: &str,
    output_unit: ComponentUnit,
    input_ports: Vec<InputPortSpec>,
    update_channels: Vec<ChannelKind>,
    warmup_samples: u64,
    state_schema: &str,
) -> ComponentDescriptor {
    ComponentDescriptor {
        component_id: component_id.into(),
        semantic_version: semantic_version.into(),
        implementation_digest: Digest::of(implementation.as_bytes()),
        parameters_schema: Json::object(),
        input_ports,
        output_unit,
        output_precision_digits: 8,
        update_channels,
        warmup_samples,
        state_schema_version: state_schema.into(),
        restore_policy: "EXACT".into(),
        max_state_bytes: 1024,
        max_work_per_event: 32,
    }
}

fn ready_from<'a, I>(
    event: &NormalizedMarketEvent,
    numeric: i128,
    unit: ComponentUnit,
    upstream: I,
) -> ComponentValue
where
    I: IntoIterator<Item = &'a ComponentValue>,
{
    let mut value = ComponentValue::ready(numeric, unit, event);
    // Preserve ONLY the provenance of the instance's declared upstream dependencies so a
    // combined value can be freshness-checked against every source it actually depends on
    // (unrelated component values must never pollute this output's source versions).
    for dependency in upstream {
        if dependency.state == ValueState::Ready {
            for version in &dependency.source_versions {
                if !value.source_versions.iter().any(|existing| {
                    existing.alias == version.alias
                        && existing.source_generation == version.source_generation
                        && existing.source_sequence == version.source_sequence
                }) {
                    value.source_versions.push(version.clone());
                }
            }
        }
    }
    value
}

/// Declared upstream dependency values of a component instance (dependency-scoped, never
/// the whole compiled-plan value map).
fn declared_dependencies<'a>(
    ports: &'a BTreeMap<String, ResolvedPort>,
    upstream: &'a BTreeMap<String, ComponentValue>,
) -> impl Iterator<Item = &'a ComponentValue> + 'a {
    ports.values().filter_map(move |port| match &port.source {
        InputSource::Upstream { instance_id, .. } => upstream.get(instance_id),
        InputSource::SourceField { .. } => None,
    })
}

/// True when the event belongs to one of the instance's declared source-field inputs (or
/// the component has no source-field inputs at all). Same-channel events from another
/// source alias are not an update input and must never clobber the last value.
fn event_matches_declared_source(
    ports: &BTreeMap<String, ResolvedPort>,
    event: &NormalizedMarketEvent,
) -> bool {
    let mut has_source_field = false;
    let mut matched = false;
    for port in ports.values() {
        if let InputSource::SourceField { alias, .. } = &port.source {
            has_source_field = true;
            if *alias == event.binding.alias {
                matched = true;
            }
        }
    }
    !has_source_field || matched
}

fn unavailable(event: &NormalizedMarketEvent, unit: ComponentUnit, reason: &str) -> ComponentValue {
    ComponentValue {
        state: ValueState::Unknown,
        numeric: None,
        unit,
        cut_digest: event.digest(),
        source_versions: Vec::new(),
        available_at_ns: event.available_at_ns,
        reason: reason.to_string(),
    }
}

fn not_ready(event: &NormalizedMarketEvent, unit: ComponentUnit, reason: &str) -> ComponentValue {
    ComponentValue {
        state: ValueState::NotReady,
        numeric: None,
        unit,
        cut_digest: event.digest(),
        source_versions: Vec::new(),
        available_at_ns: event.available_at_ns,
        reason: reason.to_string(),
    }
}

fn invalid(event: &NormalizedMarketEvent, unit: ComponentUnit, reason: &str) -> ComponentValue {
    ComponentValue {
        state: ValueState::Invalid,
        numeric: None,
        unit,
        cut_digest: event.digest(),
        source_versions: Vec::new(),
        available_at_ns: event.available_at_ns,
        reason: reason.to_string(),
    }
}

fn canonical_int(value: i128) -> Json {
    Json::str(Cash(value).to_canonical())
}

fn parse_canonical_int(value: Option<&Json>, what: &str) -> Result<i128> {
    let text = value
        .and_then(Json::as_str)
        .ok_or_else(|| EconError::InvalidJson(format!("missing {what}")))?;
    Ok(Cash::parse(text)?.raw())
}

fn parse_samples(value: &Json) -> Result<u64> {
    Ok(value.int_field("samples")? as u64)
}

// ---------------------------------------------------------------------------
// raw_field@1
// ---------------------------------------------------------------------------

/// Typed raw field reader. The field and its channel are declared parameters; the
/// component itself performs no arithmetic beyond exposing the visible value.
struct RawFieldComponent {
    descriptor: ComponentDescriptor,
    field: String,
    depth: u32,
    instance_id: String,
}

struct RawFieldFactory;

pub(super) fn raw_field_depth(instance: &ComponentInstance) -> Result<u32> {
    u32::try_from(int_parameter(instance, "depth", Some(1))?)
        .ok().filter(|depth| *depth > 0)
        .ok_or_else(|| EconError::InvalidInput("raw_field depth must be a positive u32".into()))
}

impl RawFieldFactory {
    fn descriptor_for(instance: &ComponentInstance) -> Result<ComponentDescriptor> {
        let field = string_parameter(instance, "field")?;
        let unit = field_unit(&field).ok_or_else(|| {
            EconError::Unsupported("unknown raw field for raw_field@1")
        })?;
        let channels = field_channels(&field).to_vec();
        let mut descriptor = base_descriptor(
            "raw_field",
            "1",
            "myrmeon-core/strategy/builtins::raw_field@1",
            unit,
            Vec::new(),
            channels,
            0,
            "raw-field/1",
        );
        descriptor.parameters_schema = Json::object()
            .set("field", Json::str("string"))
            .set("depth", Json::str("optional integer >= 1"));
        Ok(descriptor)
    }
}

impl ComponentFactory for RawFieldFactory {
    fn current_image_suffices(&self) -> bool { true }
    fn descriptor(&self) -> ComponentDescriptor {
        base_descriptor(
            "raw_field",
            "1",
            "myrmeon-core/strategy/builtins::raw_field@1",
            ComponentUnit::InstanceDependent,
            vec![InputPortSpec {
                name: "in".into(), accepted_units: Vec::new(),
                required: false, accepted_channels: Vec::new(),
            }],
            vec![
                ChannelKind::BookSnapshot,
                ChannelKind::BookDelta,
                ChannelKind::Trade,
                ChannelKind::IndividualTrade,
                ChannelKind::Quote,
                ChannelKind::PerpMark,
                ChannelKind::PerpIndex,
                ChannelKind::PerpFunding,
                ChannelKind::PerpOpenInterest,
                ChannelKind::Observation,
            ],
            0,
            "raw-field/1",
        )
    }

    fn create(&self, instance: &ComponentInstance) -> Result<Box<dyn CalculationComponent>> {
        let descriptor = Self::descriptor_for(instance)?;
        let field = string_parameter(instance, "field")?;
        if instance.inputs.iter().any(|input| !matches!(&input.source,
            InputSource::SourceField { field: supplied, .. } if input.port == "in" && supplied == &field)) {
            return Err(EconError::InvalidInput("raw_field input must bind its declared field to a source".into()));
        }
        let depth = raw_field_depth(instance)?;
        Ok(Box::new(RawFieldComponent {
            descriptor,
            field,
            depth,
            instance_id: instance.instance_id.clone(),
        }))
    }
}

impl CalculationComponent for RawFieldComponent {
    fn instance_id(&self) -> &str {
        &self.instance_id
    }

    fn descriptor(&self) -> &ComponentDescriptor {
        &self.descriptor
    }

    fn update(&mut self, input: &ComponentInput<'_>) -> Result<ComponentValue> {
        let unit = self.descriptor.output_unit;
        match field_value_with_depth(input.event, &self.field, self.depth) {
            Some(value) => Ok(ready_from(
                input.event,
                value,
                unit,
                std::iter::empty(),
            )),
            None => Ok(unavailable(
                input.event,
                unit,
                "declared raw field is not present in this event payload",
            )),
        }
    }

    fn snapshot(&self) -> Json {
        Json::object().set("field", Json::str(self.field.clone()))
    }

    fn restore(&mut self, state: &Json) -> Result<()> {
        let field = state.str_field("field")?;
        if field != self.field {
            return Err(EconError::InvalidInput("raw_field state field mismatch".into()));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// spread@1
// ---------------------------------------------------------------------------

struct SpreadComponent {
    descriptor: ComponentDescriptor,
    ports: BTreeMap<String, ResolvedPort>,
    instance_id: String,
}

struct SpreadFactory;

impl SpreadFactory {
    fn ports() -> Vec<InputPortSpec> {
        vec![
            InputPortSpec {
                name: "bid".into(),
                accepted_units: vec![ComponentUnit::Price],
                required: true,
                accepted_channels: vec![ChannelKind::BookSnapshot, ChannelKind::BookDelta, ChannelKind::Quote],
            },
            InputPortSpec {
                name: "ask".into(),
                accepted_units: vec![ComponentUnit::Price],
                required: true,
                accepted_channels: vec![ChannelKind::BookSnapshot, ChannelKind::BookDelta, ChannelKind::Quote],
            },
        ]
    }

    fn descriptor() -> ComponentDescriptor {
        base_descriptor(
            "spread",
            "1",
            "myrmeon-core/strategy/builtins::spread@1",
            ComponentUnit::Price,
            SpreadFactory::ports(),
            vec![ChannelKind::BookSnapshot, ChannelKind::BookDelta, ChannelKind::Quote],
            0,
            "spread/1",
        )
    }
}

impl ComponentFactory for SpreadFactory {
    fn current_image_suffices(&self) -> bool { true }
    fn descriptor(&self) -> ComponentDescriptor {
        SpreadFactory::descriptor()
    }

    fn create(&self, instance: &ComponentInstance) -> Result<Box<dyn CalculationComponent>> {
        let mut descriptor = SpreadFactory::descriptor();
        let ports = resolve_ports(instance, &descriptor)?;
        descriptor.update_channels = narrow_channels(&descriptor.update_channels, &ports);
        Ok(Box::new(SpreadComponent {
            descriptor,
            ports,
            instance_id: instance.instance_id.clone(),
        }))
    }
}

impl CalculationComponent for SpreadComponent {
    fn instance_id(&self) -> &str {
        &self.instance_id
    }

    fn descriptor(&self) -> &ComponentDescriptor {
        &self.descriptor
    }

    fn accepts_trigger(&self, event: &NormalizedMarketEvent) -> bool {
        event_matches_declared_source(&self.ports, event)
    }

    fn update(&mut self, input: &ComponentInput<'_>) -> Result<ComponentValue> {
        let unit = self.descriptor.output_unit;
        let Some(bid) = resolve_port(&self.ports["bid"], input.event, input.upstream, ComponentUnit::Price)?
        else {
            return Ok(unavailable(input.event, unit, "best bid is not visible"));
        };
        let Some(ask) = resolve_port(&self.ports["ask"], input.event, input.upstream, ComponentUnit::Price)?
        else {
            return Ok(unavailable(input.event, unit, "best ask is not visible"));
        };
        let value = match ask.checked_sub(bid) {
            Some(spread) => ready_from(
                input.event,
                spread,
                unit,
                declared_dependencies(&self.ports, input.upstream),
            ),
            None => invalid(input.event, unit, "spread overflow"),
        };
        Ok(value)
    }

    fn snapshot(&self) -> Json {
        Json::object().set("schema", Json::str("spread/1"))
    }

    fn restore(&mut self, _state: &Json) -> Result<()> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// legacy_n_ema@1
// ---------------------------------------------------------------------------

struct LegacyNEmaComponent {
    descriptor: ComponentDescriptor,
    ports: BTreeMap<String, ResolvedPort>,
    period: i64,
    previous: i128,
    samples: u64,
    instance_id: String,
}

struct LegacyNEmaFactory;

impl LegacyNEmaFactory {
    fn descriptor() -> ComponentDescriptor {
        base_descriptor(
            "legacy_n_ema",
            "1",
            "myrmeon-core/strategy/builtins::legacy_n_ema@1",
            ComponentUnit::Price,
            vec![InputPortSpec {
                name: "in".into(),
                accepted_units: vec![ComponentUnit::Price],
                required: true,
                accepted_channels: vec![
                    ChannelKind::Trade,
                    ChannelKind::IndividualTrade,
                    ChannelKind::Quote,
                    ChannelKind::BookSnapshot,
                    ChannelKind::BookDelta,
                    ChannelKind::Observation,
                ],
            }],
            vec![
                ChannelKind::Trade,
                ChannelKind::IndividualTrade,
                ChannelKind::Quote,
                ChannelKind::BookSnapshot,
                ChannelKind::BookDelta,
                ChannelKind::Observation,
            ],
            1,
            "legacy-n-ema/1",
        )
    }
}

impl ComponentFactory for LegacyNEmaFactory {
    fn descriptor(&self) -> ComponentDescriptor {
        LegacyNEmaFactory::descriptor()
    }

    fn create(&self, instance: &ComponentInstance) -> Result<Box<dyn CalculationComponent>> {
        let mut descriptor = LegacyNEmaFactory::descriptor();
        let ports = resolve_ports(instance, &descriptor)?;
        descriptor.update_channels = narrow_channels(&descriptor.update_channels, &ports);
        let period = int_parameter(instance, "period", None)?;
        if period <= 0 {
            return Err(EconError::InvalidInput(
                "legacy_n_ema period must be positive".into(),
            ));
        }
        Ok(Box::new(LegacyNEmaComponent {
            descriptor,
            ports,
            period,
            previous: 0,
            samples: 0,
            instance_id: instance.instance_id.clone(),
        }))
    }
}

impl CalculationComponent for LegacyNEmaComponent {
    fn instance_id(&self) -> &str {
        &self.instance_id
    }

    fn descriptor(&self) -> &ComponentDescriptor {
        &self.descriptor
    }

    fn update(&mut self, input: &ComponentInput<'_>) -> Result<ComponentValue> {
        let unit = self.descriptor.output_unit;
        if !event_matches_declared_source(&self.ports, input.event) {
            return Ok(match self.samples {
                0 => unavailable(
                    input.event,
                    unit,
                    "event is not a declared legacy EMA input source",
                ),
                _ => ready_from(
                    input.event,
                    self.previous,
                    unit,
                    declared_dependencies(&self.ports, input.upstream),
                ),
            });
        }
        let Some(price) =
            resolve_port(&self.ports["in"], input.event, input.upstream, ComponentUnit::Price)?
        else {
            return Ok(unavailable(input.event, unit, "legacy EMA input price is not visible"));
        };
        // Exactly the old candidate semantics: previous + (price - previous) / period with
        // integer division toward zero; the zero baseline is part of the legacy contract.
        let delta = price
            .checked_sub(self.previous)
            .ok_or(EconError::Overflow("legacy ema delta"))?;
        self.previous = self
            .previous
            .checked_add(delta / self.period as i128)
            .ok_or(EconError::Overflow("legacy ema update"))?;
        self.samples += 1;
        Ok(ready_from(
            input.event,
            self.previous,
            unit,
            declared_dependencies(&self.ports, input.upstream),
        ))
    }

    fn snapshot(&self) -> Json {
        Json::object()
            .set("schema", Json::str("legacy-n-ema/1"))
            .set("period", Json::int(self.period))
            .set("previous", canonical_int(self.previous))
            .set("samples", Json::int(self.samples as i64))
    }

    fn restore(&mut self, state: &Json) -> Result<()> {
        if state.str_field("schema")? != "legacy-n-ema/1" {
            return Err(EconError::InvalidInput("legacy EMA state schema mismatch".into()));
        }
        if state.int_field("period")? != self.period {
            return Err(EconError::InvalidInput("legacy EMA period mismatch".into()));
        }
        self.previous = parse_canonical_int(state.get("previous"), "previous")?;
        self.samples = parse_samples(state)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// ema.standard@1
// ---------------------------------------------------------------------------

struct EmaStandardComponent {
    descriptor: ComponentDescriptor,
    ports: BTreeMap<String, ResolvedPort>,
    period: i64,
    value: Option<i128>,
    samples: u64,
    instance_id: String,
}

struct EmaStandardFactory;

impl EmaStandardFactory {
    fn descriptor() -> ComponentDescriptor {
        base_descriptor(
            "ema.standard",
            "1",
            "myrmeon-core/strategy/builtins::ema.standard@1",
            ComponentUnit::Price,
            vec![InputPortSpec {
                name: "in".into(),
                accepted_units: vec![ComponentUnit::Price],
                required: true,
                accepted_channels: vec![
                    ChannelKind::Trade,
                    ChannelKind::IndividualTrade,
                    ChannelKind::Quote,
                    ChannelKind::BookSnapshot,
                    ChannelKind::BookDelta,
                    ChannelKind::Observation,
                ],
            }],
            vec![
                ChannelKind::Trade,
                ChannelKind::IndividualTrade,
                ChannelKind::Quote,
                ChannelKind::BookSnapshot,
                ChannelKind::BookDelta,
                ChannelKind::Observation,
            ],
            1,
            "ema-standard/1",
        )
    }
}

impl ComponentFactory for EmaStandardFactory {
    fn descriptor(&self) -> ComponentDescriptor {
        let mut descriptor = EmaStandardFactory::descriptor();
        descriptor.parameters_schema = Json::object()
            .set("period", Json::str("integer >= 1"))
            .set("alpha", Json::str("2/(period+1), derived"));
        descriptor
    }

    fn create(&self, instance: &ComponentInstance) -> Result<Box<dyn CalculationComponent>> {
        let mut descriptor = Self::descriptor();
        let ports = resolve_ports(instance, &descriptor)?;
        descriptor.update_channels = narrow_channels(&descriptor.update_channels, &ports);
        let period = int_parameter(instance, "period", None)?;
        if period < 1 {
            return Err(EconError::InvalidInput(
                "ema.standard period must be positive".into(),
            ));
        }
        descriptor.warmup_samples = period as u64;
        Ok(Box::new(EmaStandardComponent {
            descriptor,
            ports,
            period,
            value: None,
            samples: 0,
            instance_id: instance.instance_id.clone(),
        }))
    }
}

impl CalculationComponent for EmaStandardComponent {
    fn instance_id(&self) -> &str {
        &self.instance_id
    }

    fn descriptor(&self) -> &ComponentDescriptor {
        &self.descriptor
    }

    fn update(&mut self, input: &ComponentInput<'_>) -> Result<ComponentValue> {
        let unit = self.descriptor.output_unit;
        if !event_matches_declared_source(&self.ports, input.event) {
            // Same update channel but a different declared source alias: not an input
            // event for this instance, so the last computed state must not be clobbered.
            return Ok(if self.samples == 0 {
                unavailable(
                    input.event,
                    unit,
                    "event is not a declared standard EMA input source",
                )
            } else if self.samples >= self.period as u64 {
                ready_from(
                    input.event,
                    self.value.expect("ema ready value"),
                    unit,
                    declared_dependencies(&self.ports, input.upstream),
                )
            } else {
                not_ready(
                    input.event,
                    unit,
                    "event is not a declared standard EMA input source",
                )
            });
        }
        let Some(price) =
            resolve_port(&self.ports["in"], input.event, input.upstream, ComponentUnit::Price)?
        else {
            return Ok(unavailable(
                input.event,
                unit,
                "standard EMA input price is not visible",
            ));
        };
        match self.value {
            None => {
                self.value = Some(price);
                self.samples = 1;
            }
            Some(previous) => {
                // alpha = 2 / (period + 1), applied at the declared 8-digit precision with
                // deterministic round-half-even.
                let delta = price
                    .checked_sub(previous)
                    .ok_or(EconError::Overflow("ema delta"))?;
                let scaled = delta.checked_mul(2).ok_or(EconError::Overflow("ema scale"))?;
                let step = div_round_half_even(scaled, self.period as i128 + 1)
                    .ok_or(EconError::Overflow("ema step"))?;
                self.value = Some(
                    previous
                        .checked_add(step)
                        .ok_or(EconError::Overflow("ema update"))?,
                );
                self.samples += 1;
            }
        }
        let value = self.value.expect("ema value after update");
        if self.samples >= self.period as u64 {
            Ok(ready_from(
                input.event,
                value,
                unit,
                declared_dependencies(&self.ports, input.upstream),
            ))
        } else {
            let mut output = not_ready(
                input.event,
                unit,
                "standard EMA warmup requires the declared number of valid samples",
            );
            output.numeric = None;
            Ok(output)
        }
    }

    fn snapshot(&self) -> Json {
        Json::object()
            .set("schema", Json::str("ema-standard/1"))
            .set("period", Json::int(self.period))
            .set(
                "value",
                match self.value {
                    Some(value) => canonical_int(value),
                    None => Json::Null,
                },
            )
            .set("samples", Json::int(self.samples as i64))
    }

    fn restore(&mut self, state: &Json) -> Result<()> {
        if state.str_field("schema")? != "ema-standard/1" {
            return Err(EconError::InvalidInput("standard EMA state schema mismatch".into()));
        }
        if state.int_field("period")? != self.period {
            return Err(EconError::InvalidInput("standard EMA period mismatch".into()));
        }
        self.value = match state.get("value") {
            Some(Json::Null) | None => None,
            Some(_) => Some(parse_canonical_int(state.get("value"), "value")?),
        };
        self.samples = parse_samples(state)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// spread_ratio@1
// ---------------------------------------------------------------------------

struct SpreadRatioComponent {
    descriptor: ComponentDescriptor,
    ports: BTreeMap<String, ResolvedPort>,
    instance_id: String,
}

struct SpreadRatioFactory;

impl SpreadRatioFactory {
    fn descriptor() -> ComponentDescriptor {
        base_descriptor(
            "spread_ratio",
            "1",
            "myrmeon-core/strategy/builtins::spread_ratio@1",
            ComponentUnit::Ratio,
            vec![
                InputPortSpec {
                    name: "bid".into(),
                    accepted_units: vec![ComponentUnit::Price],
                    required: true,
                    accepted_channels: vec![
                        ChannelKind::BookSnapshot,
                        ChannelKind::BookDelta,
                        ChannelKind::Quote,
                    ],
                },
                InputPortSpec {
                    name: "ask".into(),
                    accepted_units: vec![ComponentUnit::Price],
                    required: true,
                    accepted_channels: vec![
                        ChannelKind::BookSnapshot,
                        ChannelKind::BookDelta,
                        ChannelKind::Quote,
                    ],
                },
            ],
            vec![ChannelKind::BookSnapshot, ChannelKind::BookDelta, ChannelKind::Quote],
            0,
            "spread-ratio/1",
        )
    }
}

impl ComponentFactory for SpreadRatioFactory {
    fn current_image_suffices(&self) -> bool { true }
    fn descriptor(&self) -> ComponentDescriptor {
        SpreadRatioFactory::descriptor()
    }

    fn create(&self, instance: &ComponentInstance) -> Result<Box<dyn CalculationComponent>> {
        let mut descriptor = SpreadRatioFactory::descriptor();
        let ports = resolve_ports(instance, &descriptor)?;
        descriptor.update_channels = narrow_channels(&descriptor.update_channels, &ports);
        Ok(Box::new(SpreadRatioComponent {
            descriptor,
            ports,
            instance_id: instance.instance_id.clone(),
        }))
    }
}

impl CalculationComponent for SpreadRatioComponent {
    fn instance_id(&self) -> &str {
        &self.instance_id
    }

    fn descriptor(&self) -> &ComponentDescriptor {
        &self.descriptor
    }

    fn accepts_trigger(&self, event: &NormalizedMarketEvent) -> bool {
        event_matches_declared_source(&self.ports, event)
    }

    fn update(&mut self, input: &ComponentInput<'_>) -> Result<ComponentValue> {
        let unit = self.descriptor.output_unit;
        let Some(bid) = resolve_port(&self.ports["bid"], input.event, input.upstream, ComponentUnit::Price)?
        else {
            return Ok(unavailable(input.event, unit, "best bid is not visible"));
        };
        let Some(ask) = resolve_port(&self.ports["ask"], input.event, input.upstream, ComponentUnit::Price)?
        else {
            return Ok(unavailable(input.event, unit, "best ask is not visible"));
        };
        let Some(mid) = bid.checked_add(ask).and_then(|sum| div_round_half_even(sum, 2)) else {
            return Ok(invalid(input.event, unit, "ratio mid overflow"));
        };
        if mid <= 0 {
            return Ok(invalid(input.event, unit, "non-positive mid denominator"));
        }
        let Some(numerator) = ask.checked_sub(bid).and_then(|spread| spread.checked_mul(SCALE)) else {
            return Ok(invalid(input.event, unit, "ratio numerator overflow"));
        };
        let value = match div_round_half_even(numerator, mid) {
            Some(ratio) => ready_from(
                input.event,
                ratio,
                unit,
                declared_dependencies(&self.ports, input.upstream),
            ),
            None => invalid(input.event, unit, "ratio overflow"),
        };
        Ok(value)
    }

    fn snapshot(&self) -> Json {
        Json::object().set("schema", Json::str("spread-ratio/1"))
    }

    fn restore(&mut self, _state: &Json) -> Result<()> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// funding_rate@1
// ---------------------------------------------------------------------------

struct FundingRateComponent {
    descriptor: ComponentDescriptor,
    instance_id: String,
}

struct FundingRateFactory;

impl FundingRateFactory {
    fn descriptor() -> ComponentDescriptor {
        base_descriptor(
            "funding_rate",
            "1",
            "myrmeon-core/strategy/builtins::funding_rate@1",
            ComponentUnit::Rate,
            Vec::new(),
            vec![ChannelKind::PerpFunding],
            0,
            "funding-rate/1",
        )
    }
}

impl ComponentFactory for FundingRateFactory {
    fn current_image_suffices(&self) -> bool { true }
    fn descriptor(&self) -> ComponentDescriptor {
        FundingRateFactory::descriptor()
    }

    fn create(&self, instance: &ComponentInstance) -> Result<Box<dyn CalculationComponent>> {
        if !instance.inputs.is_empty() {
            return Err(EconError::InvalidInput(
                "funding_rate@1 does not accept input bindings".into(),
            ));
        }
        Ok(Box::new(FundingRateComponent {
            descriptor: FundingRateFactory::descriptor(),
            instance_id: instance.instance_id.clone(),
        }))
    }
}

impl CalculationComponent for FundingRateComponent {
    fn instance_id(&self) -> &str {
        &self.instance_id
    }

    fn descriptor(&self) -> &ComponentDescriptor {
        &self.descriptor
    }

    fn update(&mut self, input: &ComponentInput<'_>) -> Result<ComponentValue> {
        let unit = self.descriptor.output_unit;
        match field_value(input.event, "funding_rate") {
            Some(value) => Ok(ready_from(
                input.event,
                value,
                unit,
                std::iter::empty(),
            )),
            None => Ok(unavailable(
                input.event,
                unit,
                "event does not carry a public funding rate",
            )),
        }
    }

    fn snapshot(&self) -> Json {
        Json::object().set("schema", Json::str("funding-rate/1"))
    }

    fn restore(&mut self, _state: &Json) -> Result<()> {
        Ok(())
    }
}

#[path = "online_direction.rs"]
mod online_direction;

/// Static code/definition registry for the first approved component batch.
///
/// Registration is reviewed source code; no dynamic loading or plugin path exists.
pub fn registry() -> Result<ComponentRegistry> {
    let mut registry = ComponentRegistry::new();
    registry.register(Box::new(RawFieldFactory))?;
    registry.register(Box::new(super::rolling::Factory))?;
    registry.register(Box::new(SpreadFactory))?;
    registry.register(Box::new(LegacyNEmaFactory))?;
    registry.register(Box::new(EmaStandardFactory))?;
    registry.register(Box::new(SpreadRatioFactory))?;
    registry.register(Box::new(FundingRateFactory))?;
    registry.register(Box::new(online_direction::DirectionFactory))?;
    #[cfg(feature = "candle")]
    registry.register(Box::new(super::candle_learning::Factory))?;
    // R9 async background-trainer semantic version. It is a distinct component
    // identity with its own version 3 state schema and restore policy; the legacy
    // `online.candle@1` registration and its `/1`/`/2` bytes are unchanged.
    #[cfg(feature = "candle")]
    registry.register(Box::new(super::candle_learning::AsyncFactory))?;
    #[cfg(feature = "candle")]
    registry.register(Box::new(super::candle_learning::LagFactory))?;
    Ok(registry)
}

/// The compiled component/version index. The stored strings keep the existing API.
pub fn component_versions() -> Vec<(&'static str, &'static str)> {
    static VERSIONS: std::sync::OnceLock<Vec<(String, String)>> = std::sync::OnceLock::new();
    VERSIONS.get_or_init(|| {
        registry().map(|registry| {
            registry.descriptors().into_iter()
                .map(|descriptor| (descriptor.component_id, descriptor.semantic_version))
                .collect()
        }).unwrap_or_default()
    }).iter().map(|(id, version)| (id.as_str(), version.as_str())).collect()
}

/// Provenance helper for tests/evidence: the declared source versions of a value.
pub fn source_version(alias: &str, generation: u64, sequence: u64) -> SourceVersion {
    SourceVersion {
        alias: alias.to_string(),
        source_generation: generation,
        source_sequence: sequence,
        observed_at_ns: None,
    }
}

/// Read the last account-side dependency helper used by rules; kept here so the
/// component module has no dependency on the strategy IR.
pub fn require_ready(value: &ComponentValue) -> Result<i128> {
    value.require_ready()
}

/// Dump a component value's numeric as the canonical fixed-point string.
pub fn canonical_value(value: &ComponentValue) -> Option<String> {
    value.numeric.map(|numeric| Cash(numeric).to_canonical())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::{ComponentInput, InputBinding};
    use crate::fixed::{Price, Qty};
    use crate::ids::{InstrumentId, Product, VenueId};
    use crate::market::{Continuity, SourceBinding};
    use crate::time::{LogicalTime, TimelineId};

    fn binding(alias: &str, channel: ChannelKind) -> SourceBinding {
        SourceBinding {
            alias: alias.into(),
            venue: VenueId::new("binance-spot").unwrap(),
            product: Product::Spot,
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            channel,
            schema_version: "binance-spot/1".into(),
            required_fields: vec![
                "best_bid".into(),
                "best_ask".into(),
                "mid".into(),
                "spread".into(),
            ],
            required_depth: 5,
            freshness_ns: 0,
            authorized_scope: "data:spot:read".into(),
        }
    }

    fn book_event(alias: &str, seq: u64, bid: &str, ask: &str) -> NormalizedMarketEvent {
        let source = binding(alias, ChannelKind::BookSnapshot);
        NormalizedMarketEvent {
            binding: source,
            kind: ChannelKind::BookSnapshot,
            schema_version: "binance-spot/1".into(),
            native_occurrence_id: format!("depth-{seq}"),
            source_sequence: seq,
            source_generation: 1,
            occurred_at_ns: Some(seq as i64),
            received_at_ns: seq as i64,
            available_at_ns: seq as i64,
            logical_time: LogicalTime::new(TimelineId::new("tl").unwrap(), seq as i64),
            provenance: "fixture".into(),
            rules_version: "rules/1".into(),
            continuity: Continuity::complete(),
            payload: MarketPayload::Book {
                image: None,
                is_snapshot: true,
                bids: vec![crate::event::Level {
                    price: Price::parse(bid).unwrap(),
                    qty: Qty::parse("2").unwrap(),
                }],
                asks: vec![crate::event::Level {
                    price: Price::parse(ask).unwrap(),
                    qty: Qty::parse("3").unwrap(),
                }],
                update_id: Some(seq),
            },
        }
    }

    fn trade_event(alias: &str, seq: u64, price: &str) -> NormalizedMarketEvent {
        let mut event = book_event(alias, seq, "100", "101");
        event.binding.channel = ChannelKind::Trade;
        event.binding.required_fields = vec!["last_trade_price".into()];
        event.kind = ChannelKind::Trade;
        event.payload = MarketPayload::Trade {
            price: Price::parse(price).unwrap(),
            qty: Qty::parse("1").unwrap(),
            side: None,
        };
        event
    }

    fn make_instance(id: &str, component_id: &str, parameters: Json, inputs: Vec<InputBinding>) -> ComponentInstance {
        ComponentInstance {
            instance_id: id.into(),
            component_id: component_id.into(),
            semantic_version: "1".into(),
            parameters,
            inputs,
        }
    }

    fn field_binding(port: &str, alias: &str, field: &str) -> InputBinding {
        InputBinding {
            port: port.into(),
            source: InputSource::SourceField {
                alias: alias.into(),
                field: field.into(),
            },
        }
    }

    #[test]
    fn recursive_ema_period_does_not_allocate_sample_history() {
        let instance = make_instance("ema", "ema.standard",
            Json::object().set("period", Json::int(i64::MAX)),
            vec![field_binding("in", "spot-trade", "last_trade_price")]);
        let mut ema = EmaStandardFactory.create(&instance).unwrap();
        let event = trade_event("spot-trade", 1, "100");
        let upstream = BTreeMap::new();
        let value = ema.update(&ComponentInput { event: &event, upstream: &upstream }).unwrap();
        assert_eq!(value.state, ValueState::NotReady);
        assert_eq!(ema.snapshot().int_field("period").unwrap(), i64::MAX);
    }

    #[test]
    fn standard_ema_matches_supplement_example() {
        let mut registry = registry().unwrap();
        let _ = &mut registry;
        let factory = EmaStandardFactory;
        let instance = make_instance(
            "ema",
            "ema.standard",
            Json::object().set("period", Json::int(3)),
            vec![field_binding("in", "spot-trade", "last_trade_price")],
        );
        let mut comp = factory.create(&instance).unwrap();
        let mut values = Vec::new();
        for (seq, price) in [(1u64, "100"), (2, "102"), (3, "104")] {
            let event = trade_event("spot-trade", seq, price);
            let upstream = BTreeMap::new();
            let input = ComponentInput {
                event: &event,
                upstream: &upstream,
            };
            let value = comp.update(&input).unwrap();
            values.push((value.state, value.numeric));
        }
        assert_eq!(values[0], (ValueState::NotReady, None));
        assert_eq!(values[1], (ValueState::NotReady, None));
        assert_eq!(values[2], (ValueState::Ready, Some(102_5000_0000)));
        let snapshot = comp.snapshot();
        let mut restored = factory.create(&instance).unwrap();
        restored.restore(&snapshot).unwrap();
        let event = trade_event("spot-trade", 4, "106");
        let upstream = BTreeMap::new();
        let input = ComponentInput {
            event: &event,
            upstream: &upstream,
        };
        let value = restored.update(&input).unwrap();
        assert_eq!(value.numeric, Some(104_2500_0000));
    }

    #[test]
    fn legacy_ema_keeps_old_integer_truncation() {
        let factory = LegacyNEmaFactory;
        let instance = make_instance(
            "ema",
            "legacy_n_ema",
            Json::object().set("period", Json::int(3)),
            vec![field_binding("in", "spot-trade", "last_trade_price")],
        );
        let mut comp = factory.create(&instance).unwrap();
        let mut last = 0;
        for (seq, price) in [(1u64, "100"), (2, "102"), (3, "104")] {
            let event = trade_event("spot-trade", seq, price);
            let upstream = BTreeMap::new();
            let input = ComponentInput {
                event: &event,
                upstream: &upstream,
            };
            let value = comp.update(&input).unwrap();
            assert_eq!(value.state, ValueState::Ready);
            last = value.numeric.unwrap();
        }
        // 0 -> 33 -> 56 (102-33=69/3=23 -> 56) -> 72 (104-56=48/3=16 -> 72)
        assert_eq!(last, 7_214_814_814);
    }

    #[test]
    fn missing_input_never_defaults_to_zero() {
        let factory = EmaStandardFactory;
        let instance = make_instance(
            "ema",
            "ema.standard",
            Json::object().set("period", Json::int(3)),
            vec![field_binding("in", "spot-trade", "last_trade_price")],
        );
        let mut comp = factory.create(&instance).unwrap();
        let event = book_event("spot-book", 1, "100", "101");
        let upstream = BTreeMap::new();
        let input = ComponentInput {
            event: &event,
            upstream: &upstream,
        };
        let value = comp.update(&input).unwrap();
        assert_eq!(value.state, ValueState::Unknown);
        assert_eq!(value.numeric, None);
    }

    #[test]
    fn spread_and_ratio_match_l1_semantics() {
        let factory = SpreadFactory;
        let instance = make_instance(
            "spread",
            "spread",
            Json::object(),
            vec![
                field_binding("bid", "spot-book", "best_bid"),
                field_binding("ask", "spot-book", "best_ask"),
            ],
        );
        let mut comp = factory.create(&instance).unwrap();
        let event = book_event("spot-book", 1, "100", "101");
        let upstream = BTreeMap::new();
        let input = ComponentInput {
            event: &event,
            upstream: &upstream,
        };
        let value = comp.update(&input).unwrap();
        assert_eq!(value.state, ValueState::Ready);
        assert_eq!(value.numeric, Some(1_0000_0000));

        let factory = SpreadRatioFactory;
        let instance = make_instance(
            "ratio",
            "spread_ratio",
            Json::object(),
            vec![
                field_binding("bid", "spot-book", "best_bid"),
                field_binding("ask", "spot-book", "best_ask"),
            ],
        );
        let mut comp = factory.create(&instance).unwrap();
        let value = comp.update(&input).unwrap();
        assert_eq!(value.state, ValueState::Ready);
        // (101 - 100) / 100.5 = 0.00995024... -> 994, not 1e-2
        assert_eq!(value.numeric, Some(995_025));
    }

    #[test]
    fn raw_field_reads_typed_payload_only() {
        let factory = RawFieldFactory;
        let instance = make_instance(
            "bid",
            "raw_field",
            Json::object().set("field", Json::str("best_bid")),
            vec![],
        );
        let mut comp = factory.create(&instance).unwrap();
        let event = book_event("spot-book", 1, "100", "101");
        let upstream = BTreeMap::new();
        let input = ComponentInput {
            event: &event,
            upstream: &upstream,
        };
        let value = comp.update(&input).unwrap();
        assert_eq!(value.numeric, Some(100_0000_0000));
        let trade = trade_event("spot-trade", 2, "100.5");
        let input = ComponentInput {
            event: &trade,
            upstream: &upstream,
        };
        let value = comp.update(&input).unwrap();
        assert_eq!(value.state, ValueState::Unknown);
    }

    #[test]
    fn round_half_even_is_deterministic() {
        assert_eq!(div_round_half_even(5, 2), Some(2));
        assert_eq!(div_round_half_even(7, 2), Some(4));
        assert_eq!(div_round_half_even(-5, 2), Some(-2));
        assert_eq!(div_round_half_even(-7, 2), Some(-4));
        assert_eq!(div_round_half_even(4, 3), Some(1));
        assert_eq!(div_round_half_even(5, 3), Some(2));
        assert_eq!(div_round_half_even(1, 0), None);
    }
}
