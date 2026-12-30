//! Agent-driven component plan runtime for `myrmeon-core` (supplement MC/1, MC-02/MC-03).
//!
//! [`ComponentPlanEngine`] replaces the fixed fast/slow EMA operands with a compiled,
//! bounded, acyclic calculation plan:
//!
//! * installation compiles the declared plan against the static builtin registry,
//!   validates every declared source binding and input port, and rejects unknown
//!   components/versions, cycles, missing bindings, undeclared sources and plans that
//!   exceed the declared resource budget;
//! * runtime updates only the declared instances and only when their declared input
//!   channel produces an event (zero calls for undeclared components);
//! * rules observe declared component outputs and declared raw source fields through
//!   strong Kleene three-valued logic (`TRUE`/`FALSE`/`UNKNOWN`): only `TRUE` may
//!   trigger an action, missing/stale/invalid values never default to zero;
//! * a step whose events hit none of the manifest's declared decision channels returns
//!   no actions at all (an indicator update never mints an order by itself);
//! * component state and per-source cursors are snapshot/restore capable with value
//!   semantics identical in BACKTEST, PAPER and LIVE_CONTROLLED paths that share it.

use super::{
    CmpOp, DecisionDraft, Expr, Operand, Program, RuleAction, StrategyEngine,
    StrategyInput, StrategyManifest, WorkerState, COMPONENT_MANIFEST_SCHEMA,
    COMPONENT_OPERATOR_SET_VERSION, COMPONENT_STATE_SCHEMA,
};
use crate::component::{
    CalculationPlan, CompiledPlan, ComponentLimits, ComponentRegistry, ComponentUnit,
    ComponentValue, FrozenJson, InputSource, ValueState,
};
use crate::error::{EconError, Result};
use crate::event::{Action, DecisionReceipt, MarketCut};
use crate::fixed::{Cash, Price, Qty};
use crate::ids::{Digest, InstrumentId, Product, Side, VenueId};
use crate::json::Json;
use crate::market::{ChannelKind, MarketPayload, NormalizedMarketEvent, SourceBinding};
use crate::strategy::builtins;
use crate::time::{LogicalClock, LogicalTime};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Snapshot schema for the component plan runtime state.
pub const PLAN_STATE_SCHEMA: &str = "myrmeon-plan-state/1";

/// Strong Kleene truth value used by the versioned rule IR (b13 `TruthValue`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TruthValue {
    True,
    False,
    Unknown,
}

impl TruthValue {
    pub fn as_str(self) -> &'static str {
        match self {
            TruthValue::True => "TRUE",
            TruthValue::False => "FALSE",
            TruthValue::Unknown => "UNKNOWN",
        }
    }
}

/// Execution authority of a strategy instance. Data bindings never imply execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionScope {
    pub venue: VenueId,
    pub instrument: InstrumentId,
    pub product: Product,
}

#[derive(Debug, Clone)]
struct SourceCursor {
    generation: u64,
    sequence: u64,
    occurrence: String,
    producer: Arc<ProducerIdentity>,
}

#[derive(Debug, Clone)]
struct SourceBoundary {
    generation: u64,
    producer: Arc<ProducerIdentity>,
}

/// The producer namespace exposed by the existing normalized-event contract. Generation
/// counters are comparable for an alias and its matching book-repair siblings, never
/// across independent markets or arbitrarily across non-book channels.
/// There is deliberately no fabricated Reader instance id: the wire contract has none.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ProducerIdentity {
    venue: String,
    product: String,
    instrument: String,
    authorized_scope: String,
    schema_version: String,
    provenance: String,
    timeline: String,
}

impl ProducerIdentity {
    fn from_event(event: &NormalizedMarketEvent) -> Self {
        Self {
            venue: event.binding.venue.as_str().into(),
            product: event.binding.product.as_str().into(),
            instrument: event.binding.instrument.as_str().into(),
            authorized_scope: event.binding.authorized_scope.clone(),
            schema_version: event.schema_version.clone(),
            provenance: event.provenance.clone(),
            timeline: event.logical_time.timeline_id.as_str().into(),
        }
    }

    fn matches_binding(&self, binding: &SourceBinding) -> bool {
        self.venue == binding.venue.as_str()
            && self.product == binding.product.as_str()
            && self.instrument == binding.instrument.as_str()
            && self.authorized_scope == binding.authorized_scope
            && self.schema_version == binding.schema_version
    }

    fn matches_event(&self, event: &NormalizedMarketEvent) -> bool {
        self.matches_binding(&event.binding)
            && self.schema_version == event.schema_version
            && self.provenance == event.provenance
            && self.timeline == event.logical_time.timeline_id.as_str()
    }

    fn to_json(&self) -> Json {
        Json::object()
            .set("venue", Json::str(&self.venue))
            .set("product", Json::str(&self.product))
            .set("instrument", Json::str(&self.instrument))
            .set("authorized_scope", Json::str(&self.authorized_scope))
            .set("schema_version", Json::str(&self.schema_version))
            .set("provenance", Json::str(&self.provenance))
            .set("timeline", Json::str(&self.timeline))
    }

    fn from_json(value: &Json) -> Result<Self> {
        Ok(Self {
            venue: value.str_field("venue")?.into(),
            product: value.str_field("product")?.into(),
            instrument: value.str_field("instrument")?.into(),
            authorized_scope: value.str_field("authorized_scope")?.into(),
            schema_version: value.str_field("schema_version")?.into(),
            provenance: value.str_field("provenance")?.into(),
            timeline: value.str_field("timeline")?.into(),
        })
    }
}

/// Per-source consumption cursor and visible-fact cache used for freshness and repair
/// (never a source of fabricated values: absent/invalid facts stay `UNKNOWN`).
#[derive(Default)]
struct PlanRuntimeState {
    position_window: super::economic::PositionWindow,
    // Keep a triggered stop through partial fills and pending venue evidence.
    // A take-profit still needs its price condition on each decision.
    stop_side: i64,
    cursors: BTreeMap<String, SourceCursor>,
    facts: BTreeMap<String, NormalizedMarketEvent>,
    updates: u64,
    last_accepted_cursor: u64,
    registers: BTreeMap<String, Option<i128>>,
    missed_triggers: BTreeMap<String, (u64,u64)>,
    source_boundaries: BTreeMap<String, SourceBoundary>,
}

/// Compiled component plan engine. One instance per strategy worker; component state is
/// private to that engine and never shared across strategies.
pub struct ComponentPlanEngine {
    tracks_position: bool,
    external: Option<super::custom::External>,
    callback_baseline_end: usize,
    pub callback_memory: Option<Json>,
    untrusted_sources: BTreeSet<String>,
    program: Program,
    protection: Option<usize>,
    last_protection_leg: Option<&'static str>,
    adaptive_program: Option<Digest>,
    manifest: Option<StrategyManifest>,
    compiled: Option<CompiledPlan>,
    scope: Option<ExecutionScope>,
    bindings: Vec<SourceBinding>,
    binding_index: BTreeMap<String, SourceBinding>,
    decision_channels: Vec<ChannelKind>,
    runtime: PlanRuntimeState,
}

/// Evaluation context handed to the versioned rule IR. It is constructed only inside the
/// engine so the visibility/freshness policy cannot be bypassed by a caller.
pub struct EvalContext<'a> {
    execution: Option<&'a MarketCut>,
    custom: Option<super::custom::Outputs>,
    input: &'a StrategyInput,
    outputs: &'a BTreeMap<String, ComponentValue>,
    now_ns: i64,
    engine: &'a ComponentPlanEngine,
}

impl ComponentPlanEngine {
    /// Ephemeral metadata, never used as authorization or strategy state.
    pub fn protection_leg(&self) -> Option<&'static str> { self.last_protection_leg }
    /// The caller must opt into a driver explicitly. No program provides a path or executable.
    pub fn bind_replay_callback(&mut self, driver: super::custom::External) -> Result<()> {
        if self.manifest.is_some() || !self.program.requires_external_strategy() || self.external.is_some() {
            return Err(EconError::Unsupported("external replay callback binding mismatch"));
        }
        self.external = Some(driver);
        Ok(())
    }

    pub fn event_spec(&self) -> Option<&super::custom::Spec> {
        self.program.custom().filter(|s| s.events)
    }
    pub fn new(program: Program) -> Result<ComponentPlanEngine> {
        let tracks_position = super::economic::PositionWindow::requested(&program.to_json());
        let adaptive_program = (tracks_position || program.rules.iter()
            .any(|rule| matches!(rule.action, RuleAction::Custom(_) | RuleAction::SetState { .. } | RuleAction::Protect { .. } | RuleAction::TargetPosition { .. })))
            .then(|| program.digest());
        Ok(ComponentPlanEngine {
            last_protection_leg: None,
            tracks_position,
            external: None,
            callback_baseline_end: program.callback_baseline_end(),
            callback_memory: program.custom().filter(|s|s.events).map(|_| Json::object()
                .set("schema",Json::str("external/1")).set("state",Json::str(""))
                .set("epoch",Json::int(0)).set("sequence",Json::int(0))
                .set("program",Json::str(program.digest().hex()))),
            untrusted_sources: BTreeSet::new(),
            protection: program.rules.iter().position(|r|matches!(r.action,RuleAction::Protect{..})),
            adaptive_program,
            program,
            manifest: None,
            compiled: None,
            scope: None,
            bindings: Vec::new(),
            binding_index: BTreeMap::new(),
            decision_channels: Vec::new(),
            runtime: PlanRuntimeState::default(),
        })
    }

    /// Declare the execution authority scope. Product comes from the approved execution
    /// scope only; data source products never grant execution permission.
    pub fn set_execution_scope(&mut self, scope: ExecutionScope) -> Result<()> {
        if scope.product == Product::Perpetual {
            // The candidate keeps Perp execution behind its own approved scope; the plan
            // engine itself stays product-agnostic but records the declared product.
        }
        self.scope = Some(scope);
        Ok(())
    }

    pub fn execution_scope(&self) -> Option<&ExecutionScope> {
        self.scope.as_ref()
    }

    pub fn is_installed(&self) -> bool {
        self.manifest.is_some() && self.compiled.is_some()
    }

    /// The installed calculation plan (for state/report identity).
    pub fn plan(&self) -> Option<&CalculationPlan> {
        self.compiled.as_ref().map(|compiled| compiled.plan())
    }

    pub fn manifest(&self) -> Option<&StrategyManifest> {
        self.manifest.as_ref()
    }

    pub fn component_calls(&self, instance_id: &str) -> u64 {
        self.compiled
            .as_ref()
            .map(|compiled| compiled.calls(instance_id))
            .unwrap_or(0)
    }

    pub fn instance_unit(&self, instance_id: &str) -> Option<crate::component::ComponentUnit> {
        self.compiled.as_ref()?.instance_unit(instance_id)
    }

    pub fn total_component_calls(&self) -> u64 {
        self.compiled
            .as_ref()
            .map(|compiled| compiled.total_calls())
            .unwrap_or(0)
    }

    pub fn values(&self) -> &BTreeMap<String, ComponentValue> {
        static EMPTY: std::sync::OnceLock<BTreeMap<String, ComponentValue>> =
            std::sync::OnceLock::new();
        match self.compiled.as_ref() {
            Some(compiled) => compiled.values(),
            None => EMPTY.get_or_init(BTreeMap::new),
        }
    }

    /// Block or unblock one declared raw source for decision/component use.
    ///
    /// Entering the blocked state is a quality boundary: the retained visible-fact cache for
    /// that source is invalidated. A later unblock only means the source is trusted again;
    /// it must not make pre-boundary data readable through the freshness fallback.
    pub fn set_source_untrusted(&mut self, alias: &str, blocked: bool) {
        if blocked {
            self.runtime.facts.remove(alias);
            self.untrusted_sources.insert(alias.to_owned());
        } else {
            self.untrusted_sources.remove(alias);
        }
    }

    pub fn set_input_untrusted(&mut self, instance: &str, blocked: bool) {
        if let Some(plan) = self.compiled.as_mut() {
            plan.set_input_untrusted(instance, blocked);
        }
    }

    pub fn declared_bindings(&self) -> &[SourceBinding] {
        &self.bindings
    }

    pub fn updates(&self) -> u64 {
        self.runtime.updates
    }

    pub fn enable_deterministic_replay_training(&mut self) {
        if let Some(compiled) = self.compiled.as_mut() {
            compiled.set_deterministic_replay(true);
        }
    }

    /// Keep explicitly deterministic legacy Window components on their existing
    /// boundary within a managed plan using ordered adoption for newer components.
    pub fn enable_managed_adoption_training(&mut self) {
        self.configure_managed_adoption_training(false);
    }

    pub fn configure_managed_adoption_training(&mut self, ordered_window: bool) {
        use crate::component::ManagedAdoptionProtocol::{Legacy, OrderedV2};
        self.set_managed_adoption_protocol(if ordered_window { OrderedV2 } else { Legacy });
    }

    pub fn set_managed_adoption_protocol(&mut self, protocol: crate::component::ManagedAdoptionProtocol) {
        if let Some(compiled) = self.compiled.as_mut() {
            compiled.set_managed_adoption_protocol(protocol);
        }
    }

    /// A frozen checkpoint can be useful for large ordinary windows too.
    pub fn uses_background_checkpoint(&self) -> bool {
        self.compiled.as_ref().is_some_and(CompiledPlan::asynchronous_checkpoint)
    }

    /// Only installed components that own a managed model supply this capability.
    pub fn has_managed_learning(&self) -> bool {
        self.compiled.as_ref().is_some_and(CompiledPlan::has_managed_learning)
    }

    /// Compatibility alias for callers selecting the checkpoint writer.
    pub fn asynchronous_learning_checkpoint(&self) -> bool {
        self.uses_background_checkpoint()
    }

    /// Candidate payload identities retained by async-learning components (Worker
    /// checkpoint ack extension). Empty when nothing is retained.
    pub fn candidate_identities(&self) -> Json {
        self.compiled
            .as_ref()
            .map_or_else(|| Json::array(Vec::new()), CompiledPlan::candidate_identities)
    }

    pub fn discard_unadopted_candidates(&mut self) {
        if let Some(compiled) = self.compiled.as_mut() {
            compiled.discard_unadopted_candidates();
        }
    }

    /// Mark the exact candidate payload durable after the Worker observed its own
    /// committed checkpoint generation.
    pub fn on_candidate_durable(
        &mut self,
        instance: &str,
        generation: u64,
        candidate_id: &str,
    ) -> bool {
        self.compiled.as_mut().is_some_and(|compiled| {
            compiled.on_candidate_durable(instance, generation, candidate_id)
        })
    }

    /// Take the one-shot payload checkpoint request for newly prepared candidates.
    pub fn take_candidate_checkpoint_request(&mut self) -> bool {
        self.compiled.as_mut().is_some_and(CompiledPlan::take_candidate_checkpoint_request)
    }

    /// Check whether this boundary generated a model publication.
    pub fn adoption_publication_needed(&self) -> bool {
        self.compiled.as_ref().is_some_and(CompiledPlan::adoption_publication_needed)
    }

    /// Bind the exact Worker adoption record to the component after the update.
    pub fn bind_adoption(&mut self, instance: &str, fact: &Json) -> Result<()> {
        self.compiled
            .as_mut()
            .ok_or_else(|| EconError::InvalidInput("component plan not installed".into()))?
            .bind_adoption(instance, fact)
    }

    /// Economic admission begins strictly after the numbered confirmation input.
    pub fn adoption_blocks(&self, input_cursor: u64) -> bool {
        self.compiled.as_ref().is_some_and(|compiled| compiled.adoption_blocks(input_cursor))
    }

    /// Adoption facts created at the current ordered boundary, handed out once.
    pub fn take_adoptions(&mut self) -> Json {
        self.compiled
            .as_mut()
            .map_or_else(|| Json::array(Vec::new()), CompiledPlan::take_adoptions)
    }

    /// Adoption facts recorded but not yet durably confirmed.
    pub fn pending_adoptions(&self) -> Json {
        self.compiled
            .as_ref()
            .map_or_else(|| Json::array(Vec::new()), CompiledPlan::pending_adoptions)
    }

    /// Persistent adoption/confirmation state per async-learning component.
    pub fn adoption_state(&self) -> Json {
        self.compiled
            .as_ref()
            .map_or_else(Json::object, CompiledPlan::adoption_state)
    }

    /// Apply the numbered durable-verified confirmation boundary `D`.
    pub fn confirm_adoption(
        &mut self,
        instance: &str,
        adoption_id: &str,
        confirmed_input_cursor: u64,
        checkpoint_generation: u64,
    ) -> Result<()> {
        let compiled = self
            .compiled
            .as_mut()
            .ok_or_else(|| EconError::InvalidInput("component plan not installed".into()))?;
        compiled.confirm_adoption(
            instance,
            adoption_id,
            confirmed_input_cursor,
            checkpoint_generation,
        )
    }

    pub fn component_diagnostics(&self) -> Json {
        self.compiled.as_ref().map_or_else(Json::object, CompiledPlan::diagnostics)
    }

    /// Install a v2 component manifest together with its compiled plan. All validation is
    /// done here; the per-event path only executes already-validated instances.
    pub fn install_component_plan(
        &mut self,
        manifest: &StrategyManifest,
        plan: &CalculationPlan,
        registry: &ComponentRegistry,
        limits: ComponentLimits,
    ) -> Result<()> {
        manifest.verify()?;
        if manifest.schema_version != COMPONENT_MANIFEST_SCHEMA {
            return Err(EconError::Unsupported(
                "component plan engine requires myrmeon-strategy-manifest/2",
            ));
        }
        if let Some(declared) = manifest.calculation_plan.as_ref() {
            if declared != plan {
                return Err(EconError::InvalidInput(
                    "installed plan does not match the manifest calculation_plan".into(),
                ));
            }
        }
        self.program.verify(manifest)?;
        validate_component_plan(manifest, plan, registry, limits, &self.program, self.scope.as_ref())?;
        let mut compiled = CompiledPlan::compile(plan, registry, limits)?;
        let mut binding_index = BTreeMap::new();
        for binding in &manifest.source_bindings {
            binding_index.insert(binding.alias.clone(), binding.clone());
        }
        let decision_channels = if manifest.decision_triggers.is_empty() {
            let mut channels: Vec<ChannelKind> = manifest
                .source_bindings
                .iter()
                .map(|binding| binding.channel)
                .collect();
            channels.sort();
            channels.dedup();
            channels
        } else {
            manifest.decision_triggers.clone()
        };
        compiled.bind_sources(&binding_index);
        self.bindings = manifest.source_bindings.clone();
        self.binding_index = binding_index;
        self.decision_channels = decision_channels;
        self.compiled = Some(compiled);
        self.manifest = Some(manifest.clone());
        self.runtime = PlanRuntimeState::default();
        self.runtime.registers = self.program.register_initials(manifest)?.into_iter()
            .map(|(name,initial)| (name,Some(initial))).collect();
        Ok(())
    }

    /// Hot component update for one typed market fact, without decision evaluation.
    /// Returns `true` when the fact was fresh and applied.
    pub fn apply_market_event(&mut self, event: &NormalizedMarketEvent) -> Result<bool> {
        event.validate()?;
        let binding = self
            .binding_index
            .get(&event.binding.alias)
            .ok_or_else(|| {
                EconError::InvalidInput(format!(
                    "event from undeclared source {}",
                    event.binding.alias
                ))
            })?;
        if !binding.matches_event_identity(event) {
            return Err(EconError::InvalidInput(format!(
                "event channel {} does not match declared binding channel {}",
                event.kind.as_str(),
                binding.channel.as_str()
            )));
        }
        if !self.observe_validated_source_generation(event)? {
            return Ok(false);
        }
        if self.untrusted_sources.contains(&event.binding.alias) {
            return Ok(false);
        }
        if self.is_duplicate(event) {
            return Ok(false);
        }
        let compiled = self
            .compiled
            .as_mut()
            .ok_or_else(|| EconError::InvalidInput("component plan not installed".into()))?;
        compiled.update(event)?;
        self.runtime.updates += 1;
        self.runtime
            .cursors
            .insert(event.binding.alias.clone(), SourceCursor {
                generation: event.source_generation,
                sequence: event.source_sequence,
                occurrence: event.native_occurrence_id.clone(),
                producer: self.runtime.source_boundaries.get(&event.binding.alias)
                    .expect("observed declared source boundary").producer.clone(),
            });
        self.runtime
            .facts
            .insert(event.binding.alias.clone(), event.clone());
        Ok(true)
    }

    /// Warm up the same component instances through the same update path. Warm-up never
    /// evaluates rules and therefore cannot produce a trade intent.
    pub fn warmup_events(&mut self, events: &[NormalizedMarketEvent]) -> Result<()> {
        for event in events {
            self.apply_market_event(event)?;
        }
        Ok(())
    }

    fn is_duplicate(&self, event: &NormalizedMarketEvent) -> bool {
        let Some(cursor) = self.runtime.cursors.get(&event.binding.alias) else {
            return false;
        };
        if event.source_generation < cursor.generation {
            return true;
        }
        if event.source_generation > cursor.generation {
            return event.native_occurrence_id == cursor.occurrence;
        }
        event.source_sequence <= cursor.sequence
            || event.native_occurrence_id == cursor.occurrence
    }

    pub fn adaptive_state(&self) -> Option<Json> {
        let digest = self.adaptive_program?;
        let mut values = Json::object();
        for (name, value) in &self.runtime.registers {
            values = values.set(name, value.map(|n| Json::str(Cash(n).to_canonical())).unwrap_or(Json::Null));
        }
        let mut missing = Json::object();
        for (alias,(generation,sequence)) in &self.runtime.missed_triggers {
            missing = missing.set(alias, Json::array(vec![Json::str(generation.to_string()),Json::str(sequence.to_string())]));
        }
        let state = Json::object().set("program", Json::str(digest.hex())).set("values", values).set("missed_triggers",missing);
        let state = if self.tracks_position { state.set("position_window",self.runtime.position_window.json()) } else { state };
        Some(if self.protection.is_some() {
            state.set("stop_side",Json::int(self.runtime.stop_side))
        } else {state})
    }

    /// A missing decision trigger could have taken any declared transition. A fresh
    /// price image repairs the book; only subsequent known assignments repair registers.
    pub fn observe_missing_trigger(&mut self, event: &NormalizedMarketEvent) {
        if self.adaptive_program.is_none() || !self.decision_channels.contains(&event.kind)
            || self.binding_index.get(&event.binding.alias).is_none_or(|b| !b.matches_event_identity(event))
            || self.is_duplicate(event) { return; }
        let key = (event.source_generation,event.source_sequence);
        if self.runtime.missed_triggers.get(&event.binding.alias).is_some_and(|last| *last >= key) { return; }
        self.runtime.missed_triggers.insert(event.binding.alias.clone(),key);
        if self.tracks_position { self.runtime.position_window.invalidate(); }
        // A missed trigger taints path-dependent targets. It cannot change
        // the last economic snapshot actually delivered to the callback.
        for rule in self.program.rules.iter().skip(self.callback_baseline_end) {
            if let RuleAction::SetState {name,..} = &rule.action {
                self.runtime.registers.insert(name.clone(),None);
            }
        }
    }

    fn bind_adaptive_state(&self, state: Json) -> Json {
        match self.adaptive_state() {
            Some(registers) => state.set("adaptive_state", registers),
            None => state,
        }
    }

    fn state_digest(&self, state: &WorkerState) -> Digest {
        let plan = match self.compiled.as_ref() {
            Some(compiled) => compiled.decision_state(),
            None => Json::object(),
        };
        Digest::of_json(
            &self.bind_adaptive_state(Json::object()
                .set("schema", Json::str("myrmeon-plan-state-ref/1"))
                .set("worker", Json::str(state.digest().hex()))
                .set("plan", plan)
                .set("updates", Json::int(self.runtime.updates as i64))),
        )
    }

    fn value_visible(
        &self,
        instance_id: &str,
        value: &ComponentValue,
        input: &StrategyInput,
        now_ns: i64,
    ) -> bool {
        if value.state != ValueState::Ready || value.numeric.is_none() || value.available_at_ns > now_ns {
            return false;
        }
        if self.compiled.as_ref().is_some_and(|plan| plan.uses_decision_clock(instance_id)) {
            // Clocked components enforce age and quality for their own explicitly bound source.
            return value.available_at_ns == now_ns;
        }
        for version in &value.source_versions {
            let Some(binding) = self.binding_index.get(&version.alias) else {
                return false;
            };
            if self.untrusted_sources.contains(&version.alias)
                || self.runtime.source_boundaries.get(&version.alias).is_some_and(|boundary|
                    version.source_generation < boundary.generation
                        || self.runtime.cursors.get(&version.alias)
                            .is_none_or(|cursor| cursor.producer != boundary.producer))
            {
                return false;
            }
            if binding.freshness_ns == 0 {
                // 0 = must come from a fact visible in this decision step.
                let current = input.events.iter().any(|event| {
                    event.binding.alias == version.alias
                        && event.source_generation == version.source_generation
                        && event.source_sequence == version.source_sequence
                });
                if !current {
                    return false;
                }
            } else if version.observed_at_ns.is_none_or(|at|
                at > now_ns || now_ns.saturating_sub(at) > binding.freshness_ns) {
                return false;
            }
        }
        true
    }

    fn resolve_raw_field(
        &self,
        alias: &str,
        field: &str,
        current: &[NormalizedMarketEvent],
        now_ns: i64,
    ) -> Result<Option<i128>> {
        let Some(binding) = self.binding_index.get(alias) else {
            return Err(EconError::InvalidInput(format!(
                "raw field from undeclared source {alias}"
            )));
        };
        if !binding.required_fields.iter().any(|declared| declared == field) {
            return Err(EconError::InvalidInput(format!(
                "raw field {field} is not declared in source {alias}"
            )));
        }
        if builtins::field_unit(field).is_none() {
            return Err(EconError::Unsupported("unknown raw market field"));
        }
        if self.untrusted_sources.contains(alias) { return Ok(None); }
        let source_boundary = self.runtime.source_boundaries.get(alias);
        let current_fact = self.runtime.facts.get(alias).filter(|fact|
            source_boundary.is_some_and(|boundary|
                boundary.producer.matches_event(fact) && fact.source_generation >= boundary.generation));
        if let Some(fact) = current_fact {
            if current.iter().rev().any(|event| event.binding.alias == alias
                && event.available_at_ns <= now_ns
                && event.source_generation == fact.source_generation
                && event.source_sequence == fact.source_sequence
                && event.native_occurrence_id == fact.native_occurrence_id
                && source_boundary.is_some_and(|boundary| boundary.producer.matches_event(event)))
            {
                // Read the accepted fact, not an arbitrary event left in the caller's
                // original batch after generation, duplicate or quality filtering.
                return Ok(builtins::field_value(fact, field));
            }
        }
        if binding.freshness_ns > 0 {
            if let Some(fact) = current_fact {
                // A cached fact is valid only for the source generation it was observed in.
                // A reconnect/generation bump must not resurrect the previous generation's
                // visible value through the freshness window.
                if self.runtime.cursors.get(alias).is_some_and(|cursor|
                    fact.source_generation != cursor.generation)
                {
                    return Ok(None);
                }
                let age = now_ns.saturating_sub(fact.available_at_ns);
                if (0..=binding.freshness_ns).contains(&age) {
                    if let Some(value) = builtins::field_value(fact, field) {
                        return Ok(Some(value));
                    }
                }
            }
        }
        Ok(None)
    }

    /// Observe a validated source generation, including repair-only sibling book evidence.
    /// The Worker and Replay call this before filtering quality/repair events. The normal
    /// engine update path also calls it, so direct replay/warm-up has identical semantics.
    /// Rejects an unrelated source and returns false for a stale generation. It never
    /// fabricates a cached value or marks a source trusted. State is bounded by declared
    /// aliases, even through a supported source identity change. Ordinary events use an
    /// alias lookup; only a new book boundary visits matching sibling bindings. Metadata
    /// is not a unique Reader id, so non-book aliases retain independent generation state.
    pub fn observe_source_generation(&mut self, event: &NormalizedMarketEvent) -> Result<bool> {
        event.validate()?;
        self.observe_validated_source_generation(event)
    }

    fn observe_validated_source_generation(&mut self, event: &NormalizedMarketEvent) -> Result<bool> {
        let declared = self.binding_index.get(&event.binding.alias)
            .is_some_and(|binding| binding.matches_event_identity(event));
        if declared {
            if let Some(boundary) = self.runtime.source_boundaries.get(&event.binding.alias) {
                if boundary.producer.matches_event(event) && event.source_generation <= boundary.generation {
                    return Ok(event.source_generation == boundary.generation);
                }
                // Preserve the existing alias cursor's dedup/ordering contract on a
                // provenance or timeline change; this does not authorize a new takeover.
                if !boundary.producer.matches_event(event) && self.is_duplicate(event) {
                    return Ok(false);
                }
            }
        }
        // Owned identity strings are constructed only when a boundary changes.
        let producer = Arc::new(ProducerIdentity::from_event(event));
        let book = |kind| matches!(kind, ChannelKind::BookSnapshot | ChannelKind::BookDelta);
        // A sibling may have a different alias and book channel from the subscription,
        // but its own envelope and embedded binding must agree.
        let sibling = !declared && book(event.kind)
            && event.kind == event.binding.channel
            && event.schema_version == event.binding.schema_version
            && self.bindings.iter().any(|binding| book(binding.channel) && producer.matches_binding(binding));
        if !declared && !sibling {
            return Err(EconError::InvalidInput("source generation boundary outside declared producer namespace".into()));
        }
        let mut aliases = if declared { vec![event.binding.alias.clone()] } else { Vec::new() };
        if book(event.kind) {
            for binding in &self.bindings {
                if (!declared || binding.alias != event.binding.alias) && book(binding.channel)
                    && producer.matches_binding(binding)
                    && self.runtime.source_boundaries.get(&binding.alias)
                        .is_none_or(|boundary| boundary.producer == producer)
                {
                    aliases.push(binding.alias.clone());
                }
            }
        }
        if aliases.iter().any(|alias| self.runtime.source_boundaries.get(alias)
            .is_some_and(|boundary| boundary.producer == producer
                && event.source_generation < boundary.generation))
        {
            return Ok(false);
        }
        for alias in aliases {
            self.runtime.source_boundaries.insert(alias.clone(), SourceBoundary {
                generation: event.source_generation,
                producer: producer.clone(),
            });
            if self.runtime.facts.get(&alias).is_some_and(|fact|
                !producer.matches_event(fact) || fact.source_generation < event.source_generation)
            {
                self.runtime.facts.remove(&alias);
            }
        }
        Ok(true)
    }

    pub fn on_event_with_execution(
        &mut self,
        state: &mut WorkerState,
        input: &StrategyInput,
        clock: &dyn LogicalClock,
        execution: Option<&MarketCut>,
    ) -> Result<DecisionDraft> {
        if self.compiled.is_none() || self.manifest.is_none() {
            return Err(EconError::InvalidInput("component plan engine not installed".into()));
        }
        let now = clock.now();
        if now.timeline_id != input.logical_time.timeline_id {
            return Err(EconError::ClockNamespace {
                expected: input.logical_time.timeline_id.as_str().to_string(),
                observed: now.timeline_id.as_str().to_string(),
            });
        }
        let now_ns = input.logical_time.ticks_ns;
        if let Some(event) = input.events.iter().find(|event| event.available_at_ns > now_ns) {
            return Err(EconError::InvalidInput(format!(
                "future market data: {} available at {} after decision time {}",
                event.binding.alias, event.available_at_ns, now_ns
            )));
        }
        let state_before = self.adaptive_program.map(|_| self.state_digest(state)).unwrap_or(Digest::ZERO);
        let mut fresh: Vec<NormalizedMarketEvent> = Vec::new();
        for event in &input.events {
            if self.adaptive_program.is_some() && event.continuity.status != crate::market::QualityStatus::Complete {
                if self.observe_source_generation(event)? {
                    self.observe_missing_trigger(event);
                }
                continue;
            }
            if self.apply_market_event(event)? {
                fresh.push(event.clone());
            }
        }
        self.compiled.as_mut().expect("installed plan").advance_time(now_ns);
        if let Some(last) = fresh.last() {
            state.last_apply_sequence = last.source_sequence;
            state.last_source_generation = last.source_generation;
            state.samples = self.runtime.updates;
        }
        let triggered = fresh
            .iter()
            .any(|event| self.decision_channels.contains(&event.kind));
        let mut actions = Vec::new();
        let mut position_guard = None;
        self.last_protection_leg = None;
        if triggered {
            if self.tracks_position {
                let qty = input.account.position;
                let price = execution.zip(self.scope.as_ref())
                    .filter(|(b,s)|b.venue==s.venue && b.instrument==s.instrument)
                    .and_then(|(b,_)|super::NativeProgramEngine::best_price(b, if qty>0 {Side::Sell} else {Side::Buy}))
                    .map(|p| i128::from(p.raw()));
                self.runtime.position_window.observe(now_ns,qty,price,input.account.economic);
            }
            let (next_actions, transitions, missing_book, target_placed, stop_side, protection_leg) = self.evaluate_actions(input, now_ns, execution)?;
            self.last_protection_leg = protection_leg;
            self.manifest.as_ref().expect("installed manifest").check_action_count(next_actions.len())?;
            if target_placed {
                position_guard = self.scope.as_ref().zip(input.account.projected_position)
                    .map(|(scope,projected)| (scope.instrument.clone(),Cash(projected)));
            }
            actions = next_actions;
            self.runtime.registers.extend(transitions);
            self.runtime.stop_side = stop_side;
            if actions.is_empty() && !missing_book {
                actions.push(Action::NoOrder);
            }
        }
        let state_after = self.state_digest(state);
        Ok(DecisionDraft {
            state_before,
            position_guard,
            actions,
            state_after,
        })
    }

    fn evaluate_actions(
        &self,
        input: &StrategyInput,
        now_ns: i64,
        execution: Option<&MarketCut>,
    ) -> Result<(Vec<Action>, BTreeMap<String, Option<i128>>, bool, bool, i64, Option<&'static str>)> {
        let Some(compiled) = self.compiled.as_ref() else {
            return Err(EconError::InvalidInput("component plan not installed".into()));
        };
        let mut context = EvalContext {
            execution,
            custom: None,
            input,
            outputs: compiled.values(),
            now_ns,
            engine: self,
        };
        if let Some(spec) = self.program.custom() {
            context.custom = spec.invoke(|v| context.resolve_operand(v), now_ns, &input.trigger, self.external)?;
        }
        let mut actions = Vec::new();
        let mut transitions = BTreeMap::new();
        let mut projected = input.account.projected_position;
        let mut missing_book = false;
        let mut target_placed = false;
        // Evaluate protection before any entry, independent of declaration order.
        // A gap, unknown projection or conflicting terms cannot authorize more exposure.
        let mut block_entries = false;
        let mut stop_side = self.runtime.stop_side;
        let mut protection_leg = None;
        if let Some(index) = self.protection {
            let RuleAction::Protect { stop, take, price_offset_bps } = &self.program.rules[index].action else { unreachable!() };
            let qty = input.account.position;
            let pending = projected != Some(qty) || input.account.economic
                .and_then(|v| v.read(super::EconomicField::GrossOpen)) != Some(0);
            block_entries = pending;
            if qty == 0 {
                if !pending { stop_side = 0; }
            } else {
                let scope = self.scope.as_ref().expect("validated execution scope");
                let side = if qty > 0 { Side::Sell } else { Side::Buy };
                let quote = execution.filter(|b| b.venue == scope.venue && b.instrument == scope.instrument)
                    .and_then(|b| super::NativeProgramEngine::best_price(b,side));
                if let Some(px) = quote {
                    let sign = qty.signum() as i64;
                    let mut take_now = false;
                    if stop_side == 0 {
                        use super::exit_orders::{bracket_trigger, Leg};
                        match bracket_trigger(side, px, context.resolve_operand(stop)?, context.resolve_operand(take)?) {
                            Some(Some(Leg::Stop)) => stop_side = sign,
                            Some(Some(Leg::Take)) => take_now = true,
                            Some(None) => (),
                            None => block_entries = true,
                        }
                    }
                    block_entries |= stop_side != 0 || take_now;
                    if !pending && (stop_side == sign || take_now) {
                        protection_leg = Some(if take_now { "TAKE" } else { "STOP" });
                        target_placed = true;
                        actions.push(Action::PlaceIoc {
                            venue: scope.venue.clone(), instrument: scope.instrument.clone(),
                            product: scope.product, side,
                            price: super::NativeProgramEngine::offset_price(px,*price_offset_bps,side)?,
                            qty: crate::ledger::cash_to_qty(Cash(qty).abs()?)?,
                        });
                    }
                } else {
                    block_entries = true;
                    missing_book = true;
                }
            }
        }
        // The baseline and the rest of the successful decision commit together.
        // A skipped callback leaves unrelated rules and independent events intact.
        let skipped = if context.custom.is_none() { self.callback_baseline_end } else { 0 };
        for rule in self.program.rules.iter().skip(skipped) {
            if matches!(rule.action, RuleAction::Protect { .. } | RuleAction::Custom(_))
                || (block_entries && !matches!(rule.action, RuleAction::SetState { .. })) {
                continue;
            }
            let truth = rule.when.truth(&context)?;
            if let RuleAction::SetState { name, value } = &rule.action {
                // Evaluate all rules against the pre-step state. In declaration order,
                // the last applicable assignment wins. Unknown conditions taint the
                // register unless both branches would give the same value.
                let candidate = match truth {
                    TruthValue::False => continue,
                    TruthValue::True => context.resolve_operand(value)?,
                    TruthValue::Unknown => {
                        let previous = transitions.get(name).or_else(|| self.runtime.registers.get(name));
                        let next = context.resolve_operand(value)?;
                        if previous == Some(&next) { next } else { None }
                    }
                };
                transitions.insert(name.clone(), candidate);
                continue;
            }
            if truth != TruthValue::True {
                continue;
            }
            let previous_len = actions.len();
            match &rule.action {
                RuleAction::Protect{..}|RuleAction::SetState { .. }|RuleAction::Custom(_) => unreachable!(),
                RuleAction::BuyFakBudget {total_pusd,price_offset_bps} => {
                    let scope=self.scope.as_ref().ok_or_else(||EconError::InvalidInput("missing execution scope".into()))?;
                    let Some(amount)=context.resolve_operand(total_pusd)? else {continue};
                    if amount<=0 {continue;}
                    let Some(ask)=execution.filter(|b|b.instrument==scope.instrument && b.venue==scope.venue)
                        .and_then(|b|super::NativeProgramEngine::best_price(b,Side::Buy)) else {missing_book=true;continue};
                    let price=super::NativeProgramEngine::offset_price(ask,*price_offset_bps,Side::Buy)?;
                    actions.push(Action::BuyFakBudget{venue:scope.venue.clone(),instrument:scope.instrument.clone(),product:scope.product,price,total:Cash(amount)});
                    projected=None;
                }
                RuleAction::PlaceNative { side, price, quantity, total_pusd, reduce_only, native_order, dynamic } => {
                    let scope = self.scope.as_ref().ok_or_else(|| EconError::InvalidInput("missing execution scope".into()))?;
                    let Some(book) = execution.filter(|book| book.instrument == scope.instrument && book.venue == scope.venue) else {
                        missing_book = true;
                        continue;
                    };
                    let price = match price {
                        Some(price) => {
                            let Some(value) = context.resolve_operand(price)? else { continue };
                            if value <= 0 { continue; }
                            Price::from_raw(i64::try_from(value).map_err(|_| EconError::Overflow("native order price"))?)
                        }
                        None => {
                            let Some(value) = book.last_price.or_else(|| book.bids.first().map(|bid| bid.price)) else {
                                missing_book = true;
                                continue;
                            };
                            value
                        }
                    };
                    let (qty, total_pusd) = if let Some(quantity) = quantity {
                        let Some(value) = context.resolve_operand(quantity)? else { continue };
                        if value <= 0 { continue; }
                        (crate::ledger::cash_to_qty(Cash(value))?, None)
                    } else if let Some(budget) = total_pusd {
                        let Some(value) = context.resolve_operand(budget)? else { continue };
                        if value <= 0 { continue; }
                        (Qty::ZERO, Some(Cash(value)))
                    } else if native_order.quote_order_qty.is_some() || native_order.close_position == Some(true) {
                        (Qty::ZERO, None)
                    } else {
                        return Err(EconError::InvalidInput("native order size required".into()));
                    };
                    let resolved;
                    let native_order = if let Some(d)=dynamic {
                        if !actions.is_empty() || projected!=Some(input.account.position)
                            || input.account.economic.and_then(|v|v.read(super::EconomicField::GrossOpen))!=Some(0) {
                            continue;
                        }
                        let Some(terms)=context.resolve_operand(&d.value)?.and_then(|x|d.apply(native_order,x)) else {continue};
                        if terms.validate(&scope.venue,scope.product,*side,total_pusd.is_some(),*reduce_only).is_err(){continue}
                        resolved=terms;
                        block_entries=true;
                        target_placed=true;
                        &resolved
                    }else{native_order};
                    actions.push(Action::PlaceNative {
                        venue: scope.venue.clone(),
                        instrument: scope.instrument.clone(),
                        product: scope.product,
                        side: *side,
                        price,
                        qty,
                        total_pusd,
                        reduce_only: *reduce_only,
                        native_order: native_order.clone(),
                    });
                    // Neither a resting order nor a conditional trigger establishes
                    // the projected immediate position used by TARGET_POSITION_IOC.
                    projected = None;
                }
                RuleAction::TargetPosition { quantity, price_offset_bps } => {
                    let (Some(target), Some(current)) = (context.resolve_operand(quantity)?, projected) else { continue };
                    let delta = Cash(target).checked_sub(Cash(current))?;
                    if delta == Cash::ZERO { continue; }
                    let scope = self.scope.as_ref().ok_or_else(|| EconError::InvalidInput("missing execution scope".into()))?;
                    let side = if delta.is_positive() { Side::Buy } else { Side::Sell };
                    let Some(base) = execution.filter(|book| book.venue == scope.venue && book.instrument == scope.instrument)
                        .and_then(|book| super::NativeProgramEngine::best_price(book, side)) else { missing_book = true; continue };
                    let price = super::NativeProgramEngine::offset_price(base, *price_offset_bps, side)?;
                    target_placed = true;
                    actions.push(Action::PlaceIoc { venue: scope.venue.clone(), instrument: scope.instrument.clone(),
                        product: scope.product, side, price, qty: crate::ledger::cash_to_qty(delta.abs()?)? });
                }
                RuleAction::NoOrder => {}
                RuleAction::BuyIoc {
                    cash_bps,
                    price_offset_bps,
                } => {
                    let scope = self.scope.as_ref().ok_or_else(|| {
                        EconError::InvalidInput("execution scope not configured".into())
                    })?;
                    let Some(base) = execution
                        .filter(|book| {
                            book.venue == scope.venue && book.instrument == scope.instrument
                        })
                        .and_then(|book| super::NativeProgramEngine::best_price(book, Side::Buy)) else { missing_book = true; continue };
                    let limit = super::NativeProgramEngine::offset_price(
                        base,
                        *price_offset_bps,
                        Side::Buy,
                    )?;
                    let budget = crate::fixed::scale_ratio(
                        Cash(input.account.cash_free),
                        *cash_bps as i128,
                        10_000,
                        false,
                    )?;
                    let qty = crate::ledger::cash_to_qty(super::scale_qty(budget, limit)?)?;
                    if qty.is_positive() {
                        actions.push(Action::PlaceIoc {
                            venue: scope.venue.clone(),
                            instrument: scope.instrument.clone(),
                            product: scope.product,
                            side: Side::Buy,
                            price: limit,
                            qty,
                        });
                    }
                }
                RuleAction::SellAllIoc { price_offset_bps } => {
                    let scope = self.scope.as_ref().ok_or_else(|| {
                        EconError::InvalidInput("execution scope not configured".into())
                    })?;
                    if input.account.base_free > 0 {
                        let Some(base) = execution
                            .filter(|book| {
                                book.venue == scope.venue && book.instrument == scope.instrument
                            })
                            .and_then(|book| {
                                super::NativeProgramEngine::best_price(book, Side::Sell)
                            }) else { missing_book = true; continue };
                        let limit = super::NativeProgramEngine::offset_price(
                            base,
                            *price_offset_bps,
                            Side::Sell,
                        )?;
                        let qty =
                            crate::ledger::cash_to_qty(Cash(input.account.base_free))?;
                        actions.push(Action::PlaceIoc {
                            venue: scope.venue.clone(),
                            instrument: scope.instrument.clone(),
                            product: scope.product,
                            side: Side::Sell,
                            price: limit,
                            qty,
                        });
                    }
                }
            }
            if actions.len() > previous_len {
                if let (Some(current), Some(Action::PlaceIoc { side, qty, .. })) = (projected, actions.last()) {
                    let amount = Cash::from(*qty);
                    projected = Some(if *side == Side::Buy { Cash(current).checked_add(amount)? }
                        else { Cash(current).checked_sub(amount)? }.raw());
                }
            }
        }
        Ok((actions, transitions, missing_book, target_placed, stop_side, protection_leg))
    }

    /// Read-only diagnostic/oracle surface: evaluate every rule's strong-Kleene truth
    /// against the currently retained component state and the given decision step, using
    /// the same visibility/freshness policy as real decisions. It never mutates state.
    pub fn evaluate_rule_truths(
        &self,
        input: &StrategyInput,
        now_ns: i64,
    ) -> Result<Vec<TruthValue>> {
        let compiled = self
            .compiled
            .as_ref()
            .ok_or_else(|| EconError::InvalidInput("component plan not installed".into()))?;
        let context = EvalContext {
            execution: Some(&input.cut),
            custom: None, // diagnostics must not invoke a strategy a second time
            input,
            outputs: compiled.values(),
            now_ns,
            engine: self,
        };
        self.program
            .rules
            .iter()
            .map(|rule| rule.when.truth(&context))
            .collect()
    }

    fn snapshot_plan_state(&self, state: &WorkerState) -> Json {
        let plan = self.compiled.as_ref().map_or_else(Json::object, CompiledPlan::snapshot);
        self.snapshot_plan_header(state, plan)
    }

    /// Freeze component and engine metadata at a single ordered input boundary.
    /// Only materialization of this owned image is delegated, not strategy evaluation.
    pub fn freeze_checkpoint(&self, state: &WorkerState) -> FrozenJson {
        let plan = self.compiled.as_ref().map_or_else(|| FrozenJson::ready(Json::object()),
            CompiledPlan::freeze_snapshot);
        let header = self.snapshot_plan_header(state, Json::Null);
        FrozenJson::new(move || header.clone().set("plan", plan.materialize()))
    }

    fn snapshot_plan_header(&self, state: &WorkerState, plan: Json) -> Json {
        let mut cursors = Vec::new();
        for (alias, cursor) in &self.runtime.cursors {
            cursors.push(
                Json::object()
                    .set("alias", Json::str(alias.clone()))
                    .set("generation", Json::int(cursor.generation as i64))
                    .set("sequence", Json::int(cursor.sequence as i64))
                    .set("occurrence", Json::str(cursor.occurrence.clone()))
                    .set("producer", cursor.producer.to_json()),
            );
        }
        let mut facts = Vec::new();
        for (alias, fact) in &self.runtime.facts {
            facts.push(
                Json::object()
                    .set("alias", Json::str(alias.clone()))
                    .set("event", fact.checkpoint_json()),
            );
        }
        let worker = String::from_utf8(state.to_bytes()).unwrap_or_else(|_| "{}".to_string());
        let checkpoint = Json::object()
            .set("schema", Json::str(PLAN_STATE_SCHEMA))
            .set("component_state_schema", Json::str(COMPONENT_STATE_SCHEMA))
            .set("worker", Json::str(worker))
            .set("plan", plan)
            .set(
                "plan_digest",
                Json::str(
                    self.compiled
                        .as_ref()
                        .map(|compiled| compiled.plan().digest().hex())
                        .unwrap_or_default(),
                ),
            )
            .set("cursors", Json::array(cursors))
            .set("facts", Json::array(facts))
            .set("source_cache_schema", Json::str("myrmeon-source-cache/2"))
            .set("source_boundaries", Json::array(self.runtime.source_boundaries.iter()
                .map(|(alias, boundary)| boundary.producer.to_json()
                    .set("alias", Json::str(alias))
                    .set("generation", Json::str(boundary.generation.to_string()))).collect()))
            .set(
                "invalidated_sources",
                Json::array(self.untrusted_sources.iter().cloned().map(Json::str).collect()),
            )
            .set("updates", Json::int(self.runtime.updates as i64))
            .set(
                "last_accepted_cursor",
                Json::int(self.runtime.last_accepted_cursor as i64),
            );
        let checkpoint = if self.bindings.iter().any(|b| b.channel == ChannelKind::BookDelta) {
            checkpoint.set("book_projection", Json::str("source-market-state/1"))
        } else {
            checkpoint
        };
        let checkpoint = match &self.callback_memory {
            Some(memory) => checkpoint.set("callback_memory",memory.clone()),
            None => checkpoint,
        };
        self.bind_adaptive_state(checkpoint)
    }
}

impl StrategyEngine for ComponentPlanEngine {
    fn install(&mut self, manifest: &StrategyManifest) -> Result<()> {
        manifest.verify()?;
        if manifest.schema_version != COMPONENT_MANIFEST_SCHEMA {
            return Err(EconError::Unsupported(
                "legacy manifest cannot drive the component plan engine",
            ));
        }
        if self.compiled.is_none() {
            return Err(EconError::InvalidInput(
                "install_component_plan must be called before install".into(),
            ));
        }
        self.program.verify(manifest)?;
        self.manifest = Some(manifest.clone());
        Ok(())
    }

    fn on_event(
        &mut self,
        state: &mut WorkerState,
        input: &StrategyInput,
        clock: &dyn LogicalClock,
    ) -> Result<DecisionDraft> {
        let execution = self
            .scope
            .as_ref()
            .filter(|scope| {
                scope.venue == input.cut.venue && scope.instrument == input.cut.instrument
            })
            .map(|_| &input.cut);
        self.on_event_with_execution(state, input, clock, execution)
    }

    fn on_decision_receipt(&mut self, state: &mut WorkerState, receipt: &DecisionReceipt) {
        state.accepted_cursor = receipt.accepted_cursor;
        self.runtime.last_accepted_cursor = receipt.accepted_cursor;
    }

    fn snapshot(&self, state: &WorkerState) -> Vec<u8> {
        self.snapshot_plan_state(state).canonical_bytes()
    }

    fn restore(&mut self, bytes: &[u8], cursor: u64) -> Result<WorkerState> {
        let text = std::str::from_utf8(bytes)
            .map_err(|_| EconError::InvalidInput("plan state is not UTF-8".into()))?;
        let value = Json::parse_persisted_worker_state(text)?;
        match (self.callback_memory.is_some(),value.get("callback_memory")) {
            (false,None) => (),
            (true,Some(m)) if m.str_field("schema")?=="external/1"
                && m.str_field("program")?==self.program.digest().hex()
                && m.str_field("state")?.len() <= 4096 && m.int_field("epoch")? >= 0
                && match m.int_field("sequence")? {
                    0 => m.int_field("epoch")? == 0 && m.get("last_event").is_none(),
                    n if n > 0 => Digest::parse_hex(m.str_field("last_event")?).is_ok(),
                    _ => false,
                } => (),
            _ => return Err(EconError::Unsupported("external strategy checkpoint mismatch")),
        }
        if value.str_field("schema")? != PLAN_STATE_SCHEMA {
            return Err(EconError::Unsupported("component plan state schema"));
        }
        if value.get("source_cache_schema").and_then(Json::as_str) != Some("myrmeon-source-cache/2") {
            return Err(EconError::InvalidInput("SOURCE_CHECKPOINT_IDENTITY_REQUIRED: legacy source cache cannot prove producer-scoped generation boundaries; replay source history or use approved reinitialization".into()));
        }
        if value.get("book_projection").and_then(Json::as_str) != Some("source-market-state/1") {
            let used_delta = value.get("cursors").and_then(Json::as_array).into_iter().flatten()
                .filter_map(|item| item.get("alias").and_then(Json::as_str))
                .any(|alias| self.binding_index.get(alias).is_some_and(|b| b.channel == ChannelKind::BookDelta));
            if used_delta {
                return Err(EconError::InvalidInput("legacy plan state used sparse book inputs; replay its source history to rebuild".into()));
            }
        }
        let compiled = self
            .compiled
            .as_mut()
            .ok_or_else(|| EconError::InvalidInput("component plan not installed".into()))?;
        let mut registers = BTreeMap::new();
        let mut position_window = super::economic::PositionWindow::default();
        let mut stop_side = 0;
        let mut missed = BTreeMap::new();
        match (self.adaptive_program, value.get("adaptive_state")) {
            (None,None) => {}
            (Some(digest),Some(saved)) if saved.str_field("program")? == digest.hex() => {
                if self.tracks_position { position_window=super::economic::PositionWindow::restore(saved)?; }
                if self.protection.is_some() {
                    stop_side = saved.int_field("stop_side")?;
                    if !(-1..=1).contains(&stop_side) {
                        return Err(EconError::InvalidInput("invalid protective stop state".into()));
                    }
                }
                for (alias,item) in saved.get("missed_triggers").and_then(Json::as_object)
                    .ok_or_else(|| EconError::InvalidJson("missing register continuity".into()))? {
                    let pair = item.as_array().filter(|v| v.len()==2)
                        .ok_or_else(|| EconError::InvalidJson("invalid trigger watermark".into()))?;
                    let num = |index:usize| pair[index].as_str().and_then(|s|s.parse::<u64>().ok())
                        .ok_or_else(|| EconError::InvalidJson("invalid trigger cursor".into()));
                    if !self.binding_index.contains_key(alias) { return Err(EconError::InvalidInput("unknown saved trigger source".into())); }
                    missed.insert(alias.clone(),(num(0)?,num(1)?));
                }
                for (name,value) in saved.get("values").and_then(Json::as_object)
                    .ok_or_else(|| EconError::InvalidJson("missing register values".into()))? {
                    if !self.program.rules.iter().any(|r| matches!(&r.action, RuleAction::SetState {name:key,..} if key==name)) {
                        return Err(EconError::InvalidInput("undeclared register in snapshot".into()));
                    }
                    let value = match value { Json::Null => None, Json::Str(s) => Some(Cash::parse(s)?.raw()),
                        _ => return Err(EconError::InvalidJson("invalid register value".into())) };
                    registers.insert(name.clone(),value);
                }
                // The helper starts with an all-zero block. Old missed triggers
                // could write explicit nulls, which suppress STATE defaults and
                // make every future call skip. Never invent a delivered snapshot.
                if self.callback_baseline_end > 0 {
                    let block = &self.program.rules[1..self.callback_baseline_end];
                    let baseline = |rule: &super::Rule| registers.get(&rule.id).copied().flatten();
                    let valid = match baseline(&block[0]) {
                        Some(0) => block.iter().all(|rule| baseline(rule) == Some(0)),
                        Some(crate::fixed::SCALE) => block.iter().all(|rule| baseline(rule).is_some()),
                        _ => false,
                    };
                    if !valid {
                        return Err(EconError::InvalidInput(
                            "CALLBACK_BASELINE_INCOMPLETE: replay from a verified economic snapshot or source history".into(),
                        ));
                    }
                }
            }
            _ => return Err(EconError::InvalidInput("register state belongs to another program".into())),
        }
        let expected = compiled.plan().digest();
        let observed = Digest::parse_hex(value.str_field("plan_digest")?)?;
        if expected != observed {
            return Err(EconError::InvalidInput(
                "component plan state belongs to a different plan".into(),
            ));
        }
        compiled.restore(
            value
                .get("plan")
                .ok_or_else(|| EconError::InvalidJson("missing plan state".into()))?,
        )?;
        let mut source_boundaries = BTreeMap::new();
        for item in value.get("source_boundaries").and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing checkpoint source boundaries".into()))?
        {
            let alias = item.str_field("alias")?.to_owned();
            let producer = Arc::new(ProducerIdentity::from_json(item)?);
            let generation = item.str_field("generation")?.parse::<u64>()
                .map_err(|_| EconError::InvalidJson("invalid producer generation".into()))?;
            if self.binding_index.get(&alias).is_none_or(|binding| !producer.matches_binding(binding))
                || source_boundaries.insert(alias, SourceBoundary { producer, generation }).is_some()
            {
                return Err(EconError::InvalidJson("invalid checkpoint producer identity set".into()));
            }
        }
        self.runtime.source_boundaries = source_boundaries;
        self.runtime.cursors.clear();
        for item in value
            .get("cursors")
            .and_then(Json::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
        {
            let alias = item.str_field("alias")?.to_string();
            let producer = Arc::new(ProducerIdentity::from_json(item.get("producer")
                .ok_or_else(|| EconError::InvalidJson("missing cursor producer".into()))?)?);
            let generation = item.uint_field("generation")?;
            if self.binding_index.get(&alias).is_none_or(|binding| !producer.matches_binding(binding))
                || self.runtime.source_boundaries.get(&alias).is_none_or(|boundary|
                    boundary.producer == producer && generation > boundary.generation)
            {
                return Err(EconError::InvalidJson("checkpoint cursor producer mismatch".into()));
            }
            if self.runtime.cursors.insert(
                alias,
                SourceCursor {
                    generation,
                    sequence: item.uint_field("sequence")?,
                    occurrence: item.str_field("occurrence")?.to_string(),
                    producer,
                },
            ).is_some() {
                return Err(EconError::InvalidJson("duplicate checkpoint source cursor".into()));
            }
        }
        self.runtime.facts.clear();
        // A checkpoint that declared a source invalidated must not resurrect its cached
        // visible fact: unblocking is a quality recovery, not retroactive data validity.
        self.untrusted_sources.clear();
        for item in value.get("invalidated_sources").and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing checkpoint invalidated sources".into()))?
        {
            let alias = item.as_str().ok_or_else(|| EconError::InvalidJson("invalid checkpoint invalidated source".into()))?;
            if !self.binding_index.contains_key(alias) || !self.untrusted_sources.insert(alias.to_owned()) {
                return Err(EconError::InvalidJson("duplicate or unknown checkpoint invalidated source".into()));
            }
        }
        for item in value
            .get("facts")
            .and_then(Json::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
        {
            let alias = item.str_field("alias")?.to_string();
            if self.untrusted_sources.contains(&alias) {
                continue;
            }
            let event = NormalizedMarketEvent::from_checkpoint(
                item.get("event")
                    .ok_or_else(|| EconError::InvalidJson("missing fact event".into()))?,
            )?;
            let Some(cursor) = self.runtime.cursors.get(&alias) else {
                return Err(EconError::InvalidJson("checkpoint fact lacks a source cursor".into()));
            };
            if event.binding.alias != alias || !cursor.producer.matches_event(&event)
                || self.binding_index.get(&alias).is_none_or(|binding| !binding.matches_event_identity(&event))
                || event.source_generation != cursor.generation
                || event.source_sequence != cursor.sequence
                || event.native_occurrence_id != cursor.occurrence
                || self.runtime.source_boundaries.get(&alias).is_none_or(|boundary|
                    !boundary.producer.matches_event(&event) || event.source_generation < boundary.generation)
                || self.runtime.facts.insert(alias, event).is_some()
            {
                return Err(EconError::InvalidJson("checkpoint fact does not match current producer cursor".into()));
            }
        }
        for output in self.compiled.as_ref().expect("installed plan").values().values() {
            for version in &output.source_versions {
                if self.runtime.cursors.get(&version.alias).is_none_or(|cursor|
                    version.source_generation > cursor.generation
                        || (version.source_generation == cursor.generation
                            && version.source_sequence > cursor.sequence))
                {
                    return Err(EconError::InvalidJson("checkpoint output provenance exceeds consumed source cursor".into()));
                }
            }
        }
        self.runtime.updates = value.get("updates").and_then(Json::as_i64).unwrap_or(0) as u64;
        self.runtime.last_accepted_cursor = cursor;
        let worker = value.str_field("worker")?;
        let mut state = WorkerState::from_bytes(worker.as_bytes())?;
        state.accepted_cursor = cursor;
        self.runtime.registers = registers;
        self.callback_memory = value.get("callback_memory").cloned();
        self.runtime.position_window = position_window;
        self.runtime.stop_side = stop_side;
        self.runtime.missed_triggers = missed;
        Ok(state)
    }

    fn warmup(&mut self, state: &mut WorkerState, history: &[MarketCut]) -> Result<()> {
        let bindings = self.bindings.clone();
        for cut in history {
            let events = cut_events(cut, &bindings)?;
            for event in &events {
                self.apply_market_event(event)?;
            }
        }
        state.samples = self.runtime.updates;
        if let Some((alias, cursor)) = self.runtime.cursors.iter().next_back() {
            let _ = alias;
            state.last_apply_sequence = cursor.sequence;
            state.last_source_generation = cursor.generation;
        }
        Ok(())
    }
}

impl<'a> EvalContext<'a> {
    fn resolve_operand(&self, operand: &Operand) -> Result<Option<i128>> {
        Ok(match operand {
            Operand::LastPrice => self.input.cut.last_price.map(|price| price.raw() as i128),
            Operand::BestBid | Operand::BestAsk => {
                let bid = matches!(operand, Operand::BestBid);
                let quote = self.input.events.iter().rev().find_map(|event| match &event.payload {
                    MarketPayload::Quote {bid:best_bid,ask:best_ask} if event.binding.venue == self.input.cut.venue
                        && event.binding.instrument == self.input.cut.instrument && event.available_at_ns == self.now_ns =>
                        Some(if bid {*best_bid} else {*best_ask}),
                    _ => None,
                });
                quote.unwrap_or_else(|| (if bid {&self.input.cut.bids} else {&self.input.cut.asks})
                    .first().map(|level|level.price)).map(|price|price.raw() as i128)
            }
            // Legacy fixed-EMA operands are not part of the component plan IR: the old
            // semantics are available only as the explicit legacy_n_ema@1 component.
            Operand::EmaFast | Operand::EmaSlow => None,
            Operand::State { name, initial } => self.engine.runtime.registers.get(name).copied().unwrap_or(Some(*initial)),
            Operand::Calc { op, left, right } => match (self.resolve_operand(left)?, self.resolve_operand(right)?) {
                (Some(left), Some(right)) => op.apply(left,right),
                _ => None,
            },
            Operand::AdaptiveEma{register,input,period,max_period} => {
                match (self.resolve_operand(input)?,self.resolve_operand(period)?) {
                    (Some(x),Some(n))=>super::economic::ema_step(self.engine.runtime.registers.get(register).copied().flatten(),x,n,*max_period),
                    _=>None
                }
            }
            Operand::StrategyOutput(name) => self.custom.as_ref().and_then(|values|values.get(name)).copied().flatten(),
            Operand::Select{when,yes,no} => {
                let selected = match when.truth(self)? {
                    TruthValue::True=>yes,TruthValue::False=>no,TruthValue::Unknown=>return Ok(None),
                };
                selected.as_deref().map(|v|self.resolve_operand(v)).transpose()?.flatten()
            }
            Operand::RustCall(call) => call.evaluate(|input|self.resolve_operand(input))?,
            Operand::ExitEstimate{field,fee_bps} => self.execution.zip(self.engine.scope.as_ref())
                .filter(|(b,s)|b.venue==s.venue && b.instrument==s.instrument)
                .and_then(|(b,s)|super::economic::estimate(&b.bids,&b.asks,s.product,self.input.account.position,*fee_bps,field)),
            Operand::Economic(super::EconomicField::DecisionTimeSeconds) =>
                Some(i128::from(self.now_ns).div_euclid(10)),
            Operand::Economic(field) if field.tracked() => self.engine.runtime.position_window.read(*field,self.now_ns),
            Operand::Economic(field) => self.input.account.economic.and_then(|v| v.read(*field)),
            Operand::ExitSlice(s) => self.engine.scope.as_ref().and_then(|scope|
                s.quantity(&self.input.account,scope.product,self.now_ns,
                    self.engine.runtime.registers.get(&s.register).copied().unwrap_or(Some(0))?)),
            Operand::Position => Some(self.input.account.position),
            Operand::CashFree => Some(self.input.account.cash_free),
            Operand::BaseFree => Some(self.input.account.base_free),
            Operand::Const(value) => Some(*value),
            Operand::Component { instance_id } => {
                let Some(value) = self.outputs.get(instance_id) else {
                    return Ok(None);
                };
                if !self.engine.value_visible(instance_id, value, self.input, self.now_ns) {
                    return Ok(None);
                }
                value.numeric
            }
            Operand::RawField { alias, field } => self.engine.resolve_raw_field(
                alias,
                field,
                &self.input.events,
                self.now_ns,
            )?,
        })
    }
}

impl Expr {
    /// Strong Kleene evaluation over the visible typed inputs. Only `TRUE` may trigger.
    pub fn truth(&self, context: &EvalContext<'_>) -> Result<TruthValue> {
        self.truth_with(&|operand|context.resolve_operand(operand))
    }

    pub(super) fn truth_with(&self, resolve: &impl Fn(&Operand) -> Result<Option<i128>>) -> Result<TruthValue> {
        Ok(match self {
            Expr::Always => TruthValue::True,
            Expr::Compare { left, op, right } => {
                let left = resolve(left)?;
                let right = resolve(right)?;
                match (left, right) {
                    (Some(left), Some(right)) => {
                        if op.eval(left, right) {
                            TruthValue::True
                        } else {
                            TruthValue::False
                        }
                    }
                    _ => TruthValue::Unknown,
                }
            }
            Expr::And(items) => {
                let mut unknown = false;
                for item in items {
                    match item.truth_with(resolve)? {
                        TruthValue::False => return Ok(TruthValue::False),
                        TruthValue::Unknown => unknown = true,
                        TruthValue::True => {}
                    }
                }
                if unknown {
                    TruthValue::Unknown
                } else {
                    TruthValue::True
                }
            }
            Expr::Or(items) => {
                let mut unknown = false;
                for item in items {
                    match item.truth_with(resolve)? {
                        TruthValue::True => return Ok(TruthValue::True),
                        TruthValue::Unknown => unknown = true,
                        TruthValue::False => {}
                    }
                }
                if unknown {
                    TruthValue::Unknown
                } else {
                    TruthValue::False
                }
            }
            Expr::Not(inner) => match inner.truth_with(resolve)? {
                TruthValue::True => TruthValue::False,
                TruthValue::False => TruthValue::True,
                TruthValue::Unknown => TruthValue::Unknown,
            },
        })
    }
}

/// Convert the compact published `MarketCut` into the typed events the cut transport can
/// carry honestly. Perp mark/index/funding/open-interest channels are not derivable from
/// a book cut and are never fabricated here (they need the typed relay adapter path).
pub fn cut_events(
    cut: &MarketCut,
    bindings: &[SourceBinding],
) -> Result<Vec<NormalizedMarketEvent>> {
    cut.validate()?;
    let mut events = Vec::new();
    for binding in bindings {
        if binding.venue != cut.venue || binding.instrument != cut.instrument {
            continue;
        }
        let payload = match binding.channel {
            ChannelKind::Custom => continue, // Never infer external observations from execution cuts.
            ChannelKind::BookSnapshot | ChannelKind::BookDelta => MarketPayload::Book {
                image: None,
                is_snapshot: true,
                bids: cut.bids.clone(),
                asks: cut.asks.clone(),
                update_id: Some(cut.cut_ref.apply_sequence),
            },
            ChannelKind::Quote => MarketPayload::Quote {
                bid: cut.bids.first().map(|level| level.price),
                ask: cut.asks.first().map(|level| level.price),
            },
            ChannelKind::Observation => match cut.last_price {
                Some(close) => MarketPayload::Observation {
                    close,
                    volume: None,
                },
                None => continue,
            },
            ChannelKind::Trade
            | ChannelKind::IndividualTrade
            | ChannelKind::PerpMark
            | ChannelKind::PerpIndex
            | ChannelKind::PerpFunding
            | ChannelKind::PerpOpenInterest => continue,
        };
        events.push(NormalizedMarketEvent {
            binding: binding.clone(),
            kind: binding.channel,
            schema_version: binding.schema_version.clone(),
            native_occurrence_id: format!(
                "cut:{}:{}",
                cut.cut_ref.source_identity,
                binding.channel.as_str()
            ),
            source_sequence: cut.cut_ref.apply_sequence,
            source_generation: cut.cut_ref.source_generation,
            occurred_at_ns: cut.cut_ref.occurred_at_ns,
            received_at_ns: cut.cut_ref.received_at_ns,
            available_at_ns: cut.cut_ref.available_at_ns,
            logical_time: LogicalTime::new(
                cut.cut_ref.logical_time.timeline_id.clone(),
                cut.cut_ref.logical_time.ticks_ns,
            ),
            provenance: "reader-cut/1".into(),
            rules_version: cut.cut_ref.rules_version.clone(),
            continuity: crate::market::Continuity::complete(),
            payload,
        });
    }
    Ok(events)
}

fn validate_operand(
    operand: &Operand,
    manifest: &StrategyManifest,
    plan: &CalculationPlan,
    bindings: &BTreeMap<String, SourceBinding>,
    instance_ids: &BTreeSet<String>,
) -> Result<()> {
    match operand {
        Operand::Select{when,yes,no} => {
            validate_expression_operands(when,manifest,plan,bindings,instance_ids)?;
            for branch in yes.iter().chain(no.iter()) {
                validate_operand(branch,manifest,plan,bindings,instance_ids)?;
            }
            Ok(())
        }
        Operand::RustCall(call) => {
            for input in call.inputs() {
                validate_operand(input,manifest,plan,bindings,instance_ids)?;
            }
            Ok(())
        }
        Operand::AdaptiveEma{input,period,..} => {
            validate_operand(input,manifest,plan,bindings,instance_ids)?;
            validate_operand(period,manifest,plan,bindings,instance_ids)
        }
        Operand::Calc {left,right,..} => {
            validate_operand(left,manifest,plan,bindings,instance_ids)?;
            validate_operand(right,manifest,plan,bindings,instance_ids)
        }
        Operand::State {name,..} if name.is_empty() => Err(EconError::InvalidInput("state name is empty".into())),
        Operand::EmaFast | Operand::EmaSlow => Err(EconError::Unsupported(
            "legacy EMA operands are not part of the component plan IR; use legacy_n_ema@1",
        )),
        Operand::RawField { alias, field } => {
            let binding = bindings.get(alias).ok_or_else(|| {
                EconError::InvalidInput(format!("rule references undeclared source {alias}"))
            })?;
            if !binding.required_fields.iter().any(|declared| declared == field) {
                return Err(EconError::InvalidInput(format!(
                    "rule raw field {field} is not declared by source {alias}"
                )));
            }
            if builtins::field_unit(field).is_none() {
                return Err(EconError::Unsupported("rule references unknown raw field"));
            }
            if !builtins::field_channels(field).contains(&binding.channel)
                || builtins::required_book_depth(field) > binding.required_depth {
                return Err(EconError::Unsupported("rule raw field is unavailable at the source channel or configured depth"));
            }
            Ok(())
        }
        Operand::Component { instance_id } => {
            if !instance_ids.contains(instance_id) {
                return Err(EconError::InvalidInput(format!(
                    "rule references undeclared component instance {instance_id}"
                )));
            }
            if !manifest
                .feature_requirements
                .iter()
                .any(|declared| declared == instance_id)
            {
                return Err(EconError::InvalidInput(format!(
                    "component instance {instance_id} is not declared in feature_requirements"
                )));
            }
            let _ = plan;
            Ok(())
        }
        _ => Ok(()),
    }
}

fn validate_expression_operands(
    expr: &Expr,
    manifest: &StrategyManifest,
    plan: &CalculationPlan,
    bindings: &BTreeMap<String, SourceBinding>,
    instance_ids: &BTreeSet<String>,
) -> Result<()> {
    let mut stack = vec![expr];
    let mut nodes = 0usize;
    while let Some(current) = stack.pop() {
        nodes += 1;
        if nodes > 1024 {
            return Err(EconError::LimitExceeded {
                rule: "expression_nodes",
                limit: "1024".into(),
                observed: nodes.to_string(),
            });
        }
        match current {
            Expr::Always => {}
            Expr::Compare { left, right, .. } => {
                validate_operand(left, manifest, plan, bindings, instance_ids)?;
                validate_operand(right, manifest, plan, bindings, instance_ids)?;
            }
            Expr::And(items) | Expr::Or(items) => stack.extend(items.iter()),
            Expr::Not(inner) => stack.push(inner),
        }
    }
    Ok(())
}

/// Installation-time validation of a bounded component plan (MC-02/MC-03): unknown
/// component/version, cycle, node/depth/state/work bounds, undeclared source, missing or
/// unknown input binding, channel/unit mismatch and undeclared rule operands all fail
/// closed here, before any event is processed.
pub fn validate_component_plan(
    manifest: &StrategyManifest,
    plan: &CalculationPlan,
    registry: &ComponentRegistry,
    limits: ComponentLimits,
    program: &Program,
    scope: Option<&ExecutionScope>,
) -> Result<()> {
    if manifest.schema_version != COMPONENT_MANIFEST_SCHEMA {
        return Err(EconError::Unsupported(
            "component plan validation requires myrmeon-strategy-manifest/2",
        ));
    }
    if manifest.engine_compat_version != super::COMPONENT_ENGINE_COMPAT_VERSION {
        return Err(EconError::Unsupported("component engine compatibility version"));
    }
    if manifest.operator_set_version != COMPONENT_OPERATOR_SET_VERSION {
        return Err(EconError::Unsupported("component operator set version"));
    }
    if manifest.state_schema_version != COMPONENT_STATE_SCHEMA {
        return Err(EconError::Unsupported("component state schema version"));
    }
    // Source bindings: declared, unique and product/channel consistent.
    let mut bindings: BTreeMap<String, SourceBinding> = BTreeMap::new();
    for binding in &manifest.source_bindings {
        binding.validate()?;
        if bindings.insert(binding.alias.clone(), binding.clone()).is_some() {
            return Err(EconError::DuplicateConflict {
                key: format!("source binding alias {}", binding.alias),
            });
        }
        if binding.channel.is_product_specific() && binding.product != Product::Perpetual {
            return Err(EconError::Unsupported(
                "product-specific channel requires a perpetual source binding",
            ));
        }
    }
    // CompiledPlan covers unknown component/version, duplicate instance id, cycles and
    // node bounds; state bytes are checked per created instance.
    let compiled = CompiledPlan::compile(plan, registry, limits)?;
    let state_bytes = compiled.declared_state_bytes()?;
    let state_budget = manifest.resource_limits.max_state_bytes.min(manifest.resource_limits.max_memory_bytes);
    if state_bytes > state_budget {
        return Err(EconError::LimitExceeded {
            rule: "component_plan_state_bytes",
            observed: state_bytes.to_string(),
            limit: state_budget.to_string(),
        });
    }
    let mut instance_ids = BTreeSet::new();
    for instance in &plan.instances {
        instance_ids.insert(instance.instance_id.clone());
    }
    let total_work = compiled.declared_event_work();
    let overlapping_trades = bindings.values().filter(|b| b.channel == ChannelKind::IndividualTrade)
        .any(|single| bindings.values().any(|b| b.channel == ChannelKind::Trade
            && b.venue == single.venue && b.instrument == single.instrument && b.product == single.product));
    for instance in &plan.instances {
        if instance.component_id == "raw_field" && matches!(
            instance.parameters.get("field").and_then(Json::as_str), Some("bid_depth" | "ask_depth" | "imbalance")
        ) {
            let depth = builtins::raw_field_depth(instance)?;
            for binding in bindings.values().filter(|b| matches!(b.channel, ChannelKind::BookSnapshot | ChannelKind::BookDelta)) {
                let uses = instance.inputs.is_empty() || instance.inputs.iter().any(|input|
                    matches!(&input.source, InputSource::SourceField { alias, .. } if alias == &binding.alias));
                if uses && depth > binding.required_depth {
                    return Err(EconError::InvalidInput(format!(
                        "raw_field depth {depth} exceeds source {} required_depth {}", binding.alias, binding.required_depth
                    )));
                }
            }
        }
        if overlapping_trades && instance.component_id == "raw_field" && instance.inputs.is_empty()
            && matches!(instance.parameters.get("field").and_then(Json::as_str), Some("last_trade_price" | "trade_qty")) {
            return Err(EconError::InvalidInput(
                "raw_field must bind its in port to one source when individual and aggregate prints overlap".into()
            ));
        }
        let descriptor = registry
            .describe(&instance.component_id, &instance.semantic_version)
            .ok_or(EconError::Unsupported("unknown component or version"))?;
        if manifest.mode_compat.iter().any(|mode| matches!(mode.as_str(), "LIVE_CONTROLLED" | "LIVE"))
            && !registry.supports_live(&instance.component_id, &instance.semantic_version)
            && !(manifest.requires_managed_ordered_candle() && StrategyManifest::is_ordered_cpu_candle(instance))
        {
            return Err(EconError::Unsupported("component only supports Backtest and Paper"));
        }
        let mut bound_ports = BTreeSet::new();
        for input in &instance.inputs {
            let spec = descriptor
                .input_ports
                .iter()
                .find(|port| port.name == input.port)
                .ok_or_else(|| {
                    EconError::InvalidInput(format!(
                        "component {} has no input port {}",
                        instance.component_id, input.port
                    ))
                })?;
            if !bound_ports.insert(input.port.clone()) {
                return Err(EconError::DuplicateConflict {
                    key: format!("component input port {}", input.port),
                });
            }
            match &input.source {
                InputSource::SourceField { alias, field } => {
                    let binding = bindings.get(alias).ok_or_else(|| {
                        EconError::InvalidInput(format!(
                            "component input references undeclared source {alias}"
                        ))
                    })?;
                    if !binding.required_fields.iter().any(|declared| declared == field) {
                        return Err(EconError::InvalidInput(format!(
                            "component input field {field} is not declared by source {alias}"
                        )));
                    }
                    let unit = builtins::field_unit(field)
                        .ok_or(EconError::Unsupported("unknown raw market field"))?;
                    if !spec.accepted_units.is_empty() && !spec.accepted_units.contains(&unit) {
                        return Err(EconError::Unsupported(
                            "component input unit is not accepted by the port",
                        ));
                    }
                    if !descriptor.update_channels.contains(&binding.channel) {
                        return Err(EconError::Unsupported(
                            "source channel is not an update channel of the component",
                        ));
                    }
                    if !builtins::field_channels(field).contains(&binding.channel) {
                        return Err(EconError::Unsupported(
                            "declared raw field cannot be read from the source channel",
                        ));
                    }
                    if matches!(
                        field.as_str(),
                        "bid_depth" | "ask_depth" | "imbalance"
                    ) && binding.required_depth < 1
                    {
                        return Err(EconError::InvalidInput(
                            "depth field requires a non-zero required_depth".into(),
                        ));
                    }
                    if builtins::required_book_depth(field) > binding.required_depth {
                        return Err(EconError::Unsupported("raw ladder level exceeds the source's required depth"));
                    }
                    if instance.component_id == "rolling" {
                        super::rolling::validate_source(instance, binding)?;
                    }
                }
                InputSource::Upstream { instance_id, port: _ } => {
                    let Some(unit) = compiled.instance_unit(instance_id) else {
                        return Err(EconError::InvalidInput(format!(
                            "component input references unknown instance {instance_id}"
                        )));
                    };
                    if !spec.accepted_units.is_empty()
                        && !spec.accepted_units.contains(&unit)
                    {
                        return Err(EconError::Unsupported(
                            "upstream component output unit is not accepted by the port",
                        ));
                    }
                }
            }
        }
        for port in &descriptor.input_ports {
            if port.required && !bound_ports.contains(&port.name) {
                return Err(EconError::InvalidInput(format!(
                    "required input port {} is not bound",
                    port.name
                )));
            }
        }
    }
    if manifest.resource_limits.max_event_work > 0 && total_work > manifest.resource_limits.max_event_work
    {
        return Err(EconError::LimitExceeded {
            rule: "per_event_component_work",
            limit: manifest.resource_limits.max_event_work.to_string(),
            observed: total_work.to_string(),
        });
    }
    if !manifest.decision_triggers.is_empty() {
        for channel in &manifest.decision_triggers {
            if !manifest
                .source_bindings
                .iter()
                .any(|binding| binding.channel == *channel)
            {
                return Err(EconError::InvalidInput(
                    "decision trigger channel is not a declared source channel".into(),
                ));
            }
        }
    }
    for rule in &program.rules {
        if let RuleAction::Custom(spec)=&rule.action {
            for input in spec.inputs.values() {
                validate_operand(input,manifest,plan,&bindings,&instance_ids)?;
            }
        }
        if let RuleAction::Protect{stop,take,price_offset_bps}=&rule.action {
            if rule.when!=Expr::Always || !(0..10000).contains(price_offset_bps)
                || program.rules.iter().filter(|x|matches!(x.action,RuleAction::Protect{..})).count()!=1 {
                return Err(EconError::InvalidInput("one unconditional PROTECT_POSITION_IOC with offset 0..9999 required".into()));
            }
            for x in [stop,take]{validate_operand(x,manifest,plan,&bindings,&instance_ids)?;}
        }
        validate_expression_operands(&rule.when, manifest, plan, &bindings, &instance_ids)?;
        if let RuleAction::SetState {value,..} | RuleAction::TargetPosition {quantity:value,..} | RuleAction::BuyFakBudget {total_pusd:value,..} = &rule.action {
            validate_operand(value,manifest,plan,&bindings,&instance_ids)?;
        }
        if let RuleAction::PlaceNative { price, quantity, total_pusd, dynamic, .. } = &rule.action {
            if let Some(d)=dynamic {
                if program.rules.iter().any(|r|matches!(r.action,RuleAction::Protect{..})){
                    return Err(EconError::InvalidInput("use either local protection or a bounded native order".into()));
                }
                validate_operand(&d.value,manifest,plan,&bindings,&instance_ids)?;
            }
            for operand in price.iter().chain(quantity.iter()).chain(total_pusd.iter()) {
                validate_operand(operand, manifest, plan, &bindings, &instance_ids)?;
            }
        }
    }
    // Declared execution authority must match the declared execution product.
    let has_trade_action = program
        .rules
        .iter()
        .any(|rule| !matches!(rule.action, RuleAction::NoOrder | RuleAction::SetState { .. } | RuleAction::Custom(_)));
    if has_trade_action {
        let scope = scope.ok_or_else(|| {
            EconError::InvalidInput("execution scope must be declared for trade actions".into())
        })?;
        if !manifest.product_compat.contains(&scope.product) {
            return Err(EconError::Unsupported(
                "execution product is not declared in product_compat",
            ));
        }
        if program.rules.iter().any(|r| matches!(r.action, RuleAction::BuyFakBudget { .. } | RuleAction::PlaceNative { total_pusd: Some(_), .. }))
            && (scope.product!=Product::PredictionClaim || !manifest.authorized_capabilities.iter().any(|c|c=="PREDICTION_BUDGET_BUY")) {
            return Err(EconError::Unsupported("pUSD budget must be explicitly declared for a prediction claim"));
        }
        for rule in &program.rules {
            if let RuleAction::PlaceNative { side, price, quantity, total_pusd, reduce_only, native_order, .. } = &rule.action {
                use crate::native_order::NativeOrder;
                if manifest.authorized_capabilities.iter().any(|cap| cap == NativeOrder::PREDICTION_REPLAY) {
                    if manifest.mode_compat != ["BACKTEST"] || scope.product != Product::PredictionClaim
                        || scope.venue.as_str() != "polymarket"
                        || !matches!(native_order.order_type.as_str(), "FAK" | "FOK")
                    {
                        return Err(EconError::Unsupported("prediction replay can project only immediate Polymarket FAK/FOK"));
                    }
                } else if !manifest.authorized_capabilities.iter().any(|cap| cap == NativeOrder::CAPABILITY) {
                    return Err(EconError::Unsupported("venue-native execution capability must be declared"));
                }
                let sizes = [quantity.is_some(), total_pusd.is_some(), native_order.quote_order_qty.is_some(), native_order.close_position == Some(true)];
                if sizes.into_iter().filter(|v| *v).count() != 1 || *reduce_only && scope.product != Product::Perpetual {
                    return Err(EconError::InvalidInput("invalid native rule size or reduce-only constraint".into()));
                }
                if price.is_some() != native_order.has_limit_price(scope.product) {
                    return Err(EconError::InvalidInput("native rule needs a price operand exactly when its order type uses a limit price".into()));
                }
                native_order.validate(&scope.venue, scope.product, *side, total_pusd.is_some(), *reduce_only)?;
            }
        }
        let capability = match scope.product {
            Product::Spot => "SPOT_IOC",
            Product::Perpetual => "PERP_IOC",
            Product::PredictionClaim => "PREDICTION_IOC",
        };
        if program.rules.iter().any(|rule| matches!(rule.action, RuleAction::BuyIoc { .. } | RuleAction::SellAllIoc { .. } | RuleAction::Protect { .. } | RuleAction::TargetPosition { .. } | RuleAction::BuyFakBudget { .. })) && !manifest
            .authorized_capabilities
            .iter()
            .any(|declared| declared == capability)
        {
            return Err(EconError::Unsupported(
                "execution capability is not authorized for the execution product",
            ));
        }
    }
    Ok(())
}

/// Deterministic rule action classification helper (used by evidence/reporting).
pub fn rule_action_kind(action: &RuleAction) -> &'static str {
    match action {
        RuleAction::Custom(_) => "CUSTOM_STRATEGY",
        RuleAction::SetState { .. } => "SET_STATE",
        RuleAction::Protect{..}=>"PROTECT_POSITION_IOC",
        RuleAction::TargetPosition { .. } => "TARGET_POSITION_IOC",
        RuleAction::BuyFakBudget {..}=>"BUY_FAK_BUDGET",
        RuleAction::PlaceNative { dynamic:Some(_),.. } => "PLACE_NATIVE_BOUND",
        RuleAction::PlaceNative { .. } => "PLACE_NATIVE",
        RuleAction::BuyIoc { .. } => "BUY_IOC",
        RuleAction::SellAllIoc { .. } => "SELL_ALL_IOC",
        RuleAction::NoOrder => "NO_ORDER",
    }
}

/// Compare helpers exposed for differential tests: map a component unit to its name.
pub fn unit_name(unit: ComponentUnit) -> &'static str {
    unit.as_str()
}

/// CmpOp helper re-export for oracle mirroring (lt/lte/eq/gte/gt).
pub fn compare(op: CmpOp, left: i128, right: i128) -> bool {
    op.eval(left, right)
}
