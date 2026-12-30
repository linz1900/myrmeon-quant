//! Agent-driven calculation component composition (supplement MC/1, MC-02).
//!
//! A strategy declares source bindings and a bounded acyclic plan of component
//! instances. Installation compiles the plan against a static registry; the worker
//! executes only the declared instances, in dependency order, and only when one of their
//! declared input channels produces an event. No shared indicator service exists.

use crate::error::{EconError, Result};
use crate::json::Json;
use crate::market::{ChannelKind, NormalizedMarketEvent, SourceBinding};
use crate::ids::Digest;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentUnit {
    /// Registry descriptor only. Each installed instance must resolve this to a numeric unit.
    InstanceDependent,
    Price,
    Quantity,
    Cash,
    Ratio,
    Rate,
    Count,
}

impl ComponentUnit {
    pub fn as_str(self) -> &'static str {
        match self {
            ComponentUnit::InstanceDependent => "INSTANCE_DEPENDENT",
            ComponentUnit::Price => "PRICE",
            ComponentUnit::Quantity => "QTY",
            ComponentUnit::Cash => "CASH",
            ComponentUnit::Ratio => "RATIO",
            ComponentUnit::Rate => "RATE",
            ComponentUnit::Count => "COUNT",
        }
    }

    pub fn parse(text: &str) -> Result<ComponentUnit> {
        Ok(match text {
            "PRICE" => ComponentUnit::Price,
            "QTY" => ComponentUnit::Quantity,
            "CASH" => ComponentUnit::Cash,
            "RATIO" => ComponentUnit::Ratio,
            "RATE" => ComponentUnit::Rate,
            "COUNT" => ComponentUnit::Count,
            other => return Err(EconError::InvalidInput(format!("unknown unit {other}"))),
        })
    }
}

/// Typed readiness state. Zero is only valid when `Ready`; missing data is never zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueState {
    Ready,
    NotReady,
    Unknown,
    Invalid,
}

impl ValueState {
    pub fn as_str(self) -> &'static str {
        match self {
            ValueState::Ready => "READY",
            ValueState::NotReady => "NOT_READY",
            ValueState::Unknown => "UNKNOWN",
            ValueState::Invalid => "INVALID",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceVersion {
    pub alias: String,
    pub source_generation: u64,
    pub source_sequence: u64,
    /// Availability of this exact source sample, not of a derived output.
    pub observed_at_ns: Option<i64>,
}

impl SourceVersion {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("alias", Json::str(self.alias.clone()))
            .set("generation", Json::int(self.source_generation as i64))
            .set("sequence", Json::int(self.source_sequence as i64))
    }
}

/// Component output with exact fixed-point numeric value and provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentValue {
    pub state: ValueState,
    pub numeric: Option<i128>,
    pub unit: ComponentUnit,
    pub cut_digest: Digest,
    pub source_versions: Vec<SourceVersion>,
    pub available_at_ns: i64,
    pub reason: String,
}

impl ComponentValue {
    pub fn ready(numeric: i128, unit: ComponentUnit, event: &NormalizedMarketEvent) -> ComponentValue {
        ComponentValue {
            state: ValueState::Ready,
            numeric: Some(numeric),
            unit,
            cut_digest: event.digest(),
            source_versions: vec![SourceVersion {
                alias: event.binding.alias.clone(),
                source_generation: event.source_generation,
                source_sequence: event.source_sequence,
                observed_at_ns: Some(event.available_at_ns),
            }],
            available_at_ns: event.available_at_ns,
            reason: String::new(),
        }
    }

    pub fn not_ready(event: &NormalizedMarketEvent, reason: &str) -> ComponentValue {
        ComponentValue {
            state: ValueState::NotReady,
            numeric: None,
            unit: ComponentUnit::Ratio,
            cut_digest: event.digest(),
            source_versions: Vec::new(),
            available_at_ns: event.available_at_ns,
            reason: reason.to_string(),
        }
    }

    pub fn unknown(event: &NormalizedMarketEvent, reason: &str) -> ComponentValue {
        ComponentValue {
            state: ValueState::Unknown,
            numeric: None,
            unit: ComponentUnit::Ratio,
            cut_digest: event.digest(),
            source_versions: Vec::new(),
            available_at_ns: event.available_at_ns,
            reason: reason.to_string(),
        }
    }

    pub fn invalid(event: &NormalizedMarketEvent, reason: &str) -> ComponentValue {
        ComponentValue {
            state: ValueState::Invalid,
            numeric: None,
            unit: ComponentUnit::Ratio,
            cut_digest: event.digest(),
            source_versions: Vec::new(),
            available_at_ns: event.available_at_ns,
            reason: reason.to_string(),
        }
    }

    pub(crate) fn from_json(value: &Json) -> Result<Self> {
        let state = match value.str_field("state")? {
            "READY" => ValueState::Ready,
            "NOT_READY" => ValueState::NotReady,
            "UNKNOWN" => ValueState::Unknown,
            "INVALID" => ValueState::Invalid,
            _ => return Err(EconError::InvalidJson("unknown component value state".into())),
        };
        let numeric = match value.get("numeric") {
            Some(Json::Null) => None,
            Some(Json::Str(text)) => Some(crate::fixed::Cash::parse(text)?.raw()),
            _ => return Err(EconError::InvalidJson("invalid component numeric value".into())),
        };
        let versions = value.get("source_versions").and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("component source versions missing".into()))?;
        let source_versions = versions.iter().map(|version| {
            Ok(SourceVersion {
                alias: version.str_field("alias")?.to_owned(),
                source_generation: version.uint_field("generation")?,
                source_sequence: version.uint_field("sequence")?,
                observed_at_ns: match version.get("observed_at_ns") {
                    Some(Json::Int(at)) if *at <= value.int_field("available_at_ns")? => Some(*at),
                    None | Some(Json::Null) => None,
                    _ => return Err(EconError::InvalidJson("invalid source observation time".into())),
                },
            })
        }).collect::<Result<Vec<_>>>()?;
        if (state == ValueState::Ready) != numeric.is_some()
            || (state == ValueState::Ready && source_versions.is_empty())
        {
            return Err(EconError::InvalidJson("invalid restored component value".into()));
        }
        Ok(Self {
            state, numeric, source_versions,
            unit: ComponentUnit::parse(value.str_field("unit")?)?,
            cut_digest: Digest::parse_hex(value.str_field("cut_digest")?)?,
            available_at_ns: value.int_field("available_at_ns")?,
            reason: value.str_field("reason")?.to_owned(),
        })
    }

    pub fn is_ready(&self) -> bool {
        self.state == ValueState::Ready && self.numeric.is_some()
    }

    pub fn require_ready(&self) -> Result<i128> {
        match (self.state, self.numeric) {
            (ValueState::Ready, Some(value)) => Ok(value),
            (state, _) => Err(EconError::InvalidInput(format!(
                "component value is {} ({})",
                state.as_str(),
                self.reason
            ))),
        }
    }

    /// Checkpoint evidence has exact operand ages. Keep legacy decision/trace
    /// serialization distinct so unchanged decisions retain their old identity.
    pub(crate) fn checkpoint_json(&self) -> Json {
        self.to_json().set("source_versions", Json::array(self.source_versions.iter().map(|version|
            version.to_json().set("observed_at_ns", version.observed_at_ns.map(Json::int).unwrap_or(Json::Null))
        ).collect()))
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("state", Json::str(self.state.as_str()))
            .set("numeric", match self.numeric { Some(v) => Json::str(crate::fixed::Cash(v).to_canonical()), None => Json::Null })
            .set("unit", Json::str(self.unit.as_str()))
            .set("cut_digest", Json::str(self.cut_digest.hex()))
            .set(
                "source_versions",
                Json::array(self.source_versions.iter().map(|s| s.to_json()).collect()),
            )
            .set("available_at_ns", Json::int(self.available_at_ns))
            .set("reason", Json::str(self.reason.clone()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputPortSpec {
    pub name: String,
    pub accepted_units: Vec<ComponentUnit>,
    pub required: bool,
    /// Channels from which this port may be fed (empty = any declared source).
    pub accepted_channels: Vec<ChannelKind>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentDescriptor {
    pub component_id: String,
    pub semantic_version: String,
    pub implementation_digest: Digest,
    pub parameters_schema: Json,
    pub input_ports: Vec<InputPortSpec>,
    pub output_unit: ComponentUnit,
    pub output_precision_digits: u32,
    pub update_channels: Vec<ChannelKind>,
    pub warmup_samples: u64,
    pub state_schema_version: String,
    pub restore_policy: String,
    pub max_state_bytes: u64,
    pub max_work_per_event: u64,
}

impl ComponentDescriptor {
    pub fn digest(&self) -> Digest {
        Digest::of_json(
            &Json::object()
                .set("component_id", Json::str(self.component_id.clone()))
                .set("semantic_version", Json::str(self.semantic_version.clone()))
                .set("implementation_digest", Json::str(self.implementation_digest.hex()))
                .set("parameters_schema", self.parameters_schema.clone())
                .set(
                    "input_ports",
                    Json::array(
                        self.input_ports
                            .iter()
                            .map(|p| {
                                Json::object()
                                    .set("name", Json::str(p.name.clone()))
                                    .set("required", Json::Bool(p.required))
                                    .set(
                                        "units",
                                        Json::array(
                                            p.accepted_units
                                                .iter()
                                                .map(|u| Json::str(u.as_str()))
                                                .collect(),
                                        ),
                                    )
                            })
                            .collect(),
                    ),
                )
                .set("output_unit", Json::str(self.output_unit.as_str()))
                .set("update_channels", Json::array(self.update_channels.iter().map(|c| Json::str(c.as_str())).collect()))
                .set("warmup", Json::int(self.warmup_samples as i64))
                .set("state_schema", Json::str(self.state_schema_version.clone())),
        )
    }

    pub fn validate(&self) -> Result<()> {
        if self.component_id.is_empty() || self.semantic_version.is_empty() {
            return Err(EconError::InvalidInput("component identity missing".into()));
        }
        if self.update_channels.is_empty() {
            return Err(EconError::InvalidInput("component declares no update channel".into()));
        }
        if self.max_state_bytes == 0 {
            return Err(EconError::InvalidInput("component must declare a positive state bound".into()));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputSource {
    SourceField { alias: String, field: String },
    Upstream { instance_id: String, port: String },
}

impl InputSource {
    pub fn to_json(&self) -> Json {
        match self {
            InputSource::SourceField { alias, field } => Json::object()
                .set("kind", Json::str("SOURCE_FIELD"))
                .set("alias", Json::str(alias.clone()))
                .set("field", Json::str(field.clone())),
            InputSource::Upstream { instance_id, port } => Json::object()
                .set("kind", Json::str("UPSTREAM"))
                .set("instance_id", Json::str(instance_id.clone()))
                .set("port", Json::str(port.clone())),
        }
    }

    pub fn from_json(value: &Json) -> Result<InputSource> {
        Ok(match value.str_field("kind")? {
            "SOURCE_FIELD" => InputSource::SourceField {
                alias: value.str_field("alias")?.to_string(),
                field: value.str_field("field")?.to_string(),
            },
            "UPSTREAM" => InputSource::Upstream {
                instance_id: value.str_field("instance_id")?.to_string(),
                port: value.str_field("port")?.to_string(),
            },
            other => return Err(EconError::InvalidInput(format!("unknown input source {other}"))),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputBinding {
    pub port: String,
    pub source: InputSource,
}

impl InputBinding {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("port", Json::str(self.port.clone()))
            .set("source", self.source.to_json())
    }

    pub fn from_json(value: &Json) -> Result<InputBinding> {
        Ok(InputBinding {
            port: value.str_field("port")?.to_string(),
            source: InputSource::from_json(
                value
                    .get("source")
                    .ok_or_else(|| EconError::InvalidJson("missing input source".into()))?,
            )?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentInstance {
    pub instance_id: String,
    pub component_id: String,
    pub semantic_version: String,
    pub parameters: Json,
    pub inputs: Vec<InputBinding>,
}

impl ComponentInstance {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("instance_id", Json::str(self.instance_id.clone()))
            .set("component_id", Json::str(self.component_id.clone()))
            .set("semantic_version", Json::str(self.semantic_version.clone()))
            .set("parameters", self.parameters.clone())
            .set(
                "inputs",
                Json::array(self.inputs.iter().map(|i| i.to_json()).collect()),
            )
    }

    pub fn from_json(value: &Json) -> Result<ComponentInstance> {
        Ok(ComponentInstance {
            instance_id: value.str_field("instance_id")?.to_string(),
            component_id: value.str_field("component_id")?.to_string(),
            semantic_version: value.str_field("semantic_version")?.to_string(),
            parameters: value
                .get("parameters")
                .cloned()
                .unwrap_or_else(Json::object),
            inputs: value
                .get("inputs")
                .and_then(Json::as_array)
                .map(|items| items.iter().map(InputBinding::from_json).collect::<Result<Vec<_>>>())
                .unwrap_or_else(|| Ok(Vec::new()))?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalculationPlan {
    pub plan_id: String,
    pub artifact_digest: Digest,
    pub instances: Vec<ComponentInstance>,
    pub edges: Vec<(String, String)>,
    pub max_nodes: u32,
    pub max_depth: u32,
}

impl CalculationPlan {
    pub fn empty() -> CalculationPlan {
        CalculationPlan {
            plan_id: "empty".into(),
            artifact_digest: Digest::ZERO,
            instances: Vec::new(),
            edges: Vec::new(),
            max_nodes: 0,
            max_depth: 0,
        }
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-calculation-plan/1"))
            .set("plan_id", Json::str(self.plan_id.clone()))
            .set("artifact_digest", Json::str(self.artifact_digest.hex()))
            .set(
                "instances",
                Json::array(self.instances.iter().map(|i| i.to_json()).collect()),
            )
            .set(
                "edges",
                Json::array(
                    self.edges
                        .iter()
                        .map(|(a, b)| Json::array(vec![Json::str(a.clone()), Json::str(b.clone())]))
                        .collect(),
                ),
            )
            .set("max_nodes", Json::int(self.max_nodes as i64))
            .set("max_depth", Json::int(self.max_depth as i64))
    }

    pub fn from_json(value: &Json) -> Result<CalculationPlan> {
        Ok(CalculationPlan {
            plan_id: value.str_field("plan_id")?.to_string(),
            artifact_digest: Digest::parse_hex(value.str_field("artifact_digest")?)?,
            instances: value.config_array("instances")?
                .map(|items| {
                    items
                        .iter()
                        .map(ComponentInstance::from_json)
                        .collect::<Result<Vec<_>>>()
                })
                .unwrap_or_else(|| Ok(Vec::new()))?,
            edges: value.config_array("edges")?
                .map(|items| {
                    items
                        .iter()
                        .map(|edge| {
                            let pair = edge
                                .as_array()
                                .ok_or_else(|| EconError::InvalidJson("edge is not a pair".into()))?;
                            if pair.len() != 2 {
                                return Err(EconError::InvalidJson("edge must have two nodes".into()));
                            }
                            Ok((
                                pair[0].as_str().ok_or_else(||EconError::InvalidJson("edge endpoints must be strings".into()))?.to_string(),
                                pair[1].as_str().ok_or_else(||EconError::InvalidJson("edge endpoints must be strings".into()))?.to_string(),
                            ))
                        })
                        .collect::<Result<Vec<_>>>()
                })
                .unwrap_or_else(|| Ok(Vec::new()))?,
            max_nodes: value.uint_field("max_nodes")?,
            max_depth: value.uint_field("max_depth")?,
        })
    }

    pub fn digest(&self) -> Digest {
        Digest::of_json(&self.to_json())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComponentLimits {
    pub max_nodes: u32,
    pub max_depth: u32,
    pub max_state_bytes_per_node: u64,
}

impl ComponentLimits {
    /// The artifact commits explicit graph bounds to its identity. Callers with
    /// separately provisioned host limits can still pass those limits to compile.
    pub fn for_plan(plan: &CalculationPlan) -> Self {
        let mut limits = Self::default();
        if plan.max_nodes > 0 { limits.max_nodes = plan.max_nodes; }
        if plan.max_depth > 0 { limits.max_depth = plan.max_depth; }
        limits
    }
}

impl Default for ComponentLimits {
    fn default() -> Self {
        ComponentLimits {
            max_nodes: 64,
            max_depth: 8,
            max_state_bytes_per_node: u64::MAX,
        }
    }
}

pub struct ComponentInput<'a> {
    pub event: &'a NormalizedMarketEvent,
    pub upstream: &'a BTreeMap<String, ComponentValue>,
}

/// An owned checkpoint image. No borrow of a running component is permitted.
/// The renderer may run on the existing Writer and may be retried after an I/O
/// error. Implementations must preserve the exact snapshot of the freeze boundary.
pub struct FrozenJson(Box<dyn Fn() -> Json + Send + 'static>);

impl FrozenJson {
    pub fn new(render: impl Fn() -> Json + Send + 'static) -> Self { Self(Box::new(render)) }
    pub fn ready(value: Json) -> Self { Self::new(move || value.clone()) }
    pub fn materialize(&self) -> Json { (self.0)() }
}

mod managed_learning;
pub use managed_learning::{ManagedAdoptionProtocol, ManagedLearning};

pub trait CalculationComponent: Send {
    fn instance_id(&self) -> &str;
    fn descriptor(&self) -> &ComponentDescriptor;
    fn update(&mut self, input: &ComponentInput<'_>) -> Result<ComponentValue>;
    /// An upstream update can affect availability without supplying the
    /// direct input required to recompute a mixed component.
    fn accepts_trigger(&self, _event: &NormalizedMarketEvent) -> bool { true }
    fn uses_decision_clock(&self) -> bool { false }
    fn advance_time(&mut self, _now_ns: i64) -> Option<ComponentValue> { None }
    fn bind_clocked_inputs(&mut self, _inputs: BTreeSet<String>) {}
    fn snapshot(&self) -> Json;
    // Small components can keep the existing bounded snapshot implementation.
    // Large components override this to freeze typed state, not to encode it.
    fn freeze_snapshot(&self) -> FrozenJson { FrozenJson::ready(self.snapshot()) }
    fn restore(&mut self, state: &Json) -> Result<()>;
    fn bind_sources(&mut self, _sources: &BTreeMap<String, SourceBinding>) {}
    fn set_dependency_blocked(&mut self, _blocked: bool) {}
    fn set_deterministic_replay(&mut self, _enabled: bool) {}
    /// Fixed installation capabilities. A large state can require a
    /// background writer without using a managed model.
    fn asynchronous_checkpoint(&self) -> bool { false }
    fn managed_learning(&self) -> Option<&dyn ManagedLearning> { None }
    fn managed_learning_mut(&mut self) -> Option<&mut dyn ManagedLearning> { None }
    fn restored_output(&self) -> Option<&Option<ComponentValue>> { None }
    fn diagnostics(&self) -> Option<Json> { None }
    fn decision_state(&self) -> Json { self.snapshot() }
}

pub trait ComponentFactory: Send + Sync {
    /// True only if a current source image suffices to reconstruct this mathematical value.
    fn current_image_suffices(&self) -> bool {
        false
    }
    fn supports_live(&self) -> bool {
        true
    }
    fn descriptor(&self) -> ComponentDescriptor;
    fn create(&self, instance: &ComponentInstance) -> Result<Box<dyn CalculationComponent>>;
}

/// Static code/definition registry. It shares definitions, never state or computation.
#[derive(Default)]
pub struct ComponentRegistry {
    factories: BTreeMap<(String, String), Box<dyn ComponentFactory>>,
}

impl ComponentRegistry {
    pub fn new() -> ComponentRegistry {
        ComponentRegistry::default()
    }

    pub fn register(&mut self, factory: Box<dyn ComponentFactory>) -> Result<()> {
        let descriptor = factory.descriptor();
        descriptor.validate()?;
        let key = (descriptor.component_id.clone(), descriptor.semantic_version.clone());
        if self.factories.contains_key(&key) {
            return Err(EconError::DuplicateConflict {
                key: format!("component {}@{}", key.0, key.1),
            });
        }
        self.factories.insert(key, factory);
        Ok(())
    }

    pub fn describe(&self, component_id: &str, version: &str) -> Option<ComponentDescriptor> {
        self.factories
            .get(&(component_id.to_string(), version.to_string()))
            .map(|f| f.descriptor())
    }

    pub fn current_image_suffices(&self, id: &str, version: &str) -> bool {
        self.factories
            .get(&(id.to_owned(), version.to_owned()))
            .is_some_and(|f| f.current_image_suffices())
    }

    pub(crate) fn supports_live(&self, id: &str, version: &str) -> bool {
        self.factories.get(&(id.to_owned(), version.to_owned()))
            .is_some_and(|factory| factory.supports_live())
    }

    pub fn descriptors(&self) -> Vec<ComponentDescriptor> {
        self.factories.values().map(|f| f.descriptor()).collect()
    }

    pub fn contains(&self, component_id: &str, version: &str) -> bool {
        self.factories
            .contains_key(&(component_id.to_string(), version.to_string()))
    }
}

/// A compiled plan: instances created once, topological order fixed, only declared
/// components instantiated.
pub struct CompiledPlan {
    background_checkpoint: bool,
    managed_learning: bool,
    plan: CalculationPlan,
    order: Vec<String>,
    instances: BTreeMap<String, Box<dyn CalculationComponent>>,
    bindings: BTreeMap<String, Vec<InputBinding>>,
    channels: BTreeMap<String, Vec<ChannelKind>>,
    values: BTreeMap<String, ComponentValue>,
    source_aliases: BTreeMap<String, BTreeSet<String>>,
    declared_sources: BTreeMap<String, SourceBinding>,
    sources_bound: bool,
    checkpoint_sources: BTreeMap<String, BTreeSet<String>>,
    untrusted: BTreeSet<String>,
    calls: BTreeMap<String, u64>,
}

impl CompiledPlan {
    pub fn instance_unit(&self, id: &str) -> Option<ComponentUnit> {
        self.instances.get(id).map(|instance| instance.descriptor().output_unit)
    }
    /// Sum the state bounds of the actual parameterized instances.
    pub(crate) fn declared_state_bytes(&self) -> Result<u64> {
        self.instances.values().try_fold(0u64, |sum, instance| {
            sum.checked_add(instance.descriptor().max_state_bytes)
                .ok_or(EconError::Overflow("component plan state bounds"))
        })
    }

    pub(crate) fn declared_warmup_samples(&self) -> u64 {
        self.instances.values().map(|instance|instance.descriptor().warmup_samples).max().unwrap_or(0)
    }

    pub(crate) fn declared_event_work(&self) -> u64 {
        self.instances.values().fold(0u64, |sum, instance| {
            sum.saturating_add(instance.descriptor().max_work_per_event.max(1))
        })
    }

    pub(crate) fn bind_sources(&mut self, sources: &BTreeMap<String, SourceBinding>) {
        self.declared_sources = sources.clone();
        self.sources_bound = true;
        for component in self.instances.values_mut() {
            component.bind_sources(sources);
        }
        // Provenance includes both the direct update source and transitive upstream values.
        // A parameterless built-in such as funding_rate can read any declared funding alias;
        // source_aliases alone cannot describe that dependency for a downstream component.
        self.checkpoint_sources.clear();
        for id in &self.order {
            let mut allowed: BTreeSet<String> = sources.iter().filter(|(alias, binding)| {
                self.channels[id].contains(&binding.channel)
                    && (self.source_aliases[id].is_empty() || self.source_aliases[id].contains(*alias))
            }).map(|(alias, _)| alias.clone()).collect();
            for binding in &self.bindings[id] {
                if let InputSource::Upstream { instance_id, .. } = &binding.source {
                    if let Some(upstream) = self.checkpoint_sources.get(instance_id) {
                        allowed.extend(upstream.iter().cloned());
                    }
                }
            }
            self.checkpoint_sources.insert(id.clone(), allowed);
        }
    }

    pub(crate) fn set_deterministic_replay(&mut self, enabled: bool) {
        for component in self.instances.values_mut() {
            component.set_deterministic_replay(enabled);
        }
    }

    pub(crate) fn asynchronous_checkpoint(&self) -> bool {
        self.background_checkpoint
    }

    pub(crate) fn has_managed_learning(&self) -> bool {
        self.managed_learning
    }

    pub(crate) fn diagnostics(&self) -> Json {
        Json::Object(self.instances.iter().filter_map(|(id, instance)| {
            instance.diagnostics().map(|data| (id.clone(), data))
        }).collect())
    }

    pub fn compile(
        plan: &CalculationPlan,
        registry: &ComponentRegistry,
        limits: ComponentLimits,
    ) -> Result<CompiledPlan> {
        let max_nodes = if plan.max_nodes == 0 { limits.max_nodes } else { limits.max_nodes.min(plan.max_nodes) };
        if plan.instances.len() > max_nodes as usize {
            return Err(EconError::LimitExceeded {
                rule: "component_plan_nodes",
                limit: max_nodes.to_string(),
                observed: plan.instances.len().to_string(),
            });
        }
        if plan.max_nodes != 0 && plan.max_nodes > limits.max_nodes {
            return Err(EconError::LimitExceeded {
                rule: "declared_plan_nodes",
                limit: limits.max_nodes.to_string(),
                observed: plan.max_nodes.to_string(),
            });
        }
        let mut ids = BTreeSet::new();
        for instance in &plan.instances {
            if instance.instance_id.is_empty() || !ids.insert(instance.instance_id.clone()) {
                return Err(EconError::DuplicateConflict {
                    key: format!("component instance {}", instance.instance_id),
                });
            }
            if !registry.contains(&instance.component_id, &instance.semantic_version) {
                return Err(EconError::Unsupported(
                    "unknown component or version",
                ));
            }
        }
        // Validate edges and upstream bindings.
        let mut incoming: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for instance in &plan.instances {
            incoming.entry(instance.instance_id.clone()).or_default();
        }
        for (from, to) in &plan.edges {
            if !ids.contains(from) || !ids.contains(to) {
                return Err(EconError::InvalidInput("edge references unknown instance".into()));
            }
            incoming
                .entry(to.clone())
                .or_default()
                .insert(from.clone());
        }
        for instance in &plan.instances {
            for binding in &instance.inputs {
                if let InputSource::Upstream { instance_id, .. } = &binding.source {
                    if !ids.contains(instance_id) {
                        return Err(EconError::InvalidInput(format!(
                            "binding references unknown instance {instance_id}"
                        )));
                    }
                    incoming
                        .entry(instance.instance_id.clone())
                        .or_default()
                        .insert(instance_id.clone());
                }
            }
        }
        // Kahn topological sort; a cycle fails closed.
        let mut order = Vec::new();
        let mut remaining: BTreeSet<String> = ids.clone();
        let max_depth = if plan.max_depth == 0 { limits.max_depth } else { limits.max_depth.min(plan.max_depth) };
        let mut depth = 0usize;
        while !remaining.is_empty() {
            let ready: Vec<String> = remaining
                .iter()
                .filter(|id| {
                    incoming
                        .get(*id)
                        .map(|deps| deps.iter().all(|d| !remaining.contains(d)))
                        .unwrap_or(true)
                })
                .cloned()
                .collect();
            if ready.is_empty() {
                return Err(EconError::InvalidInput(
                    "component plan contains a cycle".into(),
                ));
            }
            depth += 1;
            if depth > max_depth as usize {
                return Err(EconError::LimitExceeded {
                    rule: "component_plan_depth",
                    limit: max_depth.to_string(),
                    observed: depth.to_string(),
                });
            }
            for id in ready {
                remaining.remove(&id);
                order.push(id);
            }
        }
        let mut compiled = CompiledPlan {
            background_checkpoint: false,
            managed_learning: false,
            plan: plan.clone(),
            order,
            instances: BTreeMap::new(),
            bindings: BTreeMap::new(),
            channels: BTreeMap::new(),
            values: BTreeMap::new(),
            declared_sources: BTreeMap::new(),
            sources_bound: false,
            checkpoint_sources: BTreeMap::new(),
            source_aliases: BTreeMap::new(),
            untrusted: BTreeSet::new(),
            calls: BTreeMap::new(),
        };
        for instance in &plan.instances {
            let factory = registry
                .factories
                .get(&(instance.component_id.clone(), instance.semantic_version.clone()))
                .ok_or(EconError::Unsupported("unknown component"))?;
            let component = factory.create(instance)?;
            if component.descriptor().output_unit == ComponentUnit::InstanceDependent {
                return Err(EconError::InvalidInput(format!("unresolved output unit for {}", instance.instance_id)));
            }
            if component.descriptor().max_state_bytes > limits.max_state_bytes_per_node {
                return Err(EconError::LimitExceeded {
                    rule: "component_state_bytes",
                    limit: limits.max_state_bytes_per_node.to_string(),
                    observed: component.descriptor().max_state_bytes.to_string(),
                });
            }
            compiled
                .channels
                .insert(instance.instance_id.clone(), component.descriptor().update_channels.clone());
            compiled
                .bindings
                .insert(instance.instance_id.clone(), instance.inputs.clone());
            compiled.background_checkpoint |= component.asynchronous_checkpoint();
            compiled.managed_learning |= component.managed_learning().is_some();
            compiled.instances.insert(instance.instance_id.clone(), component);
            compiled.calls.insert(instance.instance_id.clone(), 0);
        }
        for id in &compiled.order {
            let mut aliases = BTreeSet::new();
            let mut clocked = BTreeSet::new();
            for binding in &compiled.bindings[id] {
                match &binding.source {
                    InputSource::SourceField { alias, .. } => { aliases.insert(alias.clone()); }
                    InputSource::Upstream { instance_id, .. } if compiled.uses_decision_clock(instance_id) => {
                        clocked.insert(instance_id.clone());
                    }
                    _ => {}
                }
            }
            if !clocked.is_empty() {
                compiled.instances.get_mut(id).expect("compiled instance").bind_clocked_inputs(clocked);
            }
            for parent in &incoming[id] {
                aliases.extend(compiled.source_aliases[parent].iter().cloned());
            }
            compiled.source_aliases.insert(id.clone(), aliases);
        }
        Ok(compiled)
    }

    pub fn plan(&self) -> &CalculationPlan {
        &self.plan
    }

    pub fn calls(&self, instance_id: &str) -> u64 {
        self.calls.get(instance_id).copied().unwrap_or(0)
    }

    pub fn total_calls(&self) -> u64 {
        self.calls.values().sum()
    }

    pub fn values(&self) -> &BTreeMap<String, ComponentValue> {
        &self.values
    }

    pub(crate) fn uses_decision_clock(&self, id: &str) -> bool {
        self.instances.get(id).is_some_and(|component| component.uses_decision_clock())
    }

    pub(crate) fn advance_time(&mut self, now_ns: i64) {
        for id in &self.order {
            let component = self.instances.get_mut(id).expect("compiled instance");
            if let Some(mut value) = component.advance_time(now_ns) {
                if self.untrusted.contains(id) {
                    Self::invalidate(&mut value);
                }
                self.values.insert(id.clone(), value);
            }
        }
    }

    /// A source GAP affects mathematical validity even when later samples are observable.
    pub fn set_input_untrusted(&mut self, id: &str, blocked: bool) {
        if blocked {
            if self.untrusted.insert(id.to_owned()) {
                if let Some(instance) = self.instances.get_mut(id) {
                    instance.set_dependency_blocked(true);
                }
            }
            if let Some(value) = self.values.get_mut(id) {
                Self::invalidate(value);
            }
        } else if self.untrusted.remove(id) {
            if let Some(instance) = self.instances.get_mut(id) {
                instance.set_dependency_blocked(false);
            }
        }
    }

    fn invalidate(value: &mut ComponentValue) {
        value.state = ValueState::NotReady;
        value.numeric = None;
        value.reason = "QUALITY_DEPENDENCY_NOT_READY".into();
    }

    fn expire_operand(value: &mut ComponentValue, now_ns: i64, sources: &BTreeMap<String, SourceBinding>) {
        // A zero freshness window is enforced by decision-batch membership.
        if value.is_ready() && value.source_versions.iter().any(|version| {
            sources.get(&version.alias).is_none_or(|binding| {
                binding.freshness_ns > 0 && version.observed_at_ns.is_none_or(|at| {
                    at > now_ns || now_ns.saturating_sub(at) > binding.freshness_ns
                })
            })
        }) {
            value.state = ValueState::Unknown;
            value.numeric = None;
            value.reason = "UPSTREAM_SOURCE_STALE".into();
        }
    }

    /// Update only instances whose declared input channel matches this event.
    pub fn update(&mut self, event: &NormalizedMarketEvent) -> Result<Vec<(String, ComponentValue)>> {
        let mut produced = Vec::new();
        for id in &self.order {
            let declared = self.channels.get(id).cloned().unwrap_or_default();
            let aliases = &self.source_aliases[id];
            if !declared.contains(&event.kind)
                || (!aliases.is_empty() && !aliases.contains(&event.binding.alias))
            {
                let component = self.instances.get_mut(id).expect("compiled instance");
                if let Some(mut value) = component.advance_time(event.available_at_ns) {
                    if self.untrusted.contains(id) {
                        Self::invalidate(&mut value);
                    }
                    self.values.insert(id.clone(), value);
                }
                continue;
            }
            if !self.instances[id].accepts_trigger(event) {
                // Preserve the original operands and their times. A new upstream
                // quote cannot refresh the spread without its direct quote.
                if self.sources_bound {
                    if let Some(value) = self.values.get_mut(id) {
                        Self::expire_operand(value, event.available_at_ns, &self.declared_sources);
                    }
                }
                continue;
            }
            // Only declared upstream dependencies participate in this instance's
            // input. Passing every current value would contaminate provenance and
            // freshness with unrelated sources.
            let upstream: BTreeMap<String, ComponentValue> = self
                .bindings
                .get(id)
                .map(|bindings| {
                    bindings
                        .iter()
                        .filter_map(|binding| match &binding.source {
                            InputSource::Upstream { instance_id, .. } => self
                                .values
                                .get(instance_id)
                                .cloned()
                                .map(|mut value| {
                                    if self.sources_bound {
                                        Self::expire_operand(&mut value, event.available_at_ns, &self.declared_sources);
                                    }
                                    (instance_id.clone(), value)
                                }),
                            InputSource::SourceField { .. } => None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            let input = ComponentInput {
                event,
                upstream: &upstream,
            };
            let component = self.instances.get_mut(id).expect("compiled instance");
            let mut value = component.update(&input)?;
            if self.untrusted.contains(id) {
                Self::invalidate(&mut value);
            }
            if value.source_versions.is_empty() && value.state == ValueState::Ready {
                return Err(EconError::InvalidInput(format!(
                    "component {id} produced READY without source provenance"
                )));
            }
            self.values.insert(id.clone(), value.clone());
            *self.calls.get_mut(id).expect("call counter") += 1;
            produced.push((id.clone(), value));
        }
        Ok(produced)
    }

    pub fn snapshot(&self) -> Json {
        self.state_document(false)
    }

    pub(crate) fn decision_state(&self) -> Json {
        self.state_document(true)
    }

    pub(crate) fn freeze_snapshot(&self) -> FrozenJson {
        let instances: Vec<_> = self.instances.iter()
            .map(|(id, component)| (id.clone(), component.freeze_snapshot())).collect();
        let header = self.state_header(false);
        FrozenJson::new(move || header.clone().set("instances", Json::array(instances.iter()
            .map(|(id, state)| Json::object().set("instance_id", Json::str(id.clone()))
                .set("state", state.materialize())).collect())))
    }

    fn state_document(&self, decision: bool) -> Json {
        let mut instances = Vec::new();
        for (id, component) in &self.instances {
            instances.push(
                Json::object()
                    .set("instance_id", Json::str(id.clone()))
                    .set("state", if decision { component.decision_state() } else { component.snapshot() }),
            );
        }
        self.state_header(decision).set("instances", Json::array(instances))
    }

    fn state_header(&self, decision: bool) -> Json {
        let document = Json::object()
            // Preserve the existing canonical decision and checkpoint formats.
            .set("schema", Json::str(if decision { "myrmeon-component-state/1" } else { "myrmeon-component-state/3" }))
            .set("plan_digest", Json::str(self.plan.digest().hex()));
        if decision {
            document
        } else {
            document
                .set("values", Json::Object(self.values.iter().map(|(id, value)|
                    (id.clone(), value.checkpoint_json())).collect()))
                .set("untrusted", Json::array(self.untrusted.iter().cloned().map(Json::str).collect()))
        }
    }

    pub fn restore(&mut self, state: &Json) -> Result<()> {
        if state.str_field("schema")? != "myrmeon-component-state/3" {
            return Err(EconError::InvalidInput(
                "COMPONENT_CHECKPOINT_OUTPUTS_REQUIRED: legacy component checkpoints cannot prove visible-output equivalence; replay source history or use approved reinitialization".into(),
            ));
        }
        let expected = self.plan.digest();
        let observed = Digest::parse_hex(state.str_field("plan_digest")?)?;
        if expected != observed {
            return Err(EconError::InvalidInput(
                "component state belongs to a different plan".into(),
            ));
        }
        let rows = state
            .get("instances")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing component instances".into()))?;
        let mut restored_ids = BTreeSet::new();
        for item in rows {
            let id = item.str_field("instance_id")?;
            if !self.instances.contains_key(id) || !restored_ids.insert(id.to_owned()) {
                return Err(EconError::InvalidJson("duplicate or unknown checkpoint component instance".into()));
            }
            if item.get("state").is_none() {
                return Err(EconError::InvalidJson("missing component state".into()));
            }
        }
        if restored_ids.len() != self.instances.len() {
            return Err(EconError::InvalidJson("checkpoint component instance set is incomplete".into()));
        }
        let mut untrusted = BTreeSet::new();
        for item in state.get("untrusted").and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing checkpoint quality mask".into()))?
        {
            let id = item.as_str().ok_or_else(|| EconError::InvalidJson("invalid checkpoint quality mask".into()))?;
            if !self.instances.contains_key(id) || !untrusted.insert(id.to_owned()) {
                return Err(EconError::InvalidJson("duplicate or unknown blocked component".into()));
            }
        }
        let mut values = BTreeMap::new();
        for (id, raw) in state.get("values").and_then(Json::as_object)
            .ok_or_else(|| EconError::InvalidJson("missing checkpoint visible outputs".into()))?
        {
            let component = self.instances.get(id)
                .ok_or_else(|| EconError::InvalidJson("output for unknown checkpoint component".into()))?;
            let value = ComponentValue::from_json(raw)?;
            if value.unit != component.descriptor().output_unit
                || (untrusted.contains(id) && value.is_ready())
                || value.source_versions.iter().any(|version| {
                    if self.sources_bound {
                        !self.declared_sources.contains_key(&version.alias)
                            || self.checkpoint_sources.get(id)
                                .is_none_or(|allowed| !allowed.contains(&version.alias))
                    } else {
                        // Standalone CompiledPlan is a public API with no source manifest.
                        // Its explicit input graph is still authoritative; parameterless
                        // components cannot invent a stricter declaration at restore time.
                        let allowed = &self.source_aliases[id];
                        version.alias.is_empty()
                            || (!allowed.is_empty() && !allowed.contains(&version.alias))
                    }
                })
            {
                return Err(EconError::InvalidJson("checkpoint output unit, provenance or quality mismatch".into()));
            }
            values.insert(id.clone(), value);
        }
        // Validate all envelope fields before mutating component instances. A component-level
        // restore failure still rejects the whole engine; callers must not use it afterward.
        for item in rows {
            let id = item.str_field("instance_id")?;
            let component = self
                .instances
                .get_mut(id)
                .ok_or_else(|| EconError::NotFound { what: "component instance" })?;
            component.restore(
                item.get("state")
                    .ok_or_else(|| EconError::InvalidJson("missing component state".into()))?,
            )?;
            component.set_dependency_blocked(untrusted.contains(id));
        }
        // The outer map is authoritative, including deliberately missing/invalid outputs.
        // Do not resurrect an internal component output after a quality boundary, and do not
        // feed old market events through an update merely to reconstruct an output.
        self.values = values;
        self.untrusted = untrusted;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixed::{Cash, Price, Qty};
    use crate::market::{Continuity, MarketPayload, SourceBinding};
    use crate::ids::{InstrumentId, Product, VenueId};
    use crate::time::{LogicalTime, TimelineId};

    #[test]
    fn consolidated_checkpoint_keeps_each_operand_time_without_rewriting_decision_json() {
        let value = ComponentValue {
            state: ValueState::Ready, numeric: Some(1), unit: ComponentUnit::Ratio,
            cut_digest: Digest::of(b"sample"), available_at_ns: 20,
            reason: String::new(),
            source_versions: vec![
                SourceVersion { alias: "a".into(), source_generation: 1, source_sequence: 1, observed_at_ns: Some(10) },
                SourceVersion { alias: "b".into(), source_generation: 1, source_sequence: 1, observed_at_ns: Some(20) },
            ],
        };
        let stored = value.checkpoint_json();
        let restored = ComponentValue::from_json(&stored).unwrap();
        assert_eq!(restored, value);
        assert_eq!(restored.to_json(), value.to_json());
        let legacy = ComponentValue::from_json(&value.to_json()).unwrap();
        assert!(legacy.source_versions.iter().all(|version| version.observed_at_ns.is_none()));
    }

    fn descriptor(id: &str, channels: Vec<ChannelKind>) -> ComponentDescriptor {
        ComponentDescriptor {
            component_id: id.into(),
            semantic_version: "1".into(),
            implementation_digest: Digest::of(id.as_bytes()),
            parameters_schema: Json::object(),
            input_ports: vec![InputPortSpec {
                name: "in".into(),
                accepted_units: vec![ComponentUnit::Price],
                required: true,
                accepted_channels: channels.clone(),
            }],
            output_unit: ComponentUnit::Price,
            output_precision_digits: 8,
            update_channels: channels,
            warmup_samples: 0,
            state_schema_version: "s/1".into(),
            restore_policy: "EXACT".into(),
            max_state_bytes: 1024,
            max_work_per_event: 16,
        }
    }

    struct CopyComponent {
        descriptor: ComponentDescriptor,
        last: Option<i128>,
    }

    impl CalculationComponent for CopyComponent {
        fn instance_id(&self) -> &str {
            "copy"
        }
        fn descriptor(&self) -> &ComponentDescriptor {
            &self.descriptor
        }
        fn update(&mut self, input: &ComponentInput<'_>) -> Result<ComponentValue> {
            let value = match &input.event.payload {
                MarketPayload::Trade { price, .. } => price.raw() as i128,
                _ => return Ok(ComponentValue::unknown(input.event, "not a trade")),
            };
            self.last = Some(value);
            Ok(ComponentValue::ready(value, ComponentUnit::Price, input.event))
        }
        fn snapshot(&self) -> Json {
            Json::object().set("last", match self.last { Some(v) => Json::str(Cash(v).to_canonical()), None => Json::Null })
        }
        fn restore(&mut self, _state: &Json) -> Result<()> {
            Ok(())
        }
    }

    struct CopyFactory {
        descriptor: ComponentDescriptor,
    }

    impl ComponentFactory for CopyFactory {
        fn descriptor(&self) -> ComponentDescriptor {
            self.descriptor.clone()
        }
        fn create(&self, _instance: &ComponentInstance) -> Result<Box<dyn CalculationComponent>> {
            Ok(Box::new(CopyComponent {
                descriptor: self.descriptor.clone(),
                last: None,
            }))
        }
    }

    fn trade_event(seq: u64, price: &str) -> NormalizedMarketEvent {
        NormalizedMarketEvent {
            binding: SourceBinding {
                alias: "spot-trade".into(),
                venue: VenueId::new("binance-spot").unwrap(),
                product: Product::Spot,
                instrument: InstrumentId::new("BTCUSDT").unwrap(),
                channel: ChannelKind::Trade,
                schema_version: "s/1".into(),
                required_fields: vec!["price".into()],
                required_depth: 0,
                freshness_ns: 0,
                authorized_scope: "data:spot".into(),
            },
            kind: ChannelKind::Trade,
            schema_version: "s/1".into(),
            native_occurrence_id: format!("t-{seq}"),
            source_sequence: seq,
            source_generation: 1,
            occurred_at_ns: Some(seq as i64),
            received_at_ns: seq as i64,
            available_at_ns: seq as i64,
            logical_time: LogicalTime::new(TimelineId::new("tl").unwrap(), seq as i64),
            provenance: "fixture".into(),
            rules_version: "r/1".into(),
            continuity: Continuity::complete(),
            payload: MarketPayload::Trade {
                price: Price::parse(price).unwrap(),
                qty: Qty::parse("1").unwrap(),
                side: None,
            },
        }
    }

    fn s02_quote(alias: &str, at: u64, ask: &str) -> NormalizedMarketEvent {
        let mut event = trade_event(at, "100");
        event.binding.alias = alias.into();
        event.binding.channel = ChannelKind::Quote;
        event.binding.required_fields = vec!["best_bid".into(), "best_ask".into()];
        event.binding.freshness_ns = 5;
        event.kind = ChannelKind::Quote;
        event.payload = MarketPayload::Quote {
            bid: Some(Price::parse(if alias == "a" { "100" } else { "99" }).unwrap()),
            ask: Some(Price::parse(ask).unwrap()),
        };
        event
    }

    fn s02_plan(kind: &str) -> CompiledPlan {
        let field = |port: &str, alias: &str, field: &str| InputBinding {
            port: port.into(),
            source: InputSource::SourceField { alias: alias.into(), field: field.into() },
        };
        let mut plan = CalculationPlan::empty();
        plan.instances = vec![
            ComponentInstance {
                instance_id: "ask".into(),
                component_id: "raw_field".into(),
                semantic_version: "1".into(),
                parameters: Json::object().set("field", Json::str("best_ask")),
                inputs: vec![field("in", "b", "best_ask")],
            },
            ComponentInstance {
                instance_id: "mixed".into(),
                component_id: kind.into(),
                semantic_version: "1".into(),
                parameters: Json::object(),
                inputs: vec![field("bid", "a", "best_bid"), InputBinding {
                    port: "ask".into(),
                    source: InputSource::Upstream { instance_id: "ask".into(), port: "out".into() },
                }],
            },
        ];
        let registry = crate::strategy::builtins::registry().unwrap();
        let mut compiled = CompiledPlan::compile(&plan, &registry, ComponentLimits::default()).unwrap();
        compiled.bind_sources(&BTreeMap::from([
            ("a".into(), s02_quote("a", 1, "110").binding),
            ("b".into(), s02_quote("b", 1, "101").binding),
        ]));
        compiled
    }

    fn s02_resume(kind: &str, live: &CompiledPlan) -> CompiledPlan {
        let mut resumed = s02_plan(kind);
        resumed.restore(&live.snapshot()).unwrap();
        assert_eq!(live.values(), resumed.values());
        resumed
    }

    fn s02_step(live: &mut CompiledPlan, resumed: &mut CompiledPlan, event: NormalizedMarketEvent) {
        assert_eq!(live.update(&event).unwrap(), resumed.update(&event).unwrap());
        assert_eq!(live.values(), resumed.values());
        assert_eq!(live.decision_state(), resumed.decision_state());
    }

    fn s02_check_trigger(kind: &str, initial: i128, updated: i128) {
        let mut live = s02_plan(kind);
        live.update(&s02_quote("b", 1, "101")).unwrap();
        live.update(&s02_quote("a", 2, "110")).unwrap();
        let saved = live.values()["mixed"].clone();
        assert_eq!(saved.require_ready().unwrap(), initial);
        assert_eq!(saved.source_versions.len(), 2);
        let mut resumed = s02_resume(kind, &live);
        let event = s02_quote("b", 3, "103");
        let produced = live.update(&event).unwrap();
        assert_eq!(produced, resumed.update(&event).unwrap());
        assert_eq!(produced.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["ask"]);
        assert_eq!(live.values(), resumed.values());
        assert_eq!(live.decision_state(), resumed.decision_state());
        assert_eq!(live.values()["ask"].numeric, Some(10_300_000_000));
        assert_eq!(live.values()["mixed"], saved);
        s02_step(&mut live, &mut resumed, s02_quote("a", 4, "110"));
        let next = &live.values()["mixed"];
        assert_eq!(next.require_ready().unwrap(), updated);
        assert_eq!(next.source_versions.len(), 2);
        for (alias, at) in [("a", 4), ("b", 3)] {
            assert!(next.source_versions.contains(&SourceVersion {
                alias: alias.into(), source_generation: 1, source_sequence: at,
                observed_at_ns: Some(at as i64),
            }));
        }
    }

    #[test]
    fn s02_mixed_spread_trigger() {
        s02_check_trigger("spread", 100_000_000, 300_000_000);
    }

    #[test]
    fn s02_mixed_spread_ratio_trigger() {
        s02_check_trigger("spread_ratio", 995_025, 2_955_665);
    }

    #[test]
    fn s02_direct_first_waits_for_next_direct_quote() {
        for kind in ["spread", "spread_ratio"] {
            let mut live = s02_plan(kind);
            live.update(&s02_quote("a", 1, "110")).unwrap();
            let mut resumed = s02_resume(kind, &live);
            s02_step(&mut live, &mut resumed, s02_quote("b", 2, "101"));
            assert!(!live.values()["mixed"].is_ready());
            s02_step(&mut live, &mut resumed, s02_quote("a", 3, "110"));
            assert!(live.values()["mixed"].is_ready());
        }
    }

    #[test]
    fn s02_upstream_only_expiry_keeps_original_provenance_until_direct_update() {
        for kind in ["spread", "spread_ratio"] {
            let mut live = s02_plan(kind);
            live.update(&s02_quote("b", 1, "101")).unwrap();
            live.update(&s02_quote("a", 2, "110")).unwrap();
            let saved = live.values()["mixed"].clone();
            let mut resumed = s02_resume(kind, &live);
            s02_step(&mut live, &mut resumed, s02_quote("b", 6, "102"));
            assert_eq!(live.values()["mixed"], saved);
            s02_step(&mut live, &mut resumed, s02_quote("b", 8, "103"));
            let expired = &live.values()["mixed"];
            assert_eq!(expired.state, ValueState::Unknown);
            assert_eq!(expired.numeric, None);
            assert_eq!(expired.source_versions, saved.source_versions);
            assert_eq!(expired.available_at_ns, saved.available_at_ns);
            let mut resumed = s02_resume(kind, &live);
            s02_step(&mut live, &mut resumed, s02_quote("a", 9, "110"));
            assert!(live.values()["mixed"].is_ready());
        }
    }

    #[test]
    fn s02_gap_and_expired_ask_cannot_resurrect_saved_spread() {
        for kind in ["spread", "spread_ratio"] {
            for gap in [true, false] {
                let mut live = s02_plan(kind);
                live.update(&s02_quote("b", 1, "101")).unwrap();
                live.update(&s02_quote("a", 2, "110")).unwrap();
                assert!(live.values()["mixed"].is_ready());
                if gap {
                    live.set_input_untrusted("mixed", true);
                } else {
                    // The previous ask is now older than the five-nanosecond limit.
                    live.update(&s02_quote("a", 7, "110")).unwrap();
                }
                assert!(!live.values()["mixed"].is_ready());
                let mut resumed = s02_resume(kind, &live);
                if gap {
                    live.set_input_untrusted("mixed", false);
                    resumed.set_input_untrusted("mixed", false);
                }
                let at = if gap { 3 } else { 8 };
                s02_step(&mut live, &mut resumed, s02_quote("b", at, "103"));
                assert!(!live.values()["mixed"].is_ready());
                s02_step(&mut live, &mut resumed, s02_quote("a", at + 1, "110"));
                assert!(live.values()["mixed"].is_ready());
            }
        }
    }

    #[test]
    fn empty_plan_is_valid_and_calls_nothing() {
        let registry = ComponentRegistry::new();
        let plan = CalculationPlan::empty();
        let mut compiled = CompiledPlan::compile(&plan, &registry, ComponentLimits::default()).unwrap();
        assert_eq!(compiled.update(&trade_event(1, "100")).unwrap().len(), 0);
        assert_eq!(compiled.total_calls(), 0);
    }

    #[test]
    fn only_declared_components_run_and_only_on_declared_channels() {
        let mut registry = ComponentRegistry::new();
        registry
            .register(Box::new(CopyFactory {
                descriptor: descriptor("copy", vec![ChannelKind::Trade]),
            }))
            .unwrap();
        let plan = CalculationPlan {
            plan_id: "p1".into(),
            artifact_digest: Digest::of(b"artifact"),
            instances: vec![ComponentInstance {
                instance_id: "copy-1".into(),
                component_id: "copy".into(),
                semantic_version: "1".into(),
                parameters: Json::object(),
                inputs: vec![],
            }],
            edges: vec![],
            max_nodes: 4,
            max_depth: 2,
        };
        let mut compiled = CompiledPlan::compile(&plan, &registry, ComponentLimits::default()).unwrap();
        let produced = compiled.update(&trade_event(1, "100")).unwrap();
        assert_eq!(produced.len(), 1);
        assert_eq!(compiled.calls("copy-1"), 1);
        // A quote event does not update the trade component.
        let mut quote = trade_event(2, "100");
        quote.kind = ChannelKind::Quote;
        quote.payload = MarketPayload::Quote {
            bid: Some(Price::parse("99").unwrap()),
            ask: Some(Price::parse("100").unwrap()),
        };
        assert!(compiled.update(&quote).unwrap().is_empty());
        assert_eq!(compiled.calls("copy-1"), 1);
        // Snapshot round-trip.
        let snap = compiled.snapshot();
        compiled.restore(&snap).unwrap();
    }

    #[test]
    fn large_component_state_respects_explicit_budget() {
        let mut large = descriptor("large", vec![ChannelKind::Trade]);
        large.max_state_bytes = 2 * 1024 * 1024;
        let mut registry = ComponentRegistry::new();
        registry.register(Box::new(CopyFactory { descriptor: large })).unwrap();
        let mut plan = CalculationPlan::empty();
        plan.instances.push(ComponentInstance {
            instance_id: "large-1".into(), component_id: "large".into(),
            semantic_version: "1".into(), parameters: Json::object(), inputs: vec![],
        });
        let compiled = CompiledPlan::compile(&plan, &registry, ComponentLimits::default()).unwrap();
        assert_eq!(compiled.declared_state_bytes().unwrap(), 2 * 1024 * 1024);
        let mut second = plan.instances[0].clone();
        second.instance_id = "large-2".into();
        plan.instances.push(second);
        plan.max_depth = 1;
        let parallel = CompiledPlan::compile(&plan, &registry, ComponentLimits::default()).unwrap();
        assert_eq!(parallel.declared_state_bytes().unwrap(), 4 * 1024 * 1024);
        plan.edges.push(("large-1".into(), "large-2".into()));
        assert!(matches!(CompiledPlan::compile(&plan, &registry, ComponentLimits::default()),
            Err(EconError::LimitExceeded { rule: "component_plan_depth", .. })));
        plan.max_depth = 2;
        let limited = ComponentLimits { max_state_bytes_per_node: 1_000_000, ..Default::default() };
        assert!(matches!(CompiledPlan::compile(&plan, &registry, limited),
            Err(EconError::LimitExceeded { rule: "component_state_bytes", .. })));
    }

    #[test]
    fn cycle_and_unknown_component_are_rejected() {
        let mut registry = ComponentRegistry::new();
        registry
            .register(Box::new(CopyFactory {
                descriptor: descriptor("copy", vec![ChannelKind::Trade]),
            }))
            .unwrap();
        let unknown = CalculationPlan {
            plan_id: "p".into(),
            artifact_digest: Digest::ZERO,
            instances: vec![ComponentInstance {
                instance_id: "x".into(),
                component_id: "nope".into(),
                semantic_version: "1".into(),
                parameters: Json::object(),
                inputs: vec![],
            }],
            edges: vec![],
            max_nodes: 4,
            max_depth: 2,
        };
        assert!(CompiledPlan::compile(&unknown, &registry, ComponentLimits::default()).is_err());

        let cycle = CalculationPlan {
            plan_id: "p".into(),
            artifact_digest: Digest::ZERO,
            instances: vec![
                ComponentInstance {
                    instance_id: "a".into(),
                    component_id: "copy".into(),
                    semantic_version: "1".into(),
                    parameters: Json::object(),
                    inputs: vec![InputBinding {
                        port: "in".into(),
                        source: InputSource::Upstream { instance_id: "b".into(), port: "out".into() },
                    }],
                },
                ComponentInstance {
                    instance_id: "b".into(),
                    component_id: "copy".into(),
                    semantic_version: "1".into(),
                    parameters: Json::object(),
                    inputs: vec![InputBinding {
                        port: "in".into(),
                        source: InputSource::Upstream { instance_id: "a".into(), port: "out".into() },
                    }],
                },
            ],
            edges: vec![],
            max_nodes: 4,
            max_depth: 2,
        };
        assert!(CompiledPlan::compile(&cycle, &registry, ComponentLimits::default()).is_err());
    }
}
