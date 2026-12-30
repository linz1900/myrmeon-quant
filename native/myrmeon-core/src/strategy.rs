//! Versioned Strategy Interface: strict `StrategyManifest`, deterministic IR and a
//! native engine. External callbacks require an explicit offline driver.

use crate::component::{CalculationPlan, CompiledPlan, ComponentLimits, ComponentRegistry};
use crate::error::{EconError, Result};
use crate::event::{Action, DecisionReceipt, MarketCut};
use crate::fixed::{Cash, Price, Qty};
use crate::ids::{Digest, Product, Side, StrategyId, TriggerKey};
use crate::json::Json;
use crate::market::{ChannelKind, NormalizedMarketEvent, SourceBinding};
use crate::time::{LogicalClock, LogicalTime};

pub mod builtins;
#[cfg(feature = "candle")]
mod candle_learning;
pub mod plan_engine;
pub mod rust_extension;
pub mod custom;
pub mod exit_orders;
mod scheduled_exit;
mod rolling;

pub use plan_engine::{
    cut_events, validate_component_plan, ComponentPlanEngine, EvalContext, ExecutionScope,
    TruthValue,
};

pub const MANIFEST_SCHEMA: &str = "myrmeon-strategy-manifest/1";
pub const IR_SCHEMA: &str = "myrmeon-strategy-ir/1";
pub const OPERATOR_SET_VERSION: &str = "myrmeon-ops/1";
pub const ENGINE_COMPAT_VERSION: &str = "myrmeon-engine/1";

/// Versioned component-plan manifest schema (supplement MC/1, MC-02). Version 1 manifest
/// JSON stays byte-identical (the component fields are omitted), so existing artifact
/// digests do not change; component plans require this explicit version 2.
pub const COMPONENT_MANIFEST_SCHEMA: &str = "myrmeon-strategy-manifest/2";
/// Engine compatibility version for the component plan runtime.
pub const COMPONENT_ENGINE_COMPAT_VERSION: &str = "myrmeon-engine/2";
/// Operator set that adds the typed `COMPONENT` / `RAW_FIELD` operands.
pub const COMPONENT_OPERATOR_SET_VERSION: &str = "myrmeon-ops/2";
/// State schema of a component plan worker snapshot.
pub const COMPONENT_STATE_SCHEMA: &str = "myrmeon-plan-state/1";

/// Schema tag of the trusted per-strategy execution authorization document.
pub const STRATEGY_EXECUTION_AUTHORIZATION_SCHEMA: &str = "myrmeon-strategy-execution-authorization/1";
/// Schema tag of the computed per-strategy order deadline document.
pub const STRATEGY_ORDER_DEADLINE_SCHEMA: &str = "myrmeon-strategy-order-deadline/1";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResourceLimits {
    pub max_state_bytes: u64,
    pub max_event_work: u64,
    pub max_actions: u32,
    pub max_memory_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrategyManifest {
    pub schema_version: String,
    pub strategy_id: StrategyId,
    pub strategy_version: String,
    pub artifact_digest: Digest,
    pub engine_compat_version: String,
    pub ir_version: String,
    pub operator_set_version: String,
    pub input_schema_version: String,
    pub output_schema_version: String,
    pub state_schema_version: String,
    pub feature_requirements: Vec<String>,
    pub required_market_depth: u32,
    pub mode_compat: Vec<String>,
    pub product_compat: Vec<Product>,
    pub parameters_digest: Digest,
    pub numeric_context: String,
    pub warmup_requirements: u64,
    pub state_restore_policy: String,
    pub declared_dependencies: Vec<String>,
    pub resource_limits: ResourceLimits,
    pub authorized_capabilities: Vec<String>,
    pub source_build_identity: String,
    /// Declared market data sources (empty for version 1 manifests).
    pub source_bindings: Vec<SourceBinding>,
    /// Declared bounded acyclic calculation plan (None for version 1 manifests).
    pub calculation_plan: Option<CalculationPlan>,
    /// Channels whose events may evaluate the rule program / produce an intent.
    /// Empty means "every declared source channel".
    pub decision_triggers: Vec<ChannelKind>,
    /// Declared per-strategy order validity window (logical ns). It is measured from the
    /// *original trigger visibility boundary* (`ExactCutRef::available_at_ns`), never
    /// from the time at which a worker happens to consume the event, and it is bounded by
    /// the trusted `ExecutionAuthorization`. `None` is the frozen legacy behavior: the
    /// execution lane's configured order deadline applies and the manifest document stays
    /// byte-identical (no new field is emitted), so historical artifact/experiment
    /// identities do not change.
    pub order_deadline_ns: Option<i64>,
    pub native_program_digest: Option<Digest>,
}

const MANIFEST_FIELDS: &[&str] = &[
    "schema_version",
    "strategy_id",
    "strategy_version",
    "artifact_digest",
    "engine_compat_version",
    "ir_version",
    "operator_set_version",
    "input_schema_version",
    "output_schema_version",
    "state_schema_version",
    "feature_requirements",
    "required_market_depth",
    "mode_compat",
    "product_compat",
    "parameters_digest",
    "numeric_context",
    "warmup_requirements",
    "state_restore_policy",
    "declared_dependencies",
    "resource_limits",
    "authorized_capabilities",
    "source_build_identity",
    "source_bindings",
    "calculation_plan",
    "decision_triggers",
    "order_deadline_ns",
    "native_program_digest",
];

fn reject_unknown_fields(value: &Json, allowed: &[&str]) -> Result<()> {
    let object = value
        .as_object()
        .ok_or_else(|| EconError::InvalidJson("manifest must be an object".into()))?;
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(EconError::InvalidInput(format!(
                "unknown manifest field {key}"
            )));
        }
    }
    Ok(())
}

fn string_array(value: &Json, key: &str) -> Result<Vec<String>> {
    let array = value
        .get(key)
        .and_then(Json::as_array)
        .ok_or_else(|| EconError::InvalidJson(format!("missing array field {key}")))?;
    array
        .iter()
        .map(|v| {
            v.as_str()
                .map(|s| s.to_string())
                .ok_or_else(|| EconError::InvalidJson(format!("{key} must contain strings")))
        })
        .collect()
}

impl StrategyManifest {
    fn check_action_count(&self, count: usize) -> Result<()> {
        if count > self.resource_limits.max_actions as usize {
            return Err(EconError::LimitExceeded {
                rule: "strategy_actions_per_decision",
                limit: self.resource_limits.max_actions.to_string(),
                observed: count.to_string(),
            });
        }
        Ok(())
    }

    /// Version 1 manifest document (byte-identical to the frozen artifact format).
    fn to_json_v1(&self) -> Json {
        Json::object()
            .set("schema_version", Json::str(self.schema_version.clone()))
            .set("strategy_id", Json::str(self.strategy_id.as_str()))
            .set("strategy_version", Json::str(self.strategy_version.clone()))
            .set("artifact_digest", Json::str(self.artifact_digest.hex()))
            .set(
                "engine_compat_version",
                Json::str(self.engine_compat_version.clone()),
            )
            .set("ir_version", Json::str(self.ir_version.clone()))
            .set(
                "operator_set_version",
                Json::str(self.operator_set_version.clone()),
            )
            .set(
                "input_schema_version",
                Json::str(self.input_schema_version.clone()),
            )
            .set(
                "output_schema_version",
                Json::str(self.output_schema_version.clone()),
            )
            .set(
                "state_schema_version",
                Json::str(self.state_schema_version.clone()),
            )
            .set(
                "feature_requirements",
                Json::array(
                    self.feature_requirements
                        .iter()
                        .map(|s| Json::str(s.clone()))
                        .collect(),
                ),
            )
            .set(
                "required_market_depth",
                Json::int(self.required_market_depth as i64),
            )
            .set(
                "mode_compat",
                Json::array(
                    self.mode_compat
                        .iter()
                        .map(|s| Json::str(s.clone()))
                        .collect(),
                ),
            )
            .set(
                "product_compat",
                Json::array(
                    self.product_compat
                        .iter()
                        .map(|p| Json::str(p.as_str()))
                        .collect(),
                ),
            )
            .set("parameters_digest", Json::str(self.parameters_digest.hex()))
            .set("numeric_context", Json::str(self.numeric_context.clone()))
            .set(
                "warmup_requirements",
                Json::int(self.warmup_requirements as i64),
            )
            .set(
                "state_restore_policy",
                Json::str(self.state_restore_policy.clone()),
            )
            .set(
                "declared_dependencies",
                Json::array(
                    self.declared_dependencies
                        .iter()
                        .map(|s| Json::str(s.clone()))
                        .collect(),
                ),
            )
            .set(
                "resource_limits",
                Json::object()
                    .set(
                        "max_state_bytes",
                        Json::int(self.resource_limits.max_state_bytes as i64),
                    )
                    .set(
                        "max_event_work",
                        Json::int(self.resource_limits.max_event_work as i64),
                    )
                    .set(
                        "max_actions",
                        Json::int(self.resource_limits.max_actions as i64),
                    )
                    .set(
                        "max_memory_bytes",
                        Json::int(self.resource_limits.max_memory_bytes as i64),
                    ),
            )
            .set(
                "authorized_capabilities",
                Json::array(
                    self.authorized_capabilities
                        .iter()
                        .map(|s| Json::str(s.clone()))
                        .collect(),
                ),
            )
            .set(
                "source_build_identity",
                Json::str(self.source_build_identity.clone()),
            )
    }

    /// Canonical manifest document. Version 1 output is byte-identical to the historical
    /// artifact format; version 2 explicitly appends the component-plan extensions.
    pub fn to_json(&self) -> Json {
        if self.schema_version == COMPONENT_MANIFEST_SCHEMA {
            self.to_json_v2()
        } else {
            self.to_json_v1()
        }
    }

    /// Serialize including the version 2 component-plan extensions.
    fn to_json_v2(&self) -> Json {
        let document = self
            .to_json_v1()
            .set(
                "source_bindings",
                Json::array(
                    self.source_bindings
                        .iter()
                        .map(SourceBinding::to_json)
                        .collect(),
                ),
            )
            .set(
                "calculation_plan",
                match &self.calculation_plan {
                    Some(plan) => plan.to_json(),
                    None => Json::Null,
                },
            )
            .set(
                "decision_triggers",
                Json::array(
                    self.decision_triggers
                        .iter()
                        .map(|channel| Json::str(channel.as_str()))
                        .collect(),
                ),
            );
        // Only append the declared deadline when one is actually declared. That keeps
        // every existing version 2 manifest document (and therefore its digest and any
        // frozen experiment identity bound to it) byte-identical.
        let document = match self.order_deadline_ns {
            Some(value) => document.set("order_deadline_ns", Json::int(value)),
            None => document,
        };
        match self.native_program_digest {
            Some(digest) => document.set("native_program_digest", Json::str(digest.hex())),
            None => document,
        }
    }

    pub fn from_json(value: &Json) -> Result<StrategyManifest> {
        reject_unknown_fields(value, MANIFEST_FIELDS)?;
        let resource = value
            .get("resource_limits")
            .ok_or_else(|| EconError::InvalidJson("missing resource_limits".into()))?;
        reject_unknown_fields(
            resource,
            &[
                "max_state_bytes",
                "max_event_work",
                "max_actions",
                "max_memory_bytes",
            ],
        )?;
        let schema_version = value.str_field("schema_version")?.to_string();
        let source_bindings = match value.get("source_bindings") {
            Some(Json::Null) | None => Vec::new(),
            Some(Json::Array(items)) => items
                .iter()
                .map(SourceBinding::from_json)
                .collect::<Result<Vec<_>>>()?,
            Some(_) => {
                return Err(EconError::InvalidJson(
                    "source_bindings must be an array".into(),
                ))
            }
        };
        let calculation_plan = match value.get("calculation_plan") {
            Some(Json::Null) | None => None,
            Some(plan) => Some(CalculationPlan::from_json(plan)?),
        };
        let decision_triggers = match value.get("decision_triggers") {
            Some(Json::Null) | None => Vec::new(),
            Some(Json::Array(items)) => items
                .iter()
                .map(|item| {
                    let channel = item
                        .as_str()
                        .ok_or_else(|| EconError::InvalidJson("trigger is not a string".into()))?;
                    ChannelKind::parse(channel)
                })
                .collect::<Result<Vec<_>>>()?,
            Some(_) => {
                return Err(EconError::InvalidJson(
                    "decision_triggers must be an array".into(),
                ))
            }
        };
        let order_deadline_ns = match value.get("order_deadline_ns") {
            Some(Json::Null) | None => None,
            Some(Json::Int(raw)) => Some(*raw),
            Some(_) => {
                return Err(EconError::InvalidJson(
                    "order_deadline_ns must be an integer".into(),
                ))
            }
        };
        let native_program_digest = value.config_str("native_program_digest")?.map(Digest::parse_hex).transpose()?;
        if schema_version != COMPONENT_MANIFEST_SCHEMA {
            if !source_bindings.is_empty()
                || calculation_plan.is_some()
                || !decision_triggers.is_empty()
                || order_deadline_ns.is_some()
                || native_program_digest.is_some()
            {
                return Err(EconError::InvalidInput(
                    "component plan fields require myrmeon-strategy-manifest/2".into(),
                ));
            }
        }
        Ok(StrategyManifest {
            schema_version: value.str_field("schema_version")?.to_string(),
            strategy_id: StrategyId::new(value.str_field("strategy_id")?)?,
            strategy_version: value.str_field("strategy_version")?.to_string(),
            artifact_digest: Digest::parse_hex(value.str_field("artifact_digest")?)?,
            engine_compat_version: value.str_field("engine_compat_version")?.to_string(),
            ir_version: value.str_field("ir_version")?.to_string(),
            operator_set_version: value.str_field("operator_set_version")?.to_string(),
            input_schema_version: value.str_field("input_schema_version")?.to_string(),
            output_schema_version: value.str_field("output_schema_version")?.to_string(),
            state_schema_version: value.str_field("state_schema_version")?.to_string(),
            feature_requirements: string_array(value, "feature_requirements")?,
            required_market_depth: value.uint_field("required_market_depth")?,
            mode_compat: string_array(value, "mode_compat")?,
            product_compat: string_array(value, "product_compat")?
                .iter()
                .map(|p| Product::parse(p))
                .collect::<Result<_>>()?,
            parameters_digest: Digest::parse_hex(value.str_field("parameters_digest")?)?,
            numeric_context: value.str_field("numeric_context")?.to_string(),
            warmup_requirements: value.uint_field("warmup_requirements")?,
            state_restore_policy: value.str_field("state_restore_policy")?.to_string(),
            declared_dependencies: string_array(value, "declared_dependencies")?,
            resource_limits: ResourceLimits {
                max_state_bytes: u64::try_from(resource.int_field("max_state_bytes")?).map_err(|_| EconError::InvalidInput("negative max_state_bytes".into()))?,
                max_event_work: resource.uint_field("max_event_work")?,
                max_actions: resource.uint_field("max_actions")?,
                max_memory_bytes: u64::try_from(resource.int_field("max_memory_bytes")?).map_err(|_| EconError::InvalidInput("negative max_memory_bytes".into()))?,
            },
            authorized_capabilities: string_array(value, "authorized_capabilities")?,
            source_build_identity: value.str_field("source_build_identity")?.to_string(),
            source_bindings,
            calculation_plan,
            decision_triggers,
            order_deadline_ns,
            native_program_digest,
        })
    }

    pub fn digest(&self) -> Digest {
        Digest::of_json(&self.to_json())
    }

    /// This manifest requires a Service-owned Worker with verified ordered A/D input.
    pub const MANAGED_ORDERED_CANDLE: &'static str = "MANAGED_ORDERED_CANDLE";

    pub fn requires_managed_ordered_candle(&self) -> bool {
        self.authorized_capabilities.iter().any(|cap| cap == Self::MANAGED_ORDERED_CANDLE)
    }

    pub(crate) fn is_ordered_cpu_candle(instance: &crate::component::ComponentInstance) -> bool {
        instance.component_id == "online.candle" && instance.semantic_version == "2"
            && instance.parameters.get("backend").and_then(Json::as_str).unwrap_or("cpu") == "cpu"
    }

    pub fn allow_managed_ordered_candle(&mut self, registry: &ComponentRegistry) -> bool {
        let Some(plan) = self.calculation_plan.as_ref() else { return false; };
        if !plan.instances.iter().any(Self::is_ordered_cpu_candle) || !plan.instances.iter().all(|instance|
            Self::is_ordered_cpu_candle(instance) || registry.supports_live(&instance.component_id, &instance.semantic_version)) {
            return false;
        }
        self.authorized_capabilities.push(Self::MANAGED_ORDERED_CANDLE.into());
        true
    }

    /// Build a strict version 2 component-plan manifest with declared market sources and
    /// a compiled-shape calculation plan. Execution/product authorization stays explicit:
    /// `product` is the execution scope product and `authorized_capabilities` must contain
    /// the matching IOC capability and `READ_MARKET` for any data binding.
    pub fn component_plan_manifest(
        strategy_id: &str,
        strategy_version: &str,
        plan: CalculationPlan,
        source_bindings: Vec<SourceBinding>,
        decision_triggers: Vec<ChannelKind>,
        product: Product,
        authorized_capabilities: Vec<String>,
        registry: &ComponentRegistry,
    ) -> Result<StrategyManifest> {
        let mut feature_requirements = Vec::new();
        let mut declared_dependencies = Vec::new();
        let mut warmup_requirements = 0u64;
        for instance in &plan.instances {
            feature_requirements.push(instance.instance_id.clone());
            declared_dependencies.push(format!(
                "component:{}@{}",
                instance.component_id, instance.semantic_version
            ));
            let descriptor = registry
                .describe(&instance.component_id, &instance.semantic_version)
                .ok_or(EconError::Unsupported("unknown component or version"))?;
            warmup_requirements = warmup_requirements.max(descriptor.warmup_samples);
        }
        feature_requirements.sort();
        let mut mode_compat = vec!["BACKTEST".into(), "PAPER".into()];
        if plan.instances.iter().all(|instance| {
            registry.supports_live(&instance.component_id, &instance.semantic_version)
        }) {
            mode_compat.push("LIVE_CONTROLLED".into());
        }
        // Size the manifest from the installed instance parameters, including low-work
        // components with long windows. Generic registry defaults cannot describe those.
        let compiled = CompiledPlan::compile(&plan, registry, ComponentLimits::for_plan(&plan))?;
        let max_state_bytes = 262_144.max(compiled.declared_state_bytes()?);
        let max_event_work = 4_096.max(compiled.declared_event_work());
        warmup_requirements=warmup_requirements.max(compiled.declared_warmup_samples());
        let plan_digest = plan.digest();
        Ok(StrategyManifest {
            schema_version: COMPONENT_MANIFEST_SCHEMA.to_string(),
            strategy_id: StrategyId::new(strategy_id)?,
            strategy_version: strategy_version.to_string(),
            artifact_digest: plan_digest,
            engine_compat_version: COMPONENT_ENGINE_COMPAT_VERSION.to_string(),
            ir_version: IR_SCHEMA.to_string(),
            operator_set_version: COMPONENT_OPERATOR_SET_VERSION.to_string(),
            input_schema_version: "myrmeon-input/1".to_string(),
            output_schema_version: "myrmeon-output/1".to_string(),
            state_schema_version: COMPONENT_STATE_SCHEMA.to_string(),
            feature_requirements,
            required_market_depth: source_bindings
                .iter()
                .map(|binding| binding.required_depth)
                .max()
                .unwrap_or(0),
            mode_compat,
            product_compat: vec![product],
            parameters_digest: Digest::of(plan_digest.as_bytes()),
            numeric_context: "exact-fixed-1e-8".to_string(),
            warmup_requirements,
            state_restore_policy: "EXACT_OR_REWARM".to_string(),
            declared_dependencies,
            resource_limits: ResourceLimits {
                max_state_bytes,
                max_event_work,
                max_actions: 4,
                max_memory_bytes: 4_194_304,
            },
            authorized_capabilities,
            source_build_identity: "myrmeon-core/component-plan-runtime".to_string(),
            source_bindings,
            calculation_plan: Some(plan),
            decision_triggers,
            order_deadline_ns: None,
            native_program_digest: None,
        })
    }

    /// Declared per-strategy order validity window (logical ns) from the original trigger
    /// visibility boundary, or `None` for the frozen legacy execution-lane deadline.
    pub fn declared_order_deadline_ns(&self) -> Option<i64> {
        self.order_deadline_ns
    }

    /// Absolute logical order deadline for one consumed trigger. It is always computed
    /// from the *existing* trigger visibility boundary (`trigger_available_at_ns`), so a
    /// delayed consumer can never extend the original order validity window.
    pub fn absolute_order_deadline_ns(&self, trigger_available_at_ns: i64) -> Result<Option<i64>> {
        match self.order_deadline_ns {
            None => Ok(None),
            Some(declared) => {
                if declared <= 0 {
                    return Err(EconError::InvalidInput(
                        "manifest order deadline is outside the permitted range".into(),
                    ));
                }
                trigger_available_at_ns
                    .checked_add(declared)
                    .map(Some)
                    .ok_or(EconError::Overflow("strategy order deadline"))
            }
        }
    }

    /// Strict install validation against this engine build.
    /// A simulated projection cannot establish Worker or Service execution authority,
    /// even when an operator supplies a matching digest and deadline.
    pub fn check_service_eligibility(&self) -> Result<()> {
        if self.authorized_capabilities.iter().any(|c| c == crate::native_order::NativeOrder::PREDICTION_REPLAY) {
            return Err(EconError::Unsupported("prediction immediate projection is Backtest-only"));
        }
        Ok(())
    }

    pub fn verify(&self) -> Result<()> {
        if self.schema_version == COMPONENT_MANIFEST_SCHEMA {
            return self.verify_component_plan();
        }
        self.verify_legacy()
    }

    fn verify_legacy(&self) -> Result<()> {
        if self.schema_version != MANIFEST_SCHEMA {
            return Err(EconError::Unsupported("manifest schema version"));
        }
        if !self.source_bindings.is_empty()
            || self.calculation_plan.is_some()
            || !self.decision_triggers.is_empty()
            || self.order_deadline_ns.is_some()
        {
            return Err(EconError::InvalidInput(
                "component plan fields require myrmeon-strategy-manifest/2".into(),
            ));
        }
        if self.engine_compat_version != ENGINE_COMPAT_VERSION {
            return Err(EconError::Unsupported("engine compatibility version"));
        }
        if self.ir_version != IR_SCHEMA {
            return Err(EconError::Unsupported("IR version"));
        }
        if self.operator_set_version != OPERATOR_SET_VERSION {
            return Err(EconError::Unsupported("operator set version"));
        }
        if self.numeric_context != "exact-fixed-1e-8" {
            return Err(EconError::Unsupported("numeric context"));
        }
        if self.resource_limits.max_actions == 0 || self.resource_limits.max_actions > 16 {
            return Err(EconError::InvalidInput(
                "max_actions must be in 1..=16".into(),
            ));
        }
        for capability in &self.authorized_capabilities {
            match capability.as_str() {
                "SPOT_IOC" | "PERP_IOC" | "READ_MARKET" | "READ_ACCOUNT_VIEW" => {}
                other => {
                    return Err(EconError::Unsupported(
                        match other {
                            "PYTHON_CALLBACK" => "python callback",
                            "RAW_SIGNING" => "raw signing",
                            "DIRECT_LEDGER_WRITE" => "direct ledger write",
                            "NETWORK_EGRESS" => "network egress",
                            _ => "unauthorized capability",
                        },
                    ))
                }
            }
        }
        Ok(())
    }

    /// Version 2 component-plan manifest validation (strict; no implicit defaults).
    fn verify_component_plan(&self) -> Result<()> {
        if self.schema_version != COMPONENT_MANIFEST_SCHEMA {
            return Err(EconError::Unsupported("manifest schema version"));
        }
        if self.engine_compat_version != COMPONENT_ENGINE_COMPAT_VERSION {
            return Err(EconError::Unsupported("component engine compatibility version"));
        }
        // The rule IR document stays `myrmeon-strategy-ir/1` so `Program` identity digests are
        // unchanged between legacy and component strategies; the operand extension is
        // versioned by the operator set instead.
        if self.ir_version != IR_SCHEMA {
            return Err(EconError::Unsupported("IR version"));
        }
        if self.operator_set_version != COMPONENT_OPERATOR_SET_VERSION {
            return Err(EconError::Unsupported("component operator set version"));
        }
        if self.numeric_context != "exact-fixed-1e-8" {
            return Err(EconError::Unsupported("numeric context"));
        }
        if self.state_schema_version != COMPONENT_STATE_SCHEMA {
            return Err(EconError::Unsupported("component state schema version"));
        }
        if self.resource_limits.max_actions == 0 || self.resource_limits.max_actions > 16 {
            return Err(EconError::InvalidInput(
                "max_actions must be in 1..=16".into(),
            ));
        }
        if self.resource_limits.max_event_work == 0
            || self.resource_limits.max_state_bytes == 0
            || self.resource_limits.max_memory_bytes == 0
        {
            return Err(EconError::InvalidInput(
                "component plan resource limits must be non-zero".into(),
            ));
        }
        if let Some(declared) = self.order_deadline_ns {
            // Structural bound only: the trusted ExecutionAuthorization is the real
            // per-strategy bound and is checked by ExecutionAuthorization::validate.
            if declared <= 0 {
                return Err(EconError::InvalidInput("order_deadline_ns must be positive".into()));
            }
        }
        let Some(plan) = self.calculation_plan.as_ref() else {
            return Err(EconError::InvalidInput(
                "component plan manifest requires calculation_plan".into(),
            ));
        };
        let instance_ids: std::collections::BTreeSet<&str> = plan
            .instances
            .iter()
            .map(|instance| instance.instance_id.as_str())
            .collect();
        for requirement in &self.feature_requirements {
            if !instance_ids.contains(requirement.as_str()) {
                return Err(EconError::InvalidInput(format!(
                    "feature requirement {requirement} is not a declared component instance"
                )));
            }
        }
        let mut aliases = std::collections::BTreeSet::new();
        for binding in &self.source_bindings {
            binding.validate()?;
            if !aliases.insert(binding.alias.as_str()) {
                return Err(EconError::DuplicateConflict {
                    key: format!("source binding alias {}", binding.alias),
                });
            }
        }
        for capability in &self.authorized_capabilities {
            match capability.as_str() {
                crate::native_order::NativeOrder::CAPABILITY | crate::native_order::NativeOrder::PREDICTION_REPLAY | "PREDICTION_BUDGET_BUY" | "PREDICTION_IOC" | "SPOT_IOC" | "PERP_IOC" | "READ_MARKET" | "READ_ACCOUNT_VIEW" => {}
                Self::MANAGED_ORDERED_CANDLE if self.native_program_digest.is_some()
                    && plan.instances.iter().any(Self::is_ordered_cpu_candle) => {}
                other => {
                    return Err(EconError::Unsupported(
                        match other {
                            "PYTHON_CALLBACK" => "python callback",
                            "RAW_SIGNING" => "raw signing",
                            "DIRECT_LEDGER_WRITE" => "direct ledger write",
                            "NETWORK_EGRESS" => "network egress",
                            _ => "unauthorized capability",
                        },
                    ))
                }
            }
        }
        let native_capability = self.authorized_capabilities.iter().any(|cap| cap == crate::native_order::NativeOrder::CAPABILITY);
        if self.authorized_capabilities.iter().any(|c| c == crate::native_order::NativeOrder::PREDICTION_REPLAY) {
            if native_capability || self.mode_compat != ["BACKTEST"] || self.product_compat != [Product::PredictionClaim]
                || self.native_program_digest.is_none() || self.order_deadline_ns.is_none()
            {
                return Err(EconError::InvalidInput("prediction immediate replay requires an exclusive Backtest manifest, pinned program and deadline".into()));
            }
            return Ok(());
        }
        if native_capability != self.native_program_digest.is_some()
            || native_capability && (self.order_deadline_ns.is_none()
                || self.mode_compat.is_empty()
                || self.mode_compat.iter().any(|mode| !matches!(mode.as_str(), "LIVE" | "LIVE_CONTROLLED")))
        {
            return Err(EconError::InvalidInput("venue-native authorization needs a pinned program, dispatch deadline and native-only manifest modes".into()));
        }
        Ok(())
    }

    pub fn with_defaults(strategy: &str) -> Result<StrategyManifest> {
        Ok(StrategyManifest {
            schema_version: MANIFEST_SCHEMA.to_string(),
            strategy_id: StrategyId::new(strategy)?,
            strategy_version: "1.0.0".to_string(),
            artifact_digest: Digest::of(strategy.as_bytes()),
            engine_compat_version: ENGINE_COMPAT_VERSION.to_string(),
            ir_version: IR_SCHEMA.to_string(),
            operator_set_version: OPERATOR_SET_VERSION.to_string(),
            input_schema_version: "myrmeon-input/1".to_string(),
            output_schema_version: "myrmeon-output/1".to_string(),
            state_schema_version: "myrmeon-state/1".to_string(),
            feature_requirements: vec!["ema_fast".into(), "ema_slow".into()],
            required_market_depth: 1,
            mode_compat: vec![
                "BACKTEST".into(),
                "PAPER".into(),
                "LIVE_CONTROLLED".into(),
            ],
            product_compat: vec![Product::Spot],
            parameters_digest: Digest::of(b"params"),
            numeric_context: "exact-fixed-1e-8".to_string(),
            warmup_requirements: 20,
            state_restore_policy: "EXACT_OR_REWARM".to_string(),
            declared_dependencies: vec![],
            resource_limits: ResourceLimits {
                max_state_bytes: 65536,
                max_event_work: 4096,
                max_actions: 2,
                max_memory_bytes: 1_048_576,
            },
            authorized_capabilities: vec!["READ_MARKET".into(), "SPOT_IOC".into()],
            source_build_identity: "candidate-build".to_string(),
            source_bindings: Vec::new(),
            calculation_plan: None,
            decision_triggers: Vec::new(),
            order_deadline_ns: None,
            native_program_digest: None,
        })
    }
}

// --------------------------------------------------------------------------------------
// Per-strategy order deadlines (I08)
//
// The shared market cut is one fact for every strategy on a channel. An order validity
// window is *per strategy*: it comes from the strategy manifest (declared window) and is
// bounded by a trusted execution authorization (external approval bound to the exact
// manifest digest + strategy identity + auth generation). The effective deadline is
// always derived from the original trigger visibility boundary
// (`ExactCutRef::available_at_ns`), never from the time at which the consumer happens to
// process the event, so a delayed or replayed consumption can never extend/reset it.
// The frozen legacy path (manifest without a declared window) returns `None` and keeps
// the execution lane's configured order deadline unchanged.
// --------------------------------------------------------------------------------------

/// Trusted per-strategy execution authorization bound to the exact artifact identity.
///
/// It is issued by the external management/approval chain (never by a strategy or by the
/// MCP facade itself) and is the authoritative bound for the declared order window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionAuthorization {
    pub schema_version: String,
    pub authorization_ref: String,
    pub strategy_id: StrategyId,
    pub strategy_version: String,
    pub manifest_digest: Digest,
    pub max_order_deadline_ns: i64,
    pub auth_generation: u64,
}

impl ExecutionAuthorization {
    pub fn new(
        authorization_ref: impl Into<String>,
        strategy_id: StrategyId,
        strategy_version: impl Into<String>,
        manifest_digest: Digest,
        max_order_deadline_ns: i64,
        auth_generation: u64,
    ) -> Result<ExecutionAuthorization> {
        let authorization = ExecutionAuthorization {
            schema_version: STRATEGY_EXECUTION_AUTHORIZATION_SCHEMA.to_string(),
            authorization_ref: authorization_ref.into(),
            strategy_id,
            strategy_version: strategy_version.into(),
            manifest_digest,
            max_order_deadline_ns,
            auth_generation,
        };
        authorization.validate_basics()?;
        Ok(authorization)
    }

    fn validate_basics(&self) -> Result<()> {
        if self.schema_version != STRATEGY_EXECUTION_AUTHORIZATION_SCHEMA {
            return Err(EconError::Unsupported(
                "execution authorization schema version",
            ));
        }
        if self.authorization_ref.trim().is_empty() || self.authorization_ref.len() > 128 {
            return Err(EconError::InvalidInput(
                "execution authorization requires a bounded authorization_ref".into(),
            ));
        }
        if self.strategy_version.trim().is_empty() {
            return Err(EconError::InvalidInput(
                "execution authorization requires a strategy version".into(),
            ));
        }
        if self.max_order_deadline_ns <= 0 {
            return Err(EconError::InvalidInput("authorized order validity must be positive".into()));
        }
        if self.auth_generation == 0 {
            return Err(EconError::InvalidInput(
                "execution authorization generation must be non-zero".into(),
            ));
        }
        Ok(())
    }

    /// Bind this authorization to the exact strategy artifact and bound its window.
    pub fn validate(&self, manifest: &StrategyManifest) -> Result<()> {
        self.validate_basics()?;
        if self.strategy_id != manifest.strategy_id {
            return Err(EconError::InvalidInput(
                "execution authorization strategy mismatch".into(),
            ));
        }
        if self.strategy_version != manifest.strategy_version {
            return Err(EconError::InvalidInput(
                "execution authorization strategy version mismatch".into(),
            ));
        }
        if self.manifest_digest != manifest.digest() {
            return Err(EconError::InvalidInput(
                "execution authorization manifest digest mismatch".into(),
            ));
        }
        if let Some(declared) = manifest.order_deadline_ns {
            if declared > self.max_order_deadline_ns {
                return Err(EconError::InvalidInput(
                    "declared order deadline exceeds the execution authorization".into(),
                ));
            }
        }
        Ok(())
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str(self.schema_version.clone()))
            .set("authorization_ref", Json::str(self.authorization_ref.clone()))
            .set("strategy_id", Json::str(self.strategy_id.as_str()))
            .set(
                "strategy_version",
                Json::str(self.strategy_version.clone()),
            )
            .set("manifest_digest", Json::str(self.manifest_digest.hex()))
            .set(
                "max_order_deadline_ns",
                Json::int(self.max_order_deadline_ns),
            )
            .set("auth_generation", Json::int(self.auth_generation as i64))
    }

    pub fn from_json(value: &Json) -> Result<ExecutionAuthorization> {
        let authorization = ExecutionAuthorization {
            schema_version: value.str_field("schema")?.to_string(),
            authorization_ref: value.str_field("authorization_ref")?.to_string(),
            strategy_id: StrategyId::new(value.str_field("strategy_id")?)?,
            strategy_version: value.str_field("strategy_version")?.to_string(),
            manifest_digest: Digest::parse_hex(value.str_field("manifest_digest")?)?,
            max_order_deadline_ns: value.int_field("max_order_deadline_ns")?,
            auth_generation: value.int_field("auth_generation")? as u64,
        };
        authorization.validate_basics()?;
        Ok(authorization)
    }

    pub fn digest(&self) -> Digest {
        Digest::of_json(&self.to_json())
    }
}

/// One deterministic legal/expired evaluation of a strategy deadline at one observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeadlineStatus {
    Legal { remaining_ns: i64 },
    Expired { late_ns: i64 },
}

impl DeadlineStatus {
    pub fn is_legal(self) -> bool {
        matches!(self, DeadlineStatus::Legal { .. })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            DeadlineStatus::Legal { .. } => "LEGAL",
            DeadlineStatus::Expired { .. } => "EXPIRED",
        }
    }

    pub fn to_json(self) -> Json {
        match self {
            DeadlineStatus::Legal { remaining_ns } => Json::object()
                .set("status", Json::str("LEGAL"))
                .set("remaining_ns", Json::int(remaining_ns)),
            DeadlineStatus::Expired { late_ns } => Json::object()
                .set("status", Json::str("EXPIRED"))
                .set("late_ns", Json::int(late_ns)),
        }
    }
}

/// Computed per-strategy order deadline bound to the exact trigger it was derived from.
///
/// `deadline_ns = trigger_available_at_ns + manifest.order_deadline_ns`; the exact shared
/// cut is not modified, so its identity (`ExactCutRef::digest`) stays stable and the same
/// event can legally carry different per-strategy deadlines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrategyDeadline {
    pub schema_version: String,
    pub strategy_id: StrategyId,
    pub strategy_version: String,
    pub manifest_digest: Digest,
    pub authorization_ref: String,
    pub auth_generation: u64,
    pub declared_deadline_ns: i64,
    pub trigger_available_at_ns: i64,
    pub deadline_ns: i64,
    pub trigger_source_identity: String,
    pub trigger_cut_digest: Digest,
}

impl StrategyDeadline {
    /// Compute the per-strategy deadline for one consumed trigger. Returns `Ok(None)` for
    /// the frozen legacy manifest path (no declared window) without touching the cut.
    pub fn compute(
        manifest: &StrategyManifest,
        authorization: &ExecutionAuthorization,
        cut: &MarketCut,
    ) -> Result<Option<StrategyDeadline>> {
        let Some(declared) = manifest.order_deadline_ns else {
            return Ok(None);
        };
        authorization.validate(manifest)?;
        let trigger_available_at_ns = cut.cut_ref.available_at_ns;
        let deadline_ns = manifest
            .absolute_order_deadline_ns(trigger_available_at_ns)?
            .ok_or(EconError::InvalidInput(
                "manifest declares no order deadline".into(),
            ))?;
        Ok(Some(StrategyDeadline {
            schema_version: STRATEGY_ORDER_DEADLINE_SCHEMA.to_string(),
            strategy_id: manifest.strategy_id.clone(),
            strategy_version: manifest.strategy_version.clone(),
            manifest_digest: manifest.digest(),
            authorization_ref: authorization.authorization_ref.clone(),
            auth_generation: authorization.auth_generation,
            declared_deadline_ns: declared,
            trigger_available_at_ns,
            deadline_ns,
            trigger_source_identity: cut.cut_ref.source_identity.clone(),
            trigger_cut_digest: cut.cut_ref.digest(),
        }))
    }

    /// Evaluate legal/expired at one observed logical time. The deadline itself is fixed
    /// at computation time, so repeated observation/consumption never resets it.
    pub fn status_at(&self, now_ns: i64) -> DeadlineStatus {
        if now_ns <= self.deadline_ns {
            DeadlineStatus::Legal {
                remaining_ns: self.deadline_ns - now_ns,
            }
        } else {
            DeadlineStatus::Expired {
                late_ns: now_ns - self.deadline_ns,
            }
        }
    }

    /// Refuse a deadline that is applied to a different shared trigger than it was bound to.
    pub fn validate_trigger(&self, cut: &MarketCut) -> Result<()> {
        if self.trigger_source_identity != cut.cut_ref.source_identity
            || self.trigger_available_at_ns != cut.cut_ref.available_at_ns
            || self.trigger_cut_digest != cut.cut_ref.digest()
        {
            return Err(EconError::InvalidInput(
                "strategy deadline is bound to a different trigger".into(),
            ));
        }
        Ok(())
    }

    pub fn digest(&self) -> Digest {
        Digest::of_json(&self.to_json())
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str(self.schema_version.clone()))
            .set("strategy_id", Json::str(self.strategy_id.as_str()))
            .set(
                "strategy_version",
                Json::str(self.strategy_version.clone()),
            )
            .set("manifest_digest", Json::str(self.manifest_digest.hex()))
            .set(
                "authorization_ref",
                Json::str(self.authorization_ref.clone()),
            )
            .set("auth_generation", Json::int(self.auth_generation as i64))
            .set(
                "declared_deadline_ns",
                Json::int(self.declared_deadline_ns),
            )
            .set(
                "trigger_available_at_ns",
                Json::int(self.trigger_available_at_ns),
            )
            .set("deadline_ns", Json::int(self.deadline_ns))
            .set(
                "trigger_source_identity",
                Json::str(self.trigger_source_identity.clone()),
            )
            .set(
                "trigger_cut_digest",
                Json::str(self.trigger_cut_digest.hex()),
            )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Gt,
    Ge,
    Lt,
    Le,
    Eq,
}

impl CmpOp {
    pub fn eval(self, left: i128, right: i128) -> bool {
        match self {
            CmpOp::Gt => left > right,
            CmpOp::Ge => left >= right,
            CmpOp::Lt => left < right,
            CmpOp::Le => left <= right,
            CmpOp::Eq => left == right,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            CmpOp::Gt => "GT",
            CmpOp::Ge => "GE",
            CmpOp::Lt => "LT",
            CmpOp::Le => "LE",
            CmpOp::Eq => "EQ",
        }
    }

    pub fn parse(text: &str) -> Result<CmpOp> {
        Ok(match text {
            "GT" => CmpOp::Gt,
            "GE" => CmpOp::Ge,
            "LT" => CmpOp::Lt,
            "LE" => CmpOp::Le,
            "EQ" => CmpOp::Eq,
            other => return Err(EconError::InvalidInput(format!("unknown cmp op {other}"))),
        })
    }
}

/// Decimal operands have eight fractional digits. Products and quotients round toward zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arithmetic { Add, Sub, Mul, Div, Min, Max }

impl Arithmetic {
    fn parse(name: &str) -> Result<Self> {
        match name {
            "ADD" => Ok(Self::Add), "SUB" => Ok(Self::Sub), "MUL" => Ok(Self::Mul),
            "DIV" => Ok(Self::Div), "MIN" => Ok(Self::Min), "MAX" => Ok(Self::Max),
            _ => Err(EconError::InvalidInput(format!("unknown calculation {name}"))),
        }
    }

    fn name(self) -> &'static str {
        match self { Self::Add => "ADD", Self::Sub => "SUB", Self::Mul => "MUL",
            Self::Div => "DIV", Self::Min => "MIN", Self::Max => "MAX" }
    }

    fn apply(self, left: i128, right: i128) -> Option<i128> {
        use crate::fixed::SCALE;
        match self {
            Self::Add => left.checked_add(right),
            Self::Sub => left.checked_sub(right),
            Self::Mul => left.checked_mul(right)?.checked_div(SCALE),
            Self::Div => left.checked_mul(SCALE)?.checked_div(right),
            Self::Min => Some(left.min(right)),
            Self::Max => Some(left.max(right)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operand {
    LastPrice,
    BestBid,
    BestAsk,
    EmaFast,
    EmaSlow,
    Position,
    CashFree,
    BaseFree,
    Economic(EconomicField),
    ExitSlice(Box<scheduled_exit::Slice>),
    ExitEstimate { field:String, fee_bps:crate::fixed::Bps },
    RustCall(rust_extension::Call),
    StrategyOutput(String),
    Select { when: Box<Expr>, yes: Option<Box<Operand>>, no: Option<Box<Operand>> },
    AdaptiveEma { register:String, input:Box<Operand>, period:Box<Operand>, max_period:i64 },
    Const(i128),
    State { name: String, initial: i128 },
    Calc { op: Arithmetic, left: Box<Operand>, right: Box<Operand> },
    /// Declared component instance output (version 2 component plan IR).
    Component { instance_id: String },
    /// Declared raw visible source field (version 2 component plan IR).
    RawField { alias: String, field: String },
}

impl Operand {
    fn visible_value(&self, input: &StrategyInput) -> Result<Option<i128>> {
        Ok(match self {
            Operand::LastPrice => input.cut.last_price.map(|p| i128::from(p.raw())),
            Operand::BestBid => input.cut.bids.first().map(|l| i128::from(l.price.raw())),
            Operand::BestAsk => input.cut.asks.first().map(|l| i128::from(l.price.raw())),
            Operand::EmaFast => input.features.get("ema_fast").copied(),
            Operand::EmaSlow => input.features.get("ema_slow").copied(),
            Operand::Position => Some(input.account.position),
            Operand::CashFree => Some(input.account.cash_free),
            Operand::BaseFree => Some(input.account.base_free),
            Operand::Const(v) => Some(*v),
            _ => return Err(EconError::Unsupported("typed operands require the component plan engine")),
        })
    }

    pub fn eval(&self, input: &StrategyInput) -> Result<i128> {
        self.visible_value(input)?.ok_or_else(|| EconError::InvalidInput("strategy operand unavailable".into()))
    }

    pub fn to_json(&self) -> Json {
        match self {
            Operand::AdaptiveEma {register,input,period,max_period} => Json::object()
                .set("kind",Json::str("ADAPTIVE_EMA")).set("register",Json::str(register))
                .set("input",input.to_json()).set("period",period.to_json()).set("max_period",Json::int(*max_period)),
            Operand::RustCall(call) => call.json(),
            Operand::StrategyOutput(name) => Json::object().set("kind", Json::str("STRATEGY_OUTPUT")).set("name",Json::str(name)),
            Operand::Select {when,yes,no} => Json::object().set("kind",Json::str("SELECT"))
                .set("when",when.to_json()).set("then",yes.as_deref().map_or(Json::Null,Operand::to_json))
                .set("else",no.as_deref().map_or(Json::Null,Operand::to_json)),
            Operand::ExitSlice(s) => s.source.clone(),
            Operand::ExitEstimate{field,fee_bps} => Json::object().set("kind",Json::str("EXIT_ESTIMATE")).set("field",Json::str(field)).set("fee_bps",Json::int(fee_bps.raw())),
            Operand::Economic(field) => Json::object().set("kind",Json::str("ECONOMIC")).set("field",Json::str(field.name())),
            Operand::State { name, initial } => Json::object().set("kind",Json::str("STATE"))
                .set("name",Json::str(name)).set("initial",Json::str(Cash(*initial).to_canonical())),
            Operand::Calc { op, left, right } => Json::object().set("kind",Json::str("CALC"))
                .set("op",Json::str(op.name())).set("left",left.to_json()).set("right",right.to_json()),
            Operand::Const(v) => {
                Json::object().set("kind", Json::str("CONST")).set("value", Json::str(Cash(*v).to_canonical()))
            }
            Operand::Component { instance_id } => Json::object()
                .set("kind", Json::str("COMPONENT"))
                .set("instance_id", Json::str(instance_id.clone())),
            Operand::RawField { alias, field } => Json::object()
                .set("kind", Json::str("RAW_FIELD"))
                .set("alias", Json::str(alias.clone()))
                .set("field", Json::str(field.clone())),
            other => Json::object().set(
                "kind",
                Json::str(match other {
                    Operand::LastPrice => "LAST_PRICE",
                    Operand::BestBid => "BEST_BID",
                    Operand::BestAsk => "BEST_ASK",
                    Operand::EmaFast => "EMA_FAST",
                    Operand::EmaSlow => "EMA_SLOW",
                    Operand::Position => "POSITION",
                    Operand::CashFree => "CASH_FREE",
                    Operand::BaseFree => "BASE_FREE",
                    Operand::Select{..} | Operand::StrategyOutput(_) | Operand::RustCall(_) | Operand::AdaptiveEma{..} | Operand::ExitSlice(_) | Operand::ExitEstimate{..} | Operand::Economic(_) | Operand::Const(_) | Operand::State { .. } | Operand::Calc { .. } | Operand::Component { .. } | Operand::RawField { .. } => {
                        unreachable!()
                    }
                }),
            ),
        }
    }

    pub fn from_json(value: &Json) -> Result<Operand> {
        Ok(match value.str_field("kind")? {
            "RUST_CALL" => Operand::RustCall(rust_extension::Call::parse(value)?),
            "SELECT" => {
                value.config_fields("SELECT",&["kind","when","then","else"])?;
                let field=|key| value.get(key).ok_or(EconError::Unsupported("incomplete SELECT operand"));
                let branch=|key| match field(key)? {
                    Json::Null=>Ok(None), v=>Operand::from_json(v).map(|o|Some(Box::new(o)))
                };
                Operand::Select {when:Box::new(Expr::from_json(field("when")?)?),yes:branch("then")?,no:branch("else")?}
            }
            "STRATEGY_OUTPUT" => {
                value.config_fields("STRATEGY_OUTPUT", &["kind","name"])?;
                Operand::StrategyOutput(value.str_field("name")?.into())
            }
            "ADAPTIVE_EMA" => {
                value.config_fields("adaptive EMA",&["kind","register","input","period","max_period"])?;
                let child=|key|Operand::from_json(value.get(key).ok_or_else(||EconError::InvalidJson("missing EMA operand".into()))?).map(Box::new);
                Operand::AdaptiveEma{register:value.str_field("register")?.into(),input:child("input")?,period:child("period")?,max_period:value.int_field("max_period")?}
            }
            "EXIT_SLICE" => Operand::ExitSlice(Box::new(scheduled_exit::Slice::parse(value)?)),
            "EXIT_ESTIMATE" => {
                value.config_fields("exit estimate",&["kind","field","fee_bps"])?;
                let field=value.str_field("field")?;
                if !matches!(field,"NET_QUOTE"|"FEES"|"IMPACT"|"COST"){return Err(EconError::Unsupported("unknown exit projection"));}
                Operand::ExitEstimate{field:field.into(),fee_bps:crate::fixed::Bps::new(value.int_field("fee_bps")?)?}
            }
            "ECONOMIC" => {
                value.config_fields("economic input", &["kind", "field"])?;
                Operand::Economic(EconomicField::parse(value.str_field("field")?)?)
            }
            "STATE" => Operand::State { name: value.str_field("name")?.into(), initial: Cash::parse(value.str_field("initial")?)?.raw() },
            "CALC" => Operand::Calc { op: Arithmetic::parse(value.str_field("op")?)?,
                left: Box::new(Operand::from_json(value.get("left").ok_or_else(|| EconError::InvalidJson("missing left operand".into()))?)?),
                right: Box::new(Operand::from_json(value.get("right").ok_or_else(|| EconError::InvalidJson("missing right operand".into()))?)?) },
            "LAST_PRICE" => Operand::LastPrice,
            "BEST_BID" => Operand::BestBid,
            "BEST_ASK" => Operand::BestAsk,
            "EMA_FAST" => Operand::EmaFast,
            "EMA_SLOW" => Operand::EmaSlow,
            "POSITION" => Operand::Position,
            "CASH_FREE" => Operand::CashFree,
            "BASE_FREE" => Operand::BaseFree,
            "CONST" => Operand::Const(Cash::parse(value.str_field("value")?)?.raw()),
            "COMPONENT" => Operand::Component {
                instance_id: value.str_field("instance_id")?.to_string(),
            },
            "RAW_FIELD" => Operand::RawField {
                alias: value.str_field("alias")?.to_string(),
                field: value.str_field("field")?.to_string(),
            },
            other => return Err(EconError::InvalidInput(format!("unknown operand {other}"))),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    Always,
    Compare {
        left: Operand,
        op: CmpOp,
        right: Operand,
    },
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
}

impl Expr {
    pub fn eval(&self, input: &StrategyInput) -> Result<bool> {
        Ok(self.truth_with(&|operand| operand.visible_value(input))? == TruthValue::True)
    }

    pub fn depth(&self) -> usize {
        match self {
            Expr::Always | Expr::Compare { .. } => 1,
            Expr::And(items) | Expr::Or(items) => {
                1 + items.iter().map(Expr::depth).max().unwrap_or(0)
            }
            Expr::Not(inner) => 1 + inner.depth(),
        }
    }

    pub fn to_json(&self) -> Json {
        match self {
            Expr::Always => Json::object().set("kind", Json::str("ALWAYS")),
            Expr::Compare { left, op, right } => Json::object()
                .set("kind", Json::str("COMPARE"))
                .set("left", left.to_json())
                .set("op", Json::str(op.as_str()))
                .set("right", right.to_json()),
            Expr::And(items) => Json::object()
                .set("kind", Json::str("AND"))
                .set(
                    "items",
                    Json::array(items.iter().map(Expr::to_json).collect()),
                ),
            Expr::Or(items) => Json::object()
                .set("kind", Json::str("OR"))
                .set(
                    "items",
                    Json::array(items.iter().map(Expr::to_json).collect()),
                ),
            Expr::Not(inner) => Json::object()
                .set("kind", Json::str("NOT"))
                .set("item", inner.to_json()),
        }
    }

    pub fn from_json(value: &Json) -> Result<Expr> {
        Ok(match value.str_field("kind")? {
            "ALWAYS" => Expr::Always,
            "COMPARE" => Expr::Compare {
                left: Operand::from_json(
                    value
                        .get("left")
                        .ok_or_else(|| EconError::InvalidJson("missing left".into()))?,
                )?,
                op: CmpOp::parse(value.str_field("op")?)?,
                right: Operand::from_json(
                    value
                        .get("right")
                        .ok_or_else(|| EconError::InvalidJson("missing right".into()))?,
                )?,
            },
            "AND" => Expr::And(
                value
                    .get("items")
                    .and_then(Json::as_array)
                    .ok_or_else(|| EconError::InvalidJson("missing items".into()))?
                    .iter()
                    .map(Expr::from_json)
                    .collect::<Result<_>>()?,
            ),
            "OR" => Expr::Or(
                value
                    .get("items")
                    .and_then(Json::as_array)
                    .ok_or_else(|| EconError::InvalidJson("missing items".into()))?
                    .iter()
                    .map(Expr::from_json)
                    .collect::<Result<_>>()?,
            ),
            "NOT" => Expr::Not(Box::new(Expr::from_json(
                value
                    .get("item")
                    .ok_or_else(|| EconError::InvalidJson("missing item".into()))?,
            )?)),
            other => return Err(EconError::InvalidInput(format!("unknown expression {other}"))),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleAction {
    Custom(custom::Spec),
    BuyFakBudget { total_pusd: Operand, price_offset_bps: i64 },
    PlaceNative {
        dynamic: Option<Box<BoundTerm>>,
        side: Side,
        price: Option<Operand>,
        quantity: Option<Operand>,
        total_pusd: Option<Operand>,
        reduce_only: bool,
        native_order: crate::native_order::NativeOrder,
    },
    SetState { name: String, value: Operand },
    Protect { stop: Operand, take: Operand, price_offset_bps:i64 },
    TargetPosition { quantity: Operand, price_offset_bps: i64 },
    /// Buy with a fraction of free cash (bps) at best ask plus the offset (bps).
    BuyIoc {
        cash_bps: i64,
        price_offset_bps: i64,
    },
    /// Sell the whole free base inventory at best bid minus offset.
    SellAllIoc { price_offset_bps: i64 },
    NoOrder,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub id: String,
    pub when: Expr,
    pub action: RuleAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Program {
    pub rules: Vec<Rule>,
}

impl Program {
    /// Explicit native IOC composition still requires a pinned program, adapter,
    /// dispatch deadline and grant. A prediction buy must be a funded budget.
    pub fn supports_native_ioc(&self, venue: &str, product: Product) -> bool {
        let prediction = product == Product::PredictionClaim;
        if !matches!((venue, product),
            ("binance" | "binance-spot", Product::Spot)
            | ("binance" | "binance-usdm", Product::Perpetual)
            | ("polymarket", Product::PredictionClaim)
        ) {
            return false;
        }
        let mut trades = false;
        for rule in &self.rules {
            match rule.action {
                RuleAction::NoOrder | RuleAction::SetState { .. } | RuleAction::Custom(_) => continue,
                RuleAction::Protect { .. } | RuleAction::SellAllIoc { .. } => {}
                RuleAction::TargetPosition { .. } | RuleAction::BuyIoc { .. } if !prediction => {}
                RuleAction::BuyFakBudget { .. } if prediction => {}
                _ => return false,
            }
            trades = true;
        }
        trades
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str(IR_SCHEMA))
            .set(
                "rules",
                Json::array(
                    self.rules
                        .iter()
                        .map(|rule| {
                            Json::object()
                                .set("id", Json::str(rule.id.clone()))
                                .set("when", rule.when.to_json())
                                .set(
                                    "action",
                                    match &rule.action {
                                        RuleAction::Custom(spec) => spec.json(),
                                        RuleAction::SetState { name, value } => Json::object().set("kind", Json::str("SET_STATE"))
                                            .set("name",Json::str(name)).set("value",value.to_json()),
                                        RuleAction::Protect {stop,take,price_offset_bps}=>Json::object()
                                            .set("kind",Json::str("PROTECT_POSITION_IOC")).set("stop",stop.to_json())
                                            .set("take",take.to_json()).set("price_offset_bps",Json::int(*price_offset_bps)),
                                        RuleAction::TargetPosition { quantity, price_offset_bps } => Json::object().set("kind", Json::str("TARGET_POSITION_IOC"))
                                            .set("quantity",quantity.to_json()).set("price_offset_bps",Json::int(*price_offset_bps)),
                                        RuleAction::BuyFakBudget {total_pusd,price_offset_bps}=>Json::object().set("kind",Json::str("BUY_FAK_BUDGET"))
                                            .set("total_pusd",total_pusd.to_json()).set("price_offset_bps",Json::int(*price_offset_bps)),
                                        RuleAction::PlaceNative { side, price, quantity, total_pusd, reduce_only, native_order, dynamic } => {
                                            let row = native_order.write(Json::object())
                                                .set("kind", Json::str("PLACE_NATIVE"))
                                                .set("side", Json::str(side.as_str()));
                                            let row = if let Some(d)=dynamic {
                                                row.set("kind",Json::str("PLACE_NATIVE_BOUND")).set("dynamic_term",d.json())
                                            } else { row };
                                            let row = match price {
                                                Some(price) => row.set("price", price.to_json()),
                                                None => row,
                                            };
                                            let row = if *reduce_only { row.set("reduce_only", Json::Bool(true)) } else { row };
                                            let row = match quantity {
                                                Some(q) => row.set("quantity", q.to_json()),
                                                None => row,
                                            };
                                            match total_pusd {
                                                Some(budget) => row.set("total_pusd", budget.to_json()),
                                                None => row,
                                            }
                                        }
                                        RuleAction::BuyIoc {
                                            cash_bps,
                                            price_offset_bps,
                                        } => Json::object()
                                            .set("kind", Json::str("BUY_IOC"))
                                            .set("cash_bps", Json::int(*cash_bps))
                                            .set(
                                                "price_offset_bps",
                                                Json::int(*price_offset_bps),
                                            ),
                                        RuleAction::SellAllIoc { price_offset_bps } => Json::object()
                                            .set("kind", Json::str("SELL_ALL_IOC"))
                                            .set(
                                                "price_offset_bps",
                                                Json::int(*price_offset_bps),
                                            ),
                                        RuleAction::NoOrder => {
                                            Json::object().set("kind", Json::str("NO_ORDER"))
                                        }
                                    },
                                )
                        })
                        .collect(),
                ),
            )
    }

    pub fn from_json(value: &Json) -> Result<Program> {
        if value.get("schema").is_some_and(|schema| schema.as_str() != Some(IR_SCHEMA)) {
            return Err(EconError::InvalidJson("unsupported strategy program schema".into()));
        }
        let rules = value
            .get("rules")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing rules".into()))?;
        Ok(Program {
            rules: rules
                .iter()
                .map(|rule| {
                    let action = rule
                        .get("action")
                        .ok_or_else(|| EconError::InvalidJson("missing action".into()))?;
                    Ok(Rule {
                        id: rule.str_field("id")?.to_string(),
                        when: Expr::from_json(
                            rule.get("when")
                                .ok_or_else(|| EconError::InvalidJson("missing when".into()))?,
                        )?,
                        action: match action.str_field("kind")? {
                            "CUSTOM_STRATEGY" => RuleAction::Custom(custom::Spec::parse(action)?),
                            "SET_STATE" => RuleAction::SetState { name: action.str_field("name")?.into(),
                                value: Operand::from_json(action.get("value").ok_or_else(|| EconError::InvalidJson("missing state value".into()))?)? },
                            "PROTECT_POSITION_IOC" => {
                                action.config_fields("protect position",&["kind","stop","take","price_offset_bps"])?;
                                let read=|k|Operand::from_json(action.get(k).ok_or_else(||EconError::InvalidJson("missing protective threshold".into()))?);
                                RuleAction::Protect{stop:read("stop")?,take:read("take")?,price_offset_bps:action.int_field("price_offset_bps")?}
                            }
                            "TARGET_POSITION_IOC" => RuleAction::TargetPosition {
                                quantity: Operand::from_json(action.get("quantity").ok_or_else(|| EconError::InvalidJson("missing position target".into()))?)?,
                                price_offset_bps: action.int_field("price_offset_bps")? },
                            "BUY_FAK_BUDGET" => RuleAction::BuyFakBudget {
                                total_pusd: Operand::from_json(action.get("total_pusd").ok_or_else(||EconError::InvalidJson("missing pUSD budget".into()))?)?,
                                price_offset_bps:action.int_field("price_offset_bps")? },
                            "PLACE_NATIVE" | "PLACE_NATIVE_BOUND" => {
                                let bounded=action.str_field("kind")?=="PLACE_NATIVE_BOUND";
                                if bounded {
                                    action.config_fields("PLACE_NATIVE_BOUND rule",&["kind","side","price","quantity","total_pusd","reduce_only","native_order","dynamic_term"])?;
                                } else { action.config_fields("PLACE_NATIVE rule", &["kind", "side", "price", "quantity", "total_pusd", "reduce_only", "native_order"])?; }
                                let quantity = action.config_object("quantity")?.map(Operand::from_json).transpose()?;
                                let total_pusd = action.config_object("total_pusd")?.map(Operand::from_json).transpose()?;
                                let native_order = crate::native_order::NativeOrder::read(action)?
                                    .ok_or_else(|| EconError::InvalidJson("missing native_order".into()))?;
                                if [quantity.is_some(), total_pusd.is_some(), native_order.quote_order_qty.is_some(), native_order.close_position == Some(true)].into_iter().filter(|v| *v).count() != 1 {
                                    return Err(EconError::InvalidJson("PLACE_NATIVE needs exactly one sizing form".into()));
                                }
                                RuleAction::PlaceNative {
                                    dynamic: if bounded {
                                        let term=action.get("dynamic_term").ok_or_else(||EconError::InvalidJson("dynamic_term required".into()))?;
                                        Some(Box::new(BoundTerm::parse(term,&native_order)?))
                                    } else {None},
                                    side: Side::parse(action.str_field("side")?)?,
                                    price: action.config_object("price")?.map(Operand::from_json).transpose()?,
                                    quantity,
                                    total_pusd,
                                    reduce_only: action.config_bool("reduce_only")?.unwrap_or(false),
                                    native_order,
                                }
                            }
                            "BUY_IOC" => RuleAction::BuyIoc {
                                cash_bps: action.int_field("cash_bps")?,
                                price_offset_bps: action.int_field("price_offset_bps")?,
                            },
                            "SELL_ALL_IOC" => RuleAction::SellAllIoc {
                                price_offset_bps: action.int_field("price_offset_bps")?,
                            },
                            "NO_ORDER" => RuleAction::NoOrder,
                            other => {
                                return Err(EconError::InvalidInput(format!(
                                    "unknown rule action {other}"
                                )))
                            }
                        },
                    })
                })
                .collect::<Result<_>>()?,
        })
    }

    pub fn digest(&self) -> Digest {
        Digest::of_json(&self.to_json())
    }

    /// Repeated references to a register must agree on its initial value. This also
    /// makes misspelled names a validation error before a Worker can be activated.
    fn register_initials(&self, manifest: &StrategyManifest) -> Result<std::collections::BTreeMap<String, i128>> {
        use std::collections::{BTreeMap,BTreeSet};
        let mut written = BTreeSet::new();
        let mut initials = BTreeMap::new();
        let mut operands = Vec::new();
        let mut conditions = Vec::new();
        for (index,rule) in self.rules.iter().enumerate() {
            conditions.push(&rule.when);
            match &rule.action {
                RuleAction::Custom(spec) => {
                    if index!=0 || rule.when != Expr::Always || manifest.schema_version!=COMPONENT_MANIFEST_SCHEMA {
                        return Err(EconError::Unsupported("CUSTOM_STRATEGY must be the first, unconditional component rule"));
                    }
                    operands.extend(spec.inputs.values());
                }
                RuleAction::SetState {name,value} => { written.insert(name); operands.push(value); }
                RuleAction::Protect{stop,take,..}=>operands.extend([stop,take]),
                RuleAction::TargetPosition {quantity,..} => operands.push(quantity),
                RuleAction::BuyFakBudget {total_pusd,..} => operands.push(total_pusd),
                RuleAction::PlaceNative { price, quantity, total_pusd, dynamic, .. } => {
                    if let Some(d)=dynamic {operands.push(&d.value);}
                    operands.extend(price.iter().chain(quantity.iter()).chain(total_pusd.iter()));
                }
                _ => {}
            }
        }
        while !conditions.is_empty() || !operands.is_empty() {
          while let Some(expr) = conditions.pop() {
            match expr {
                Expr::Compare {left,right,..} => operands.extend([left,right]),
                Expr::And(items) | Expr::Or(items) => conditions.extend(items),
                Expr::Not(inner) => conditions.push(inner),
                Expr::Always => {}
            }
        }
          if let Some(op) = operands.pop() {
            match op {
                Operand::Select{when,yes,no} => {
                    if manifest.schema_version!=COMPONENT_MANIFEST_SCHEMA || when.depth()>8 {
                        return Err(EconError::Unsupported("SELECT requires component manifest and condition depth <= 8"));
                    }
                    conditions.push(when.as_ref());
                    operands.extend(yes.iter().chain(no.iter()).map(Box::as_ref));
                }
                Operand::StrategyOutput(name) => {
                    if !self.custom().is_some_and(|s|s.outputs.contains(name)) {
                        return Err(EconError::InvalidInput(format!("undeclared custom strategy output {name}")));
                    }
                }
                Operand::RustCall(call) => {
                    if manifest.schema_version != COMPONENT_MANIFEST_SCHEMA {
                        return Err(EconError::Unsupported("Rust functions require a component manifest"));
                    }
                    operands.extend(call.inputs());
                }
                Operand::AdaptiveEma{register,input,period,max_period} => {
                    if manifest.schema_version!=COMPONENT_MANIFEST_SCHEMA || !(1..=10000).contains(max_period)
                        || register.is_empty() || !written.contains(register) {
                        return Err(EconError::InvalidInput("adaptive EMA requires a declared state register and max_period 1..10000".into()));
                    }
                    operands.extend([input.as_ref(),period.as_ref()]);
                }
                Operand::ExitSlice(s) => {
                    if manifest.schema_version!=COMPONENT_MANIFEST_SCHEMA || !written.contains(&s.register)
                        || initials.insert(&s.register,&0).is_some_and(|old|*old!=0) {
                        return Err(EconError::Unsupported("EXIT_SLICE requires a declared zero-initialized time register"));
                    }
                }
                Operand::Economic(_) | Operand::ExitEstimate{..} if manifest.schema_version != COMPONENT_MANIFEST_SCHEMA =>
                    return Err(EconError::Unsupported("economic inputs require a component manifest")),
                Operand::State {name,initial} => {
                    if !written.contains(name) || initials.insert(name,initial).is_some_and(|old| old!=initial) {
                        return Err(EconError::InvalidInput(format!("undefined register or inconsistent initial value for {name}")));
                    }
                }
                Operand::Calc {left,right,..} => {
                    if manifest.schema_version != COMPONENT_MANIFEST_SCHEMA {
                        return Err(EconError::Unsupported("calculation operands require a component manifest"));
                    }
                    operands.extend([left.as_ref(),right.as_ref()]);
                }
                _ => {}
            }
        }
        }
        Ok(initials.into_iter().map(|(name,value)| (name.clone(),*value)).collect())
    }

    pub fn verify(&self, manifest: &StrategyManifest) -> Result<()> {
        if self.requires_external_strategy() && manifest.mode_compat.iter().any(|m|m=="LIVE")
            && (manifest.native_program_digest != Some(self.digest()) || manifest.order_deadline_ns.is_none()) {
            return Err(EconError::Unsupported("Python execution requires a pinned program and deadline"));
        }
        if let Some(digest) = manifest.native_program_digest {
            if self.digest() != digest {
                return Err(EconError::InvalidInput("native strategy program does not match its approved digest".into()));
            }
        }
        self.register_initials(manifest)?;
        for rule in &self.rules {
            if rule.when.depth() > 8 {
                return Err(EconError::InvalidInput("expression too deep".into()));
            }
            match &rule.action {
                RuleAction::SetState { name, .. } if name.is_empty() =>
                    return Err(EconError::InvalidInput("state name is empty".into())),
                RuleAction::BuyFakBudget { .. } | RuleAction::PlaceNative { .. } | RuleAction::SetState { .. } | RuleAction::Protect { .. } | RuleAction::TargetPosition { .. } if manifest.schema_version != COMPONENT_MANIFEST_SCHEMA =>
                    return Err(EconError::Unsupported("dynamic actions require a component manifest")),
                RuleAction::BuyIoc { cash_bps, .. } if !(1..=10_000).contains(cash_bps) => {
                    return Err(EconError::InvalidInput(
                        "cash_bps must be in 1..=10000".into(),
                    ))
                }
                _ => {}
            }
        }
        Ok(())
    }
}

mod bound_term;
pub use bound_term::BoundTerm;
mod economic;
pub use economic::{EconomicField, EconomicInputs};

/// Read-only account view handed to the strategy; never capital authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AccountView {
    pub economic: Option<EconomicInputs>,
    pub cash_free: i128,
    pub base_free: i128,
    pub position: i128,
    pub projected_position: Option<i128>,
    pub economic_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrategyInput {
    pub cut: MarketCut,
    pub trigger: TriggerKey,
    pub logical_time: LogicalTime,
    pub features: std::collections::BTreeMap<String, i128>,
    pub account: AccountView,
    /// Typed normalized market facts that drive this step, in source order. The legacy
    /// fixed-engine path leaves this empty; the component plan engine consumes it through
    /// the declared calculation plan and enforces point-in-time visibility itself.
    pub events: Vec<NormalizedMarketEvent>,
}

impl StrategyInput {
    /// Per-strategy order deadline for this exact trigger. It is derived from the
    /// original visibility boundary of `self.cut` and the trusted authorization, never
    /// from the time at which the event is consumed.
    pub fn strategy_deadline(
        &self,
        manifest: &StrategyManifest,
        authorization: &ExecutionAuthorization,
    ) -> Result<Option<StrategyDeadline>> {
        StrategyDeadline::compute(manifest, authorization, &self.cut)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkerState {
    pub schema: String,
    pub ema_fast: i128,
    pub ema_slow: i128,
    pub samples: u64,
    pub last_apply_sequence: u64,
    pub last_source_generation: u64,
    pub accepted_cursor: u64,
}

impl WorkerState {
    pub fn new(schema: &str) -> WorkerState {
        WorkerState {
            schema: schema.to_string(),
            ..WorkerState::default()
        }
    }

    pub fn digest(&self) -> Digest {
        Digest::of_json(
            &Json::object()
                .set("schema", Json::str(self.schema.clone()))
                .set("ema_fast", Json::str(Cash(self.ema_fast).to_canonical()))
                .set("ema_slow", Json::str(Cash(self.ema_slow).to_canonical()))
                .set("samples", Json::int(self.samples as i64))
                .set(
                    "last_apply_sequence",
                    Json::int(self.last_apply_sequence as i64),
                )
                .set(
                    "last_source_generation",
                    Json::int(self.last_source_generation as i64),
                )
                .set("accepted_cursor", Json::int(self.accepted_cursor as i64)),
        )
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        Json::object()
            .set("schema", Json::str(self.schema.clone()))
            .set("ema_fast", Json::str(Cash(self.ema_fast).to_canonical()))
            .set("ema_slow", Json::str(Cash(self.ema_slow).to_canonical()))
            .set("samples", Json::int(self.samples as i64))
            .set(
                "last_apply_sequence",
                Json::int(self.last_apply_sequence as i64),
            )
            .set(
                "last_source_generation",
                Json::int(self.last_source_generation as i64),
            )
            .set("accepted_cursor", Json::int(self.accepted_cursor as i64))
            .canonical_bytes()
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<WorkerState> {
        let text = std::str::from_utf8(bytes)
            .map_err(|_| EconError::InvalidInput("state is not UTF-8".into()))?;
        let value = Json::parse(text)?;
        Ok(WorkerState {
            schema: value.str_field("schema")?.to_string(),
            ema_fast: Cash::parse(value.str_field("ema_fast")?)?.raw(),
            ema_slow: Cash::parse(value.str_field("ema_slow")?)?.raw(),
            samples: value.int_field("samples")? as u64,
            last_apply_sequence: value.int_field("last_apply_sequence")? as u64,
            last_source_generation: value
                .int_field("last_source_generation")
                .unwrap_or(0) as u64,
            accepted_cursor: value.int_field("accepted_cursor")? as u64,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionDraft {
    pub state_before: Digest,
    pub position_guard: Option<(crate::ids::InstrumentId,Cash)>,
    pub actions: Vec<Action>,
    pub state_after: Digest,
}

/// Same engine trait is used by BACKTEST, PAPER and LIVE_CONTROLLED.
pub trait StrategyEngine: Send {
    fn install(&mut self, manifest: &StrategyManifest) -> Result<()>;
    fn on_event(
        &mut self,
        state: &mut WorkerState,
        input: &StrategyInput,
        clock: &dyn LogicalClock,
    ) -> Result<DecisionDraft>;
    fn on_decision_receipt(&mut self, state: &mut WorkerState, receipt: &DecisionReceipt);
    fn snapshot(&self, state: &WorkerState) -> Vec<u8> {
        state.to_bytes()
    }
    fn restore(&mut self, bytes: &[u8], cursor: u64) -> Result<WorkerState> {
        let mut state = WorkerState::from_bytes(bytes)?;
        state.accepted_cursor = cursor;
        Ok(state)
    }
    fn warmup(&mut self, state: &mut WorkerState, history: &[MarketCut]) -> Result<()>;
}

/// Native IR interpreter. Parameters are deterministic integers; no float math.
#[derive(Debug, Clone)]
pub struct NativeProgramEngine {
    manifest: Option<StrategyManifest>,
    program: Program,
    fast_period: i64,
    slow_period: i64,
    instrument: Option<crate::ids::InstrumentId>,
    venue: Option<crate::ids::VenueId>,
}

fn supported_cash_condition(expr: &Expr) -> bool {
    let visible = |v: &Operand| {
        matches!(
            v,
            Operand::BestBid
                | Operand::BestAsk
                | Operand::EmaFast
                | Operand::EmaSlow
                | Operand::Position
                | Operand::CashFree
                | Operand::BaseFree
                | Operand::Const(_)
        )
    };
    match expr {
        Expr::Always => true,
        Expr::Compare { left, right, .. } => visible(left) && visible(right),
        Expr::And(items) | Expr::Or(items) => items.iter().all(supported_cash_condition),
        Expr::Not(item) => supported_cash_condition(item),
    }
}

impl Program {
    /// The common, bounded native rule set for private cash simulations.
    pub fn from_local_cash(raw: &Json) -> Result<Self> {
        let program = Program::from_json(raw)?;
        if &program.to_json() != raw || program.rules.is_empty() {
            return Err(EconError::Conflict { what: "noncanonical or empty local program" });
        }
        // Refuse unsupported actions before data selection, even in a branch
        // that happens to be unreachable in this run.
        for rule in &program.rules {
            if !supported_cash_condition(&rule.when) {
                return Err(EconError::Unsupported("local cash condition"));
            }
            match &rule.action {
                RuleAction::NoOrder => {}
                RuleAction::BuyIoc {
                    price_offset_bps, ..
                }
                | RuleAction::SellAllIoc { price_offset_bps }
                    if (0..=10_000).contains(price_offset_bps) => {}
                _ => return Err(EconError::Unsupported("local cash action")),
            }
        }
        Ok(program)
    }
}

pub(crate) struct CashIntent {
    pub(crate) side: Side,
    pub(crate) price: Price,
    pub(crate) qty: Qty,
}

impl NativeProgramEngine {
    pub fn new(program: Program, fast_period: i64, slow_period: i64) -> Result<NativeProgramEngine> {
        if fast_period <= 0 || slow_period <= 0 || fast_period >= slow_period {
            return Err(EconError::InvalidInput(
                "ema periods must satisfy 0 < fast < slow".into(),
            ));
        }
        Ok(NativeProgramEngine {
            manifest: None,
            program,
            fast_period,
            slow_period,
            instrument: None,
            venue: None,
        })
    }

    pub fn set_scope(
        &mut self,
        venue: crate::ids::VenueId,
        instrument: crate::ids::InstrumentId,
    ) {
        self.venue = Some(venue);
        self.instrument = Some(instrument);
    }

    /// Advance only the native price indicators and the observed input cursor.
    /// A verified history can reconstruct these without evaluating rules,
    /// creating a proposal or advancing the accepted decision cursor.
    pub fn observe_cut(&self, state: &mut WorkerState, cut: &MarketCut) -> Result<bool> {
        let same_generation =
            cut.cut_ref.source_generation == state.last_source_generation;
        if same_generation
            && cut.cut_ref.apply_sequence <= state.last_apply_sequence
            && state.samples > 0
        {
            return Ok(false);
        }
        let price = cut
            .last_price
            .or_else(|| cut.bids.first().map(|l| l.price))
            .or_else(|| cut.asks.first().map(|l| l.price))
            .ok_or_else(|| EconError::InvalidInput("market cut without price".into()))?;
        state.ema_fast = Self::update_ema(state.ema_fast, price.raw() as i128, self.fast_period);
        state.ema_slow = Self::update_ema(state.ema_slow, price.raw() as i128, self.slow_period);
        state.samples += 1;
        state.last_apply_sequence = cut.cut_ref.apply_sequence;
        state.last_source_generation = cut.cut_ref.source_generation;
        Ok(true)
    }

    /// Evaluate the closed native rule set against an already observed cut.
    /// This is pure and does not advance state, invoke Worker callbacks, admit
    /// a decision or access a venue. Local audits use the original account view.
    pub fn actions_for_observation(&self, state: &WorkerState, input: &StrategyInput) -> Result<Vec<Action>> {
        let mut actions = Vec::new();
        for intent in self.cash_intents(state, input)? {
            actions.push(Action::PlaceIoc {
                venue: self.venue.clone().ok_or(EconError::InvalidInput("venue not configured".into()))?,
                instrument: self.instrument.clone().ok_or(EconError::InvalidInput("instrument not configured".into()))?,
                product: Product::Spot,
                side: intent.side,
                price: intent.price,
                qty: intent.qty,
            });
        }
        if actions.is_empty() {
            actions.push(Action::NoOrder);
        }
        Ok(actions)
    }

    // Evaluate amounts before binding to an order type. The execution model
    // owns the quantity grid, funding tests, venue identity and settlement.
    pub(crate) fn cash_intents(&self, state: &WorkerState, input: &StrategyInput) -> Result<Vec<CashIntent>> {
        let manifest = self.manifest.as_ref()
            .ok_or_else(|| EconError::InvalidInput("engine not installed".into()))?;
        // Rules must observe the features derived from the updated private state.
        let mut eval_input = input.clone();
        eval_input.features = compute_features(&input.cut, state);
        let input = &eval_input;

        let mut actions = Vec::new();
        for rule in &self.program.rules {
            if !rule.when.eval(input)? {
                continue;
            }
            match rule.action {
                RuleAction::Custom(_) | RuleAction::BuyFakBudget { .. } | RuleAction::PlaceNative { .. } | RuleAction::SetState { .. } | RuleAction::Protect { .. } | RuleAction::TargetPosition { .. } =>
                    return Err(EconError::Unsupported("dynamic actions require a component manifest")),
                RuleAction::NoOrder => {}
                RuleAction::BuyIoc {
                    cash_bps,
                    price_offset_bps,
                } => {
                    let base = Self::best_price(&input.cut, Side::Buy)
                        .ok_or_else(|| EconError::InvalidInput("no ask liquidity".into()))?;
                    let limit = Self::offset_price(base, price_offset_bps, Side::Buy)?;
                    let budget = crate::fixed::scale_ratio(
                        Cash(input.account.cash_free),
                        cash_bps as i128,
                        10_000,
                        false,
                    )?;
                    let qty = crate::ledger::cash_to_qty(scale_qty(budget, limit)?)?;
                    if qty.is_positive() {
                        actions.push(CashIntent { side: Side::Buy, price: limit, qty });
                    }
                }
                RuleAction::SellAllIoc { price_offset_bps } => {
                    if input.account.base_free > 0 {
                        let base = Self::best_price(&input.cut, Side::Sell)
                            .ok_or_else(|| EconError::InvalidInput("no bid liquidity".into()))?;
                        let limit = Self::offset_price(base, price_offset_bps, Side::Sell)?;
                        let qty = crate::ledger::cash_to_qty(Cash(input.account.base_free))?;
                        actions.push(CashIntent { side: Side::Sell, price: limit, qty });
                    }
                }
            }
        }
        manifest.check_action_count(actions.len())?;
        Ok(actions)
    }

    fn update_ema(previous: i128, price: i128, period: i64) -> i128 {
        // ema = previous + (price - previous) / period, integer division toward zero.
        let delta = price - previous;
        previous + delta / period as i128
    }

    fn best_price(cut: &MarketCut, side: Side) -> Option<Price> {
        match side {
            Side::Buy => cut.asks.first().map(|l| l.price),
            Side::Sell => cut.bids.first().map(|l| l.price),
        }
    }

    /// Use the same limit rounding at Worker evaluation and Service revalidation.
    pub fn offset_price(price: Price, offset_bps: i64, side: Side) -> Result<Price> {
        let distance = offset_bps.checked_abs().ok_or(EconError::Overflow("offset bps"))?;
        let delta = Cash::from(price).fee_ceil(crate::fixed::Bps::new(distance)?)?;
        let raw = match side {
            Side::Buy => price.raw() as i128 + delta.raw(),
            Side::Sell => price.raw() as i128 - delta.raw(),
        };
        if raw <= 0 {
            return Err(EconError::InvalidInput("offset price is not positive".into()));
        }
        let narrowed = i64::try_from(raw).map_err(|_| EconError::Overflow("offset price"))?;
        Ok(Price::from_raw(narrowed))
    }
}

impl StrategyEngine for NativeProgramEngine {
    fn install(&mut self, manifest: &StrategyManifest) -> Result<()> {
        manifest.verify()?;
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
        if self.manifest.is_none() {
            return Err(EconError::InvalidInput("engine not installed".into()));
        }
        let now = clock.now();
        if now.timeline_id != input.logical_time.timeline_id {
            return Err(EconError::ClockNamespace {
                expected: input.logical_time.timeline_id.as_str().to_string(),
                observed: now.timeline_id.as_str().to_string(),
            });
        }
        if !self.observe_cut(state, &input.cut)? {
            // Duplicate or replayed cut: deterministic no-op, no new actions.
            return Ok(DecisionDraft {
                state_before: Digest::ZERO,
                position_guard: None,
                actions: vec![Action::NoOrder],
                state_after: state.digest(),
            });
        }

        let actions = self.actions_for_observation(state, input)?;
        Ok(DecisionDraft {
            state_before: Digest::ZERO,
            position_guard: None,
            actions,
            state_after: state.digest(),
        })
    }

    fn on_decision_receipt(&mut self, state: &mut WorkerState, receipt: &DecisionReceipt) {
        state.accepted_cursor = receipt.accepted_cursor;
    }

    fn warmup(&mut self, state: &mut WorkerState, history: &[MarketCut]) -> Result<()> {
        for cut in history {
            if let Some(price) = cut.last_price {
                state.ema_fast =
                    Self::update_ema(state.ema_fast, price.raw() as i128, self.fast_period);
                state.ema_slow =
                    Self::update_ema(state.ema_slow, price.raw() as i128, self.slow_period);
                state.samples += 1;
                state.last_apply_sequence = cut.cut_ref.apply_sequence;
            }
        }
        Ok(())
    }
}

/// Floor a cash budget to the same fixed-point size used by a BUY_IOC rule.
pub fn scale_qty(budget: Cash, price: Price) -> Result<Cash> {
    // qty = budget / price with 1e-8 scaling: budget_raw * SCALE / price_raw
    if !price.is_positive() {
        return Err(EconError::InvalidInput("price must be positive".into()));
    }
    let raw = budget
        .raw()
        .checked_mul(crate::fixed::SCALE)
        .ok_or(EconError::Overflow("qty from budget"))?
        / price.raw() as i128;
    Ok(Cash(raw))
}

/// Deterministic feature computation shared by live and backtest modes.
pub fn compute_features(cut: &MarketCut, state: &WorkerState) -> std::collections::BTreeMap<String, i128> {
    let mut features = std::collections::BTreeMap::new();
    features.insert("ema_fast".into(), state.ema_fast);
    features.insert("ema_slow".into(), state.ema_slow);
    if let Some(bid)=cut.bids.first() { features.insert("best_bid".into(),i128::from(bid.price.raw())); }
    if let Some(ask)=cut.asks.first() { features.insert("best_ask".into(),i128::from(ask.price.raw())); }
    features
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::ExactCutRef;
    use crate::ids::{ChannelId, InstrumentId, LogicalRunId, ScopeId, VenueId};
    use crate::time::{TimelineId, VirtualClock};

    fn manifest() -> StrategyManifest {
        StrategyManifest::with_defaults("ema-cross").unwrap()
    }

    fn cut(seq: u64, price: &str) -> MarketCut {
        MarketCut {
            venue: VenueId::new("sim").unwrap(),
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            cut_ref: ExactCutRef {
                scope: ScopeId::new("sim-BTCUSDT").unwrap(),
                source_generation: 1,
                apply_sequence: seq,
                source_identity: format!("sim:{seq}"),
                schedule_digest: Digest::of(b"sched"),
                rules_version: "r1".into(),
                occurred_at_ns: Some(seq as i64),
                received_at_ns: seq as i64,
                available_at_ns: seq as i64,
                logical_time: LogicalTime::new(TimelineId::new("tl").unwrap(), seq as i64),
                original_deadline_ns: seq as i64 + 1000,
            },
            bids: vec![crate::event::Level {
                price: Price::parse(price).unwrap(),
                qty: Qty::parse("1").unwrap(),
            }],
            asks: vec![crate::event::Level {
                price: Price::parse(price).unwrap(),
                qty: Qty::parse("1").unwrap(),
            }],
            last_price: Some(Price::parse(price).unwrap()),
        }
    }

    fn input(seq: u64, price: &str) -> StrategyInput {
        StrategyInput {
            cut: cut(seq, price),
            trigger: TriggerKey {
                mode: crate::ids::Mode::Backtest,
                logical_run: LogicalRunId::new("run-1").unwrap(),
                scope: ScopeId::new("sim-BTCUSDT").unwrap(),
                schedule_digest: Digest::of(b"sched"),
                channel: ChannelId::new("trade").unwrap(),
                canonical_occurrence_key: format!("trade:{seq}"),
            },
            logical_time: LogicalTime::new(TimelineId::new("tl").unwrap(), seq as i64),
            features: std::collections::BTreeMap::new(),
            account: AccountView { economic: None,
                cash_free: Cash::parse("1000").unwrap().raw(),
                base_free: 0,
                position: 0,
                projected_position: None,
                economic_revision: 0,
            },
            events: Vec::new(),
        }
    }

    fn buy_program() -> Program {
        Program {
            rules: vec![Rule {
                id: "r1".into(),
                when: Expr::Always,
                action: RuleAction::BuyIoc {
                    cash_bps: 1000,
                    price_offset_bps: 0,
                },
            }],
        }
    }

    #[test]
    fn manifest_rejects_unknown_fields_and_bad_capabilities() {
        let mut json = manifest().to_json();
        if let Json::Object(ref mut map) = json {
            map.insert("surprise".into(), Json::int(1));
        }
        assert!(StrategyManifest::from_json(&json).is_err());

        let mut manifest = manifest();
        manifest.authorized_capabilities = vec!["PYTHON_CALLBACK".into()];
        assert!(manifest.verify().is_err());
        manifest.authorized_capabilities = vec!["SPOT_IOC".into()];
        manifest.verify().unwrap();
    }

    #[test]
    fn engine_is_deterministic_and_rejects_duplicate_cut() {
        let clock = VirtualClock::new(TimelineId::new("tl").unwrap(), 0);
        let mut engine = NativeProgramEngine::new(buy_program(), 3, 5).unwrap();
        engine
            .set_scope(
                VenueId::new("sim").unwrap(),
                InstrumentId::new("BTCUSDT").unwrap(),
            );
        engine.install(&manifest()).unwrap();
        let mut state = WorkerState::new("myrmeon-state/1");
        let first = engine.on_event(&mut state, &input(1, "100"), &clock).unwrap();
        assert_eq!(first.actions.len(), 1);
        assert!(first.actions[0].is_place_ioc());
        let digest_after_first = state.digest();
        let second = engine.on_event(&mut state, &input(1, "100"), &clock).unwrap();
        assert_eq!(second.actions, vec![Action::NoOrder]);
        assert_eq!(state.digest(), digest_after_first);
        // Same artifact and inputs yield the same state digest in a fresh engine.
        let mut engine2 = NativeProgramEngine::new(buy_program(), 3, 5).unwrap();
        engine2
            .set_scope(
                VenueId::new("sim").unwrap(),
                InstrumentId::new("BTCUSDT").unwrap(),
            );
        engine2.install(&manifest()).unwrap();
        let mut state2 = WorkerState::new("myrmeon-state/1");
        engine2.on_event(&mut state2, &input(1, "100"), &clock).unwrap();
        assert_eq!(state.digest(), state2.digest());
    }

    #[test]
    fn snapshot_restore_roundtrip() {
        let clock = VirtualClock::new(TimelineId::new("tl").unwrap(), 0);
        let mut engine = NativeProgramEngine::new(buy_program(), 3, 5).unwrap();
        engine
            .set_scope(
                VenueId::new("sim").unwrap(),
                InstrumentId::new("BTCUSDT").unwrap(),
            );
        engine.install(&manifest()).unwrap();
        let mut state = WorkerState::new("myrmeon-state/1");
        engine.on_event(&mut state, &input(1, "100"), &clock).unwrap();
        let bytes = engine.snapshot(&state);
        let restored = engine.restore(&bytes, 5).unwrap();
        assert_eq!(restored.ema_fast, state.ema_fast);
        assert_eq!(restored.accepted_cursor, 5);
    }

    #[test]
    fn program_requires_the_current_schema_when_explicitly_supplied() {
        let expected = buy_program();
        let encoded = expected.to_json();
        let implicit = Json::object().set("rules", encoded.get("rules").unwrap().clone());
        assert_eq!(Program::from_json(&encoded).unwrap().digest(), expected.digest());
        assert_eq!(Program::from_json(&implicit).unwrap().digest(), expected.digest());
        for schema in [Json::str("example-strategy-ir/1"), Json::Null, Json::int(1)] {
            assert!(Program::from_json(&encoded.clone().set("schema", schema)).is_err());
        }
    }

    #[test]
    fn program_verification_rejects_bad_bps() {
        let mut program = buy_program();
        program.rules[0].action = RuleAction::BuyIoc {
            cash_bps: 0,
            price_offset_bps: 0,
        };
        assert!(program.verify(&manifest()).is_err());
    }
}

#[cfg(feature = "interval")]
pub mod interval;
