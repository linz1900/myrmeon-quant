//! Shared manifest, program, data-binding and component-plan validation for research and trusted installation.


use crate::component::{CalculationPlan, ComponentLimits, ComponentRegistry};
use crate::error::EconError;
use crate::json::{digest_json, Json};
use crate::ids::{InstrumentId, Product, VenueId};
use crate::market::SourceBinding;
use crate::strategy::{
    builtins, validate_component_plan, ExecutionScope, Program, RuleAction, StrategyManifest,
    COMPONENT_ENGINE_COMPAT_VERSION, COMPONENT_MANIFEST_SCHEMA, COMPONENT_OPERATOR_SET_VERSION,
    COMPONENT_STATE_SCHEMA, IR_SCHEMA,
};
use crate::{CONTRACT_REVISION, PROFILE};

const VALIDATION_SCHEMA: &str = "myrmeon-mcp-validation/1";
const REQUEST_SCHEMA: &str = "myrmeon-manifest-validation-request/1";

const REQUEST_FIELDS: &[&str] = &[
    "schema",
    "manifest",
    "component_plan",
    "source_bindings",
    "program",
    "execution_scope",
];

const STAGES: &[&str] = &[
    "document",
    "manifest_parse",
    "component_plan_parse",
    "source_bindings_parse",
    "program_parse",
    "execution_scope_parse",
    "identity_cross_check",
    "manifest_verify",
    "program_verify",
    "component_plan_validate",
    "execution_scope_check",
    "determinism",
];

fn error_code(error: &EconError) -> &'static str {
    match error {
        EconError::Overflow(_) => "OVERFLOW",
        EconError::DivisionByZero(_) => "DIVISION_BY_ZERO",
        EconError::InvalidDecimal(_) => "INVALID_DECIMAL",
        EconError::InvalidJson(_) => "INVALID_JSON",
        EconError::InsufficientFunds { .. } => "INSUFFICIENT_FUNDS",
        EconError::InsufficientInventory { .. } => "INSUFFICIENT_INVENTORY",
        EconError::LimitExceeded { .. } => "LIMIT_EXCEEDED",
        EconError::DuplicateConflict { .. } => "DUPLICATE_CONFLICT",
        EconError::UnknownOrder { .. } => "UNKNOWN_ORDER",
        EconError::InvalidTransition { .. } => "INVALID_TRANSITION",
        EconError::DeadlineExceeded { .. } => "DEADLINE_EXCEEDED",
        EconError::StaleGeneration { .. } => "STALE_GENERATION",
        EconError::NotFound { .. } => "NOT_FOUND",
        EconError::InvalidInput(_) => "INVALID_INPUT",
        EconError::Unsupported(_) => "UNSUPPORTED",
        EconError::ClockNamespace { .. } => "CLOCK_NAMESPACE",
        EconError::ModeViolation { .. } => "MODE_VIOLATION",
        EconError::Conflict { .. } => "CONFLICT",
    }
}

#[derive(Debug, Clone)]
struct Entry {
    stage: &'static str,
    code: String,
    message: String,
}

impl Entry {
    fn new(stage: &'static str, code: &str, message: impl Into<String>) -> Entry {
        Entry {
            stage,
            code: code.to_string(),
            message: message.into(),
        }
    }

    fn from_error(stage: &'static str, error: &EconError) -> Entry {
        Entry::new(stage, error_code(error), error.to_string())
    }

    fn to_json(&self) -> Json {
        Json::object()
            .set("stage", Json::str(self.stage))
            .set("code", Json::str(self.code.clone()))
            .set("message", Json::str(self.message.clone()))
    }
}

#[derive(Debug, Clone, Default)]
struct CoreResult {
    status: Vec<(&'static str, &'static str)>,
    errors: Vec<Entry>,
    digests: Vec<(&'static str, String)>,
    counts: Vec<(&'static str, i64)>,
}

impl CoreResult {
    fn new() -> CoreResult {
        let mut result = CoreResult::default();
        for stage in STAGES {
            result.status.push((stage, "SKIPPED"));
        }
        result
    }

    fn set(&mut self, stage: &'static str, status: &'static str) {
        if let Some(slot) = self.status.iter_mut().find(|(name, _)| *name == stage) {
            slot.1 = status;
        } else {
            self.status.push((stage, status));
        }
    }

    fn fail(&mut self, entry: Entry) {
        self.set(entry.stage, "FAIL");
        self.errors.push(entry);
    }

    fn pass(&mut self, stage: &'static str) {
        self.set(stage, "PASS");
    }

    fn digest(&mut self, name: &'static str, value: impl Into<String>) {
        self.digests.push((name, value.into()));
    }

    fn count(&mut self, name: &'static str, value: i64) {
        self.counts.push((name, value));
    }

    fn to_json(&self) -> Json {
        Json::object()
            .set(
                "checks",
                Json::array(
                    STAGES
                        .iter()
                        .map(|stage| {
                            let status = self
                                .status
                                .iter()
                                .find(|(name, _)| name == stage)
                                .map(|(_, status)| *status)
                                .unwrap_or("SKIPPED");
                            Json::object()
                                .set("stage", Json::str(*stage))
                                .set("status", Json::str(status))
                        })
                        .collect(),
                ),
            )
            .set(
                "errors",
                Json::array(self.errors.iter().map(Entry::to_json).collect()),
            )
            .set(
                "digests",
                Json::object().set(
                    "values",
                    Json::array(
                        self.digests
                            .iter()
                            .map(|(key, value)| {
                                Json::object()
                                    .set("name", Json::str(*key))
                                    .set("sha256", Json::str(value.clone()))
                            })
                            .collect(),
                    ),
                ),
            )
            .set(
                "counts",
                Json::object().set(
                    "values",
                    Json::array(
                        self.counts
                            .iter()
                            .map(|(key, value)| {
                                Json::object()
                                    .set("name", Json::str(*key))
                                    .set("value", Json::int(*value))
                            })
                            .collect(),
                    ),
                ),
            )
    }
}

fn allowed_keys(value: &Json, allowed: &[&str], what: &str) -> Vec<Entry> {
    let mut errors = Vec::new();
    match value.as_object() {
        Some(object) => {
            for key in object.keys() {
                if !allowed.contains(&key.as_str()) {
                    errors.push(Entry::new(
                        "document",
                        "UNKNOWN_FIELD",
                        format!("{what} rejects unknown field {key}"),
                    ));
                }
            }
        }
        None => errors.push(Entry::new(
            "document",
            "INVALID_DOCUMENT",
            format!("{what} must be a JSON object"),
        )),
    }
    errors
}

fn digest_array_json(values: &[Json]) -> String {
    crate::sha256::hex(&digest_json(&Json::array(values.to_vec())))
}

fn registry_digest(registry: &ComponentRegistry) -> String {
    digest_array_json(
        &registry
            .descriptors()
            .iter()
            .map(|descriptor| {
                Json::object()
                    .set("component_id", Json::str(descriptor.component_id.clone()))
                    .set(
                        "semantic_version",
                        Json::str(descriptor.semantic_version.clone()),
                    )
                    .set(
                        "implementation_digest",
                        Json::str(descriptor.implementation_digest.hex()),
                    )
                    .set("descriptor_digest", Json::str(descriptor.digest().hex()))
            })
            .collect::<Vec<_>>(),
    )
}

fn parse_scope(value: &Json) -> Result<ExecutionScope, EconError> {
    let object = value
        .as_object()
        .ok_or_else(|| EconError::InvalidJson("execution_scope must be an object".into()))?;
    for key in object.keys() {
        if !["venue", "instrument", "product"].contains(&key.as_str()) {
            return Err(EconError::InvalidJson(format!(
                "execution_scope rejects unknown field {key}"
            )));
        }
    }
    Ok(ExecutionScope {
        venue: VenueId::new(value.str_field("venue")?)?,
        instrument: InstrumentId::new(value.str_field("instrument")?)?,
        product: Product::parse(value.str_field("product")?)?,
    })
}

/// The actual staged validation (no determinism stage; that is added by the caller that
/// runs this twice).
fn validate_core(doc: &Json) -> CoreResult {
    let mut result = CoreResult::new();

    let document_errors = allowed_keys(doc, REQUEST_FIELDS, "validation request");
    if !document_errors.is_empty() {
        for error in document_errors {
            result.fail(error);
        }
        return result;
    }
    if let Some(schema) = doc.get("schema") {
        match schema.as_str() {
            Some(REQUEST_SCHEMA) => {}
            _ => {
                result.fail(Entry::new(
                    "document",
                    "UNSUPPORTED_SCHEMA",
                    format!("request schema must be {REQUEST_SCHEMA}"),
                ));
                return result;
            }
        }
    }
    result.pass("document");

    let registry = match builtins::registry() {
        Ok(registry) => registry,
        Err(error) => {
            result.fail(Entry::from_error("document", &error));
            return result;
        }
    };
    result.digest("registry", registry_digest(&registry));

    // ---- manifest ---------------------------------------------------------------
    let Some(manifest_value) = doc.get("manifest") else {
        result.fail(Entry::new(
            "manifest_parse",
            "MISSING_FIELD",
            "request must contain a manifest object",
        ));
        return result;
    };
    let manifest = match StrategyManifest::from_json(manifest_value) {
        Ok(manifest) => {
            result.pass("manifest_parse");
            manifest
        }
        Err(error) => {
            result.fail(Entry::from_error("manifest_parse", &error));
            return result;
        }
    };
    result.digest("manifest", manifest.digest().hex());
    result.count(
        "manifest_source_bindings",
        manifest.source_bindings.len() as i64,
    );

    // ---- component plan ---------------------------------------------------------
    let plan_value = doc
        .get("component_plan")
        .cloned()
        .or_else(|| manifest.calculation_plan.as_ref().map(CalculationPlan::to_json));
    let Some(plan_value) = plan_value else {
        result.fail(Entry::new(
            "component_plan_parse",
            "MISSING_FIELD",
            "request has no component_plan and the manifest declares none",
        ));
        return result;
    };
    let plan = match CalculationPlan::from_json(&plan_value) {
        Ok(plan) => {
            result.pass("component_plan_parse");
            plan
        }
        Err(error) => {
            result.fail(Entry::from_error("component_plan_parse", &error));
            return result;
        }
    };
    result.digest("component_plan", plan.digest().hex());
    result.count("plan_instances", plan.instances.len() as i64);

    // ---- source bindings --------------------------------------------------------
    let (bindings, supplied_bindings) = match doc.get("source_bindings") {
        None | Some(Json::Null) => (manifest.source_bindings.clone(), false),
        Some(Json::Array(items)) => {
            let mut parsed = Vec::with_capacity(items.len());
            let mut failure = None;
            for item in items {
                match SourceBinding::from_json(item) {
                    Ok(binding) => parsed.push(binding),
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                }
            }
            match failure {
                Some(error) => {
                    result.fail(Entry::from_error("source_bindings_parse", &error));
                    return result;
                }
                None => (parsed, true),
            }
        }
        Some(_) => {
            result.fail(Entry::new(
                "source_bindings_parse",
                "INVALID_JSON",
                "source_bindings must be an array",
            ));
            return result;
        }
    };
    if let Err(error) = bindings.iter().try_for_each(SourceBinding::validate) {
        result.fail(Entry::from_error("source_bindings_parse", &error));
        return result;
    }
    result.pass("source_bindings_parse");
    let bindings_json: Vec<Json> = bindings.iter().map(SourceBinding::to_json).collect();
    result.digest("source_bindings", digest_array_json(&bindings_json));
    result.count("source_bindings", bindings.len() as i64);

    // ---- rule program -----------------------------------------------------------
    let program = match doc.get("program") {
        None | Some(Json::Null) => Program::default(),
        Some(value) => match Program::from_json(value) {
            Ok(program) => program,
            Err(error) => {
                result.fail(Entry::from_error("program_parse", &error));
                return result;
            }
        },
    };
    result.pass("program_parse");
    result.digest("program", program.digest().hex());
    result.count("program_rules", program.rules.len() as i64);

    // ---- execution scope --------------------------------------------------------
    let scope = match doc.get("execution_scope") {
        None | Some(Json::Null) => None,
        Some(value) => match parse_scope(value) {
            Ok(scope) => Some(scope),
            Err(error) => {
                result.fail(Entry::from_error("execution_scope_parse", &error));
                return result;
            }
        },
    };
    result.pass("execution_scope_parse");
    if let Some(scope) = scope.as_ref() {
        result.digest(
            "execution_scope",
            crate::sha256::hex(&digest_json(
                &Json::object()
                    .set("venue", Json::str(scope.venue.as_str()))
                    .set("instrument", Json::str(scope.instrument.as_str()))
                    .set("product", Json::str(scope.product.as_str())),
            )),
        );
    }

    // ---- identity cross checks --------------------------------------------------
    let mut cross_ok = true;
    if supplied_bindings && bindings != manifest.source_bindings {
        cross_ok = false;
        result.fail(Entry::new(
            "identity_cross_check",
            "SOURCE_BINDINGS_MISMATCH",
            "supplied source_bindings differ from the manifest source_bindings",
        ));
    }
    if let Some(declared) = manifest.calculation_plan.as_ref() {
        if declared != &plan {
            cross_ok = false;
            result.fail(Entry::new(
                "identity_cross_check",
                "PLAN_MISMATCH",
                "supplied component_plan differs from the manifest calculation_plan",
            ));
        }
    }
    let plan_digest = plan.digest();
    if manifest.artifact_digest != plan_digest {
        cross_ok = false;
        result.fail(Entry::new(
            "identity_cross_check",
            "ARTIFACT_DIGEST_MISMATCH",
            format!(
                "manifest artifact_digest {} does not equal component plan digest {}",
                manifest.artifact_digest.hex(),
                plan_digest.hex()
            ),
        ));
    }
    let mut max_warmup = 0u64;
    for instance in &plan.instances {
        if let Some(descriptor) = registry.describe(&instance.component_id, &instance.semantic_version)
        {
            max_warmup = max_warmup.max(descriptor.warmup_samples);
        }
        let dependency = format!(
            "component:{}@{}",
            instance.component_id, instance.semantic_version
        );
        if !manifest.declared_dependencies.contains(&dependency) {
            cross_ok = false;
            result.fail(Entry::new(
                "identity_cross_check",
                "DECLARED_DEPENDENCY_MISSING",
                format!(
                    "manifest declared_dependencies is missing {dependency} for instance {}",
                    instance.instance_id
                ),
            ));
        }
    }
    if manifest.warmup_requirements < max_warmup {
        cross_ok = false;
        result.fail(Entry::new(
            "identity_cross_check",
            "WARMUP_UNDERDECLARED",
            format!(
                "manifest warmup_requirements {} is below the required {}",
                manifest.warmup_requirements, max_warmup
            ),
        ));
    }
    if cross_ok {
        result.pass("identity_cross_check");
    }

    // ---- manifest verify --------------------------------------------------------
    match manifest.verify() {
        Ok(()) => result.pass("manifest_verify"),
        Err(error) => result.fail(Entry::from_error("manifest_verify", &error)),
    }

    // ---- program verify ---------------------------------------------------------
    match program.verify(&manifest) {
        Ok(()) if program.requires_external_strategy() && manifest.mode_compat != ["BACKTEST"]
            && !(manifest.mode_compat == ["BACKTEST","PAPER"] && manifest.order_deadline_ns.is_some()
                && manifest.native_program_digest.is_none())
            && !(manifest.native_program_digest == Some(program.digest()) && manifest.order_deadline_ns.is_some()
                && manifest.mode_compat == ["LIVE_CONTROLLED", "LIVE"]) => {
            result.fail(Entry::from_error("program_verify", &EconError::Unsupported(
                "External callbacks require Replay, deadline-bound Paper or pinned execution",
            )))
        }
        Ok(()) => result.pass("program_verify"),
        Err(error) => result.fail(Entry::from_error("program_verify", &error)),
    }

    // ---- component plan validation (real install path) --------------------------
    match validate_component_plan(&manifest, &plan, &registry, ComponentLimits::for_plan(&plan), &program, scope.as_ref()) {
        Ok(()) => result.pass("component_plan_validate"),
        Err(error) => result.fail(Entry::from_error("component_plan_validate", &error)),
    }

    // ---- execution scope check --------------------------------------------------
    let has_trade_action = program
        .rules
        .iter()
        .any(|rule| !matches!(rule.action, RuleAction::NoOrder | RuleAction::SetState { .. } | RuleAction::Custom(_)));
    match scope.as_ref() {
        None => {
            if has_trade_action {
                result.fail(Entry::new(
                    "execution_scope_check",
                    "EXECUTION_SCOPE_REQUIRED",
                    "program has trade actions but no execution_scope was declared",
                ));
            } else {
                result.pass("execution_scope_check");
            }
        }
        Some(scope) => {
            if !manifest.product_compat.contains(&scope.product) {
                result.fail(Entry::new(
                    "execution_scope_check",
                    "EXECUTION_PRODUCT_UNAUTHORIZED",
                    format!(
                        "execution product {} is not declared in manifest product_compat",
                        scope.product.as_str()
                    ),
                ));
            } else {
                result.pass("execution_scope_check");
            }
        }
    }

    result
}

fn validate_document(doc: &Json) -> CoreResult {
    let mut first = validate_core(doc);
    let second = validate_core(doc);
    if first.to_json().canonical_string() == second.to_json().canonical_string() {
        first.pass("determinism");
    } else {
        first.fail(Entry::new(
            "determinism",
            "DETERMINISM_MISMATCH",
            "two independent validations of the same document differ",
        ));
    }
    first
}

fn validator_entry() -> Json {
    Json::object()
        .set(
            "name",
            Json::str("myrmeon-core/examples/validate_strategy_manifest"),
        )
        .set("crate_version", Json::str(env!("CARGO_PKG_VERSION")))
        .set("profile", Json::str(PROFILE))
        .set("contract_revision", Json::str(CONTRACT_REVISION))
        .set("manifest_schema", Json::str(COMPONENT_MANIFEST_SCHEMA))
        .set("ir_schema", Json::str(IR_SCHEMA))
        .set(
            "engine_compat_version",
            Json::str(COMPONENT_ENGINE_COMPAT_VERSION),
        )
        .set(
            "operator_set_version",
            Json::str(COMPONENT_OPERATOR_SET_VERSION),
        )
        .set("component_state_schema", Json::str(COMPONENT_STATE_SCHEMA))
        .set("numeric_context", Json::str("exact-fixed-1e-8"))
        .set(
            "component_versions",
            Json::array(
                builtins::component_versions()
                    .into_iter()
                    .map(|(id, version)| {
                        Json::object()
                            .set("component_id", Json::str(id))
                            .set("semantic_version", Json::str(version))
                    })
                    .collect(),
            ),
        )
}

pub fn validate(doc: &Json) -> Json {
    let result = validate_document(doc);
    let ok = result.errors.is_empty();
    let core = result.to_json();
    let digest_input = Json::object()
        .set("checks", core.get("checks").cloned().unwrap_or(Json::Null))
        .set("errors", core.get("errors").cloned().unwrap_or(Json::Null))
        .set("digests", core.get("digests").cloned().unwrap_or(Json::Null))
        .set("counts", core.get("counts").cloned().unwrap_or(Json::Null));
    let validation_digest = crate::sha256::hex(&digest_json(&digest_input));
    let deterministic_ok = result
        .status
        .iter()
        .find(|(stage, _)| *stage == "determinism")
        .map(|(_, status)| *status == "PASS")
        .unwrap_or(false);
    Json::object()
        .set("schema", Json::str(VALIDATION_SCHEMA))
        .set("request_schema", Json::str(REQUEST_SCHEMA))
        .set("validator", validator_entry())
        .set("ok", Json::Bool(ok))
        .set("deterministic", Json::Bool(deterministic_ok))
        .set("validation_digest", Json::str(validation_digest))
        .set("checks", core.get("checks").cloned().unwrap_or(Json::Null))
        .set("errors", core.get("errors").cloned().unwrap_or(Json::Null))
        .set("digests", core.get("digests").cloned().unwrap_or(Json::Null))
        .set("counts", core.get("counts").cloned().unwrap_or(Json::Null))
}

