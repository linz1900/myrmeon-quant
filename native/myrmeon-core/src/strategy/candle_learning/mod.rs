//! Per-strategy supervised learning over normalized, visible market facts.
mod config;
mod graph;
mod lag;

pub(super) use lag::Factory as LagFactory;

use super::builtins::{field_unit, field_value, KNOWN_FIELDS};
use crate::component::{
    CalculationComponent, ComponentDescriptor, ComponentFactory, ComponentInput, ComponentInstance,
    ComponentUnit, ComponentValue, FrozenJson, InputPortSpec, InputSource, ManagedAdoptionProtocol, ManagedLearning, SourceVersion, ValueState,
};
use crate::error::{EconError, Result};
use crate::fixed::SCALE;
use crate::ids::Digest;
use crate::json::Json;
use crate::market::{ChannelKind, NormalizedMarketEvent, QualityStatus, SourceBinding};
use config::{Config, Horizon, Label, Training};
use graph::{Fit, Inference, ModelState, Projection, Rng, Row};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Instant;

const SCHEMA: &str = "myrmeon-candle-learning-state/2";
const LEGACY_SCHEMA: &str = "myrmeon-candle-learning-state/1";
// Async background-trainer semantic version (`online.candle@2`). The version 2
// component retains the exact version 1 math and synchronous checkpoints, but
// adds an explicit version 3 state document: one immutable prepared candidate,
// a frozen bounded sample batch with unique row identities, and the ordered
// adoption/confirmation record consumed by the Worker economic gate.
const ASYNC_SCHEMA: &str = "myrmeon-candle-learning-state/3";
const ASYNC_COMPONENT: &str = "online.candle@2";
const ASYNC_IMPLEMENTATION: &str =
    "myrmeon-core/strategy/candle_learning/v2/async-online/candle-0.11.1/background-trainer/2";
/// Bounded retries for one frozen background batch. A failed fit never consumes
/// the batch, so retries repeat the exact frozen identity and RNG.
const MAX_FIT_ATTEMPTS: u64 = 3;
const MAX_FEATURES: usize = 8;
const SEEN: usize = 128;
const CHANNELS: &[ChannelKind] = &[
    ChannelKind::BookSnapshot,
    ChannelKind::BookDelta,
    ChannelKind::Trade,
    ChannelKind::IndividualTrade,
    ChannelKind::Observation,
    ChannelKind::PerpMark,
    ChannelKind::PerpIndex,
    ChannelKind::PerpFunding,
    ChannelKind::PerpOpenInterest,
];
const UNITS: &[ComponentUnit] = &[
    ComponentUnit::Price,
    ComponentUnit::Quantity,
    ComponentUnit::Ratio,
    ComponentUnit::Rate,
    ComponentUnit::Cash,
    ComponentUnit::Count,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Backend {
    Cpu,
    Cuda,
}

impl Backend {
    fn name(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Cuda => "cuda:0",
        }
    }
}

fn model_error(detail: impl Into<String>) -> EconError {
    EconError::InvalidInput(format!("online.candle: {}", detail.into()))
}

pub(super) struct Factory;

fn descriptor() -> ComponentDescriptor {
    let input = |name: &str, required| InputPortSpec {
        name: name.into(),
        accepted_units: UNITS.to_vec(),
        accepted_channels: CHANNELS.to_vec(),
        required,
    };
    let mut ports = vec![input("sample", true), input("label", true)];
    ports.extend((1..=MAX_FEATURES).map(|i| input(&format!("f{i}"), i == 1)));
    let mut backends = vec![Json::str("cpu")];
    if cfg!(feature = "candle-cuda") {
        backends.push(Json::str("cuda"));
    }
    let options = Json::object()
        .set("backend", Json::array(backends))
        .set("deterministic_worker_recovery", Json::str("Explicit Paper Worker opt-in. CPU window fits publish at a fixed input boundary."))
        .set("training", choices(&["online", "window"]))
        .set(
            "activation",
            choices(&["linear", "relu", "tanh", "sigmoid"]),
        )
        .set("loss", choices(&["mse", "huber", "bce"]))
        .set("optimizer", choices(&["sgd", "adamw"]))
        .set(
            "label",
            choices(&["value", "difference", "return", "direction"]),
        )
        .set(
            "initialization",
            choices(&["zero", "xavier_uniform", "he_uniform"]),
        );
    ComponentDescriptor {
        component_id: "online.candle".into(),
        semantic_version: "1".into(),
        implementation_digest: Digest::of(b"myrmeon-core/strategy/candle_learning/v1/candle-0.11.1/bound-label-unit/deferred-rff/decimal-domain/2"),
        parameters_schema: Json::object()
            .set("description", Json::str(
                "Candle F32 supervised model. Bind sample and label to visible raw numeric fields                  and f1 through f8 to raw fields or upstream outputs. The prediction uses a                  completed model and rounds to fixed-point at the rule boundary."
            ))
            .set("options", options)
            .set("output_unit_by_label", Json::object()
                .set("value", Json::str("LABEL_FIELD_UNIT")).set("difference", Json::str("LABEL_FIELD_UNIT"))
                .set("return", Json::str("RATIO")).set("direction", Json::str("RATIO")))
            .set("resource_bounds", Json::str("INSTANCE_DEPENDENT: state and work are estimated from the declared model and training parameters before installation"))
            .set("parameters", choices(&[
                "backend", "layers", "output", "loss", "huber_delta", "optimizer", "momentum",
                "beta1", "beta2", "epsilon", "weight_decay", "learning_rate", "learning_rate_decay",
                "l1", "l2", "initialization", "seed", "rff_features", "rff_gamma", "standardize",
                "label", "horizon_events", "horizon_ns", "max_source_age_ns", "training",
                "batch_size", "min_samples", "train_every_samples", "train_every_events",
                "train_every_ns", "window_size", "pending_limit", "epochs", "forgetting", "deterministic_worker_recovery",
            ]))
            .set("cuda_device", Json::str("0, when compiled and available")),
        input_ports: ports,
        output_unit: ComponentUnit::InstanceDependent,
        output_precision_digits: 8,
        update_channels: CHANNELS.to_vec(),
        warmup_samples: 0, // Readiness depends on actual visible labels and model publication.
        state_schema_version: SCHEMA.into(),
        restore_policy: "EXACT".into(),
        // Registry-wide representable limits. create() substitutes the instance estimates.
        max_state_bytes: i64::MAX as u64,
        max_work_per_event: i64::MAX as u64,
    }
}

fn choices(names: &[&str]) -> Json {
    Json::array(names.iter().map(|name| Json::str(*name)).collect())
}

/// Component descriptor for the async background-trainer semantic version.
///
/// Version 2 is a distinct component identity (registry key
/// `("online.candle", "2")`): it keeps version 1's parameter surface and math,
/// but its restore policy accepts only `myrmeon-candle-learning-state/3` and never
/// migrates legacy `/1` or `/2` checkpoints in place.
fn descriptor_async() -> ComponentDescriptor {
    let mut descriptor = descriptor();
    descriptor.semantic_version = "2".into();
    descriptor.implementation_digest = Digest::of(ASYNC_IMPLEMENTATION.as_bytes());
    descriptor.state_schema_version = ASYNC_SCHEMA.into();
    descriptor.restore_policy = "EXACT: myrmeon-candle-learning-state/3 only; /1 and /2 are rejected (never migrated in place)".into();
    descriptor.parameters_schema = descriptor
        .parameters_schema
        .set("semantic_version", Json::str("2"))
        .set(
            "async_training",
            Json::str(
                "Background fit/optimizer/parameter-export/inference-prepare/digest on the existing trainer thread. One in-flight job and one bounded frozen candidate batch per component; visible-model inference and every other component stay on the strategy thread. Samples are consumed only when the prepared candidate is adopted after the committed payload generation is observed.",
            ),
        )
        .set(
            "restore_policy",
            Json::str("EXACT version 3 state; legacy /1 and /2 checkpoints remain pinned to online.candle@1"),
        );
    descriptor
}

struct RawPort {
    alias: String,
    field: String,
}

impl RawPort {
    fn extract(&self, event: &NormalizedMarketEvent) -> Option<i128> {
        if self.alias == event.binding.alias {
            field_value(event, &self.field)
        } else {
            None
        }
    }
}

impl ComponentFactory for Factory {
    fn supports_live(&self) -> bool {
        false
    }

    fn descriptor(&self) -> ComponentDescriptor {
        descriptor()
    }

    fn create(&self, instance: &ComponentInstance) -> Result<Box<dyn CalculationComponent>> {
        Ok(Box::new(Learner::instantiate(instance, false)?))
    }
}

/// Async background-trainer semantic version (`online.candle@2`).
///
/// This is a distinct component identity, not a performance patch of the
/// synchronous version 1 math: fit, optimizer step, parameter export, inference
/// preparation and digest run on the existing `myrmeon-candle-fit` trainer thread,
/// while the visible model, all other components and the Worker decision path
/// keep running on the strategy thread.
pub(super) struct AsyncFactory;

impl ComponentFactory for AsyncFactory {
    fn supports_live(&self) -> bool {
        false
    }

    fn descriptor(&self) -> ComponentDescriptor {
        descriptor_async()
    }

    fn create(&self, instance: &ComponentInstance) -> Result<Box<dyn CalculationComponent>> {
        Ok(Box::new(Learner::instantiate(instance, true)?))
    }
}

#[cfg(test)]
impl AsyncFactory {
    /// Build the version 2 component with a per-instance deterministic fit fault
    /// control (unit tests only; compiled out of production builds).
    pub(super) fn create_with_hook(
        &self,
        instance: &ComponentInstance,
        control: std::sync::Arc<config::TestFitControl>,
    ) -> Result<Box<dyn CalculationComponent>> {
        let mut learner = Learner::instantiate(instance, true)?;
        learner.config.test_fit = Some(control);
        Ok(Box::new(learner))
    }
}

impl Learner {
    fn instantiate(instance: &ComponentInstance, async_impl: bool) -> Result<Learner> {
        let mut ports = BTreeMap::new();
        for binding in &instance.inputs {
            if ports
                .insert(binding.port.as_str(), &binding.source)
                .is_some()
            {
                return Err(model_error("duplicate input port"));
            }
        }
        let mut raw = |name| match ports.remove(name) {
            Some(InputSource::SourceField { alias, field })
                if KNOWN_FIELDS.contains(&field.as_str()) =>
            {
                Ok(RawPort {
                    alias: alias.clone(),
                    field: field.clone(),
                })
            }
            _ => Err(model_error(format!(
                "{name} requires a declared raw numeric field"
            ))),
        };
        let sample = raw("sample")?;
        let label = raw("label")?;
        let features: Vec<_> = (1..=MAX_FEATURES)
            .map_while(|i| ports.remove(format!("f{i}").as_str()).cloned())
            .collect();
        if !ports.is_empty() {
            return Err(model_error(
                "feature ports must be contiguous starting at f1",
            ));
        }
        let config = Config::parse(&instance.parameters, features.len())?;
        if async_impl && config.training == Training::Online && config.backend != Backend::Cpu {
            return Err(model_error(
                "ASYNC_ADOPTION_CPU_ONLY: online.candle@2 background Online training is CPU-only in this release",
            ));
        }
        let (max_state_bytes, max_work_per_event) = if async_impl {
            config.bounds_async()?
        } else {
            config.bounds()?
        };
        let mut descriptor = if async_impl {
            descriptor_async()
        } else {
            descriptor()
        };
        descriptor.output_unit = match config.label {
            Label::Value | Label::Difference => field_unit(&label.field)
                .ok_or_else(|| model_error("label field has no declared unit"))?,
            Label::Return | Label::Direction => ComponentUnit::Ratio,
        };
        descriptor.max_state_bytes = max_state_bytes;
        descriptor.max_work_per_event = max_work_per_event;
        let state = Stored {
            observations: vec![None; config.features],
            rng: config.seed,
            needs_new_model: true,
            ..Stored::default()
        };
        let legacy_deterministic_window = !async_impl
            && config.training == Training::Window
            && instance.parameters.get("deterministic_worker_recovery").and_then(Json::as_bool) == Some(true);
        Ok(Learner {
            config,
            descriptor,
            identity: Digest::of_json(&instance.to_json()),
            id: instance.instance_id.clone(),
            sample,
            label,
            features,
            source_ages: BTreeMap::new(),
            clocked_inputs: BTreeSet::new(),
            legacy_delta_inputs: true,
            state,
            output: None,
            chain: Digest::ZERO,
            inference: None,
            thread: None,
            deterministic: false,
            legacy_deterministic_window,
            managed_protocol: ManagedAdoptionProtocol::Legacy,
            metrics: Metrics::default(),
            async_impl,
            async_state: AsyncState::default(),
            candidate_prepared: None,
            candidate_checkpoint_requested: false,
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Cursor {
    generation: u64,
    sequence: u64,
    at_ns: i64,
}

#[derive(Clone, Serialize, Deserialize)]
struct Dependency {
    alias: String,
    cursor: Cursor,
}

impl Dependency {
    fn current(event: &NormalizedMarketEvent) -> Self {
        Self {
            alias: event.binding.alias.clone(),
            cursor: Cursor {
                generation: event.source_generation,
                sequence: event.source_sequence,
                at_ns: event.available_at_ns,
            },
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Observation {
    value: f32,
    dependencies: Vec<Dependency>,
}

#[derive(Clone, Serialize, Deserialize)]
struct LabelObservation {
    raw: i128,
    dependency: Dependency,
}

#[derive(Clone, Serialize, Deserialize)]
struct Pending {
    values: Vec<f32>,
    label_base: i128,
    label_event: u64,
    at_ns: i64,
    due_ns: i64,
}

#[derive(Clone, Serialize, Deserialize)]
struct Job {
    rows: Vec<Row>,
    rng: u64,
    epoch: u64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Stored {
    clock: Option<String>,
    at_ns: Option<i64>,
    cursors: BTreeMap<String, Cursor>,
    seen: VecDeque<String>,
    observations: Vec<Option<Observation>>,
    label: Option<LabelObservation>,
    label_events: u64,
    pending: VecDeque<Pending>,
    rows: VecDeque<Row>,
    projection: Arc<Projection>,
    rng: u64,
    epoch: u64,
    blocked: bool,
    needs_new_model: bool,
    job: Option<Arc<Job>>,
    model: Option<Arc<ModelState>>,
    model_digest: String,
    version: u64,
    events: u64,
    samples: u64,
    labels: u64,
    trained_labels: u64,
    trigger_event: u64,
    trigger_label: u64,
    trigger_ns: Option<i64>,
    dropped_pending: u64,
    dropped_rows: u64,
    quality_resets: u64,
    numeric_errors: u64,
    last_error: Option<String>,
    label_delay_min_ns: Option<i64>,
    label_delay_max_ns: Option<i64>,
}

impl Stored {
    fn training_base_digest(&self) -> &str {
        if self.needs_new_model || self.model.is_none() {
            ""
        } else {
            &self.model_digest
        }
    }
}

#[derive(Default)]
struct Metrics {
    fit_count: u64,
    fit_total_ns: u64,
    fit_max_ns: u64,
    inference_count: u64,
    inference_total_ns: u64,
    inference_max_ns: u64,
    layer_changed: Vec<bool>,
    loss: Option<f32>,
}

// The background trainer returns a fully prepared immutable version.
// Inference is Send already because Learner implements CalculationComponent: Send.
struct PreparedModel {
    model: Arc<ModelState>,
    rng: u64,
    loss: f32,
    layer_changed: Vec<bool>,
    inference: Inference,
    digest: String,
}

/// One immutable frozen training batch, identified by its exact bounded sample
/// identities (strictly increasing `Row.index` values), batch digest and RNG.
/// It is never mutated or re-frozen; a failed fit retries this exact payload.
#[derive(Clone, Serialize, Deserialize)]
struct AsyncJob {
    base_version: u64,
    base_model_digest: String,
    rng: u64,
    epoch: u64,
    batch: Arc<Vec<Row>>,
    batch_digest: String,
    samples: u64,
    attempts: u64,
}

impl AsyncJob {
    // Reuse the same binding when a gap changes the checkpoint, at relaunch
    // and on restore. An empty base digest alone does not identify an epoch.
    fn matches_origin(&self, state: &Stored) -> bool {
        self.epoch == state.epoch
            && self.base_version == state.version
            && self.base_model_digest == state.training_base_digest()
            && self.rng == state.rng
    }
}

/// Bounded identity retained after the last permitted fit attempt fails.
#[derive(Clone, Serialize, Deserialize)]
struct ExhaustedBatch {
    base_version: u64,
    base_model_digest: String,
    epoch: u64,
    first_index: u64,
    last_index: u64,
    samples: u64,
    batch_digest: String,
}

impl ExhaustedBatch {
    fn matches_prefix(&self, rows: &VecDeque<Row>, size: usize) -> bool {
        // Rows are immutable and enter the queue in increasing index order.
        // Appending or evicting rows cannot change the interior of this range.
        size > 0
            && self.samples == size as u64
            && rows
                .front()
                .is_some_and(|row| row.index == self.first_index)
            && rows
                .get(size - 1)
                .is_some_and(|row| row.index == self.last_index)
    }
}

/// The persistent candidate identity and trained parameters. Prepared inference
/// tensors stay process-local; a restored candidate is never adopted.
#[derive(Clone, Serialize, Deserialize)]
struct CandidateIdentity {
    candidate_id: String,
    base_version: u64,
    base_model_digest: String,
    model_digest: String,
    rng: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prepared_rng: Option<u64>,
    epoch: u64,
    consumed_through: u64,
    samples: u64,
    batch: Arc<Vec<Row>>,
    batch_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model_state: Option<Arc<ModelState>>,
}

#[derive(Clone, Serialize, Deserialize)]
struct AdoptionScope {
    scope: String,
    manifest_digest: String,
}

/// Irrevocable adoption record. `A` (adoption boundary) is assigned by the
/// Worker when it seals the fact; `D` (durable confirmation input cursor) is
/// recorded when the numbered verified confirmation is applied.
#[derive(Clone, Serialize, Deserialize)]
struct AdoptionRecord {
    version: u64,
    base_version: u64,
    base_model_digest: String,
    model_digest: String,
    candidate_id: String,
    batch_digest: String,
    samples_consumed: u64,
    consumed_through: u64,
    continuity_epoch: u64,
    rng: u64,
    optimizer_step: u64,
    core_boundary: u64,
    taken: bool,
    confirmed: bool,
    adoption_id: Option<String>,
    adoption_cursor: Option<u64>,
    confirmed_input_cursor: Option<u64>,
    confirmed_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    payload_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope: Option<AdoptionScope>,
}

impl AdoptionRecord {
    fn to_json(&self) -> Json {
        let record = Json::object()
            .set("version", u64_json(self.version))
            .set("base_version", u64_json(self.base_version))
            .set("base_model_digest", Json::str(self.base_model_digest.clone()))
            .set("model_digest", Json::str(self.model_digest.clone()))
            .set("candidate_id", Json::str(self.candidate_id.clone()))
            .set("batch_digest", Json::str(self.batch_digest.clone()))
            .set("samples_consumed", u64_json(self.samples_consumed))
            .set("consumed_through", u64_json(self.consumed_through))
            .set("continuity_epoch", u64_json(self.continuity_epoch))
            .set("rng", if self.payload_generation.is_some() {
                Json::str(self.rng.to_string())
            } else {
                u64_json(self.rng)
            })
            .set("optimizer_step", u64_json(self.optimizer_step))
            .set("core_boundary", u64_json(self.core_boundary))
            .set("confirmed", Json::Bool(self.confirmed))
            .set(
                "adoption_id",
                self.adoption_id.as_ref().map_or(Json::Null, |id| Json::str(id.clone())),
            )
            .set(
                "adoption_cursor",
                self.adoption_cursor.map_or(Json::Null, u64_json),
            )
            .set(
                "confirmed_input_cursor",
                self.confirmed_input_cursor.map_or(Json::Null, u64_json),
            )
            .set(
                "confirmed_generation",
                self.confirmed_generation.map_or(Json::Null, u64_json),
            );
        if let Some(generation) = self.payload_generation {
            record.set("payload_generation", u64_json(generation))
        } else {
            record
        }
    }
}

/// Async background-trainer state for `online.candle@2`. Serialized only inside
/// the version 3 schema, so version 1 `/2` checkpoint bytes stay byte-identical.
#[derive(Clone, Default, Serialize, Deserialize)]
struct AsyncState {
    boundary: u64,
    consumed_through: u64,
    job: Option<Arc<AsyncJob>>,
    candidate: Option<CandidateIdentity>,
    candidate_durable_generation: Option<u64>,
    candidate_attempts: u64,
    fit_failures: u64,
    late_results: u64,
    candidate_discards: u64,
    stale_confirmations: u64,
    adoptions: u64,
    adoption: Option<AdoptionRecord>,
    training_failed: Option<String>,
    last_fit_failure: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exhausted_batch: Option<ExhaustedBatch>,
}

struct Learner {
    config: Config,
    descriptor: ComponentDescriptor,
    identity: Digest,
    id: String,
    sample: RawPort,
    label: RawPort,
    features: Vec<InputSource>,
    source_ages: BTreeMap<String, i64>,
    clocked_inputs: BTreeSet<String>,
    legacy_delta_inputs: bool,
    state: Stored,
    output: Option<ComponentValue>,
    chain: Digest,
    inference: Option<Inference>,
    thread: Option<JoinHandle<(Result<PreparedModel>, u64)>>,
    deterministic: bool,
    legacy_deterministic_window: bool,
    managed_protocol: ManagedAdoptionProtocol,
    metrics: Metrics,
    // Version 2 (async background trainer) only. Version 1 never observes these.
    async_impl: bool,
    async_state: AsyncState,
    candidate_prepared: Option<PreparedModel>,
    candidate_checkpoint_requested: bool,
}

fn decimal_feature(raw: i128) -> f32 {
    (raw as f64 / SCALE as f64) as f32
}

fn elapsed(start: Instant) -> u64 {
    start.elapsed().as_nanos().min(i64::MAX as u128) as u64
}

fn u64_json(value: u64) -> Json {
    Json::int(value.min(i64::MAX as u64) as i64)
}

/// Canonical digest of an ordered frozen batch. Row identity is the exact
/// strictly-increasing `Row.index`, and feature/target values enter as their
/// exact F32 bit patterns so reordering, duplication or any numeric change is
/// a distinct batch identity.
fn batch_digest<'a>(rows: impl IntoIterator<Item = &'a Row>) -> String {
    Digest::of_json(&Json::array(
        rows.into_iter()
            .map(|row| {
                Json::object()
                    .set("index", u64_json(row.index))
                    .set(
                        "x",
                        Json::array(
                            row.x
                                .iter()
                                .map(|value| u64_json(u64::from(value.to_bits())))
                                .collect(),
                        ),
                    )
                    .set("y", u64_json(u64::from(row.y.to_bits())))
            })
            .collect(),
    ))
    .hex()
}

impl Learner {
    fn digest_model(model: &ModelState) -> String {
        Digest::of(&serde_json::to_vec(model).expect("validated parameter serialization")).hex()
    }

    fn commit(&mut self, input: Digest) {
        let mut document = Json::object()
            .set("previous", Json::str(self.chain.hex()))
            .set("input", Json::str(input.hex()))
            .set("epoch", Json::str(self.state.epoch.to_string()))
            .set("model", Json::str(&self.state.model_digest))
            .set("version", Json::str(self.state.version.to_string()))
            .set("labels", Json::str(self.state.labels.to_string()))
            .set(
                "prediction",
                self.output
                    .as_ref()
                    .map_or(Json::Null, ComponentValue::to_json),
            );
        if self.managed_protocol != ManagedAdoptionProtocol::OrderedV3 {
            document = document.set("trains_through_label", Json::str(self.state.trigger_label.to_string()));
        }
        if self.async_impl {
            // Version 1 event-chain bytes stay exact: these fields exist only for
            // the async semantic version, whose adoption/gate boundary is part of
            // the per-input decision identity.
            document = document
                .set("semantic_version", Json::str("2"))
                .set("consumed_through", u64_json(self.async_state.consumed_through))
                .set(
                    "adoption_version",
                    self.async_state
                        .adoption
                        .as_ref()
                        .map_or(Json::Null, |adoption| u64_json(adoption.version)),
                )
                .set(
                    "adoption_confirmed",
                    self.async_state
                        .adoption
                        .as_ref()
                        .map_or(Json::Null, |adoption| Json::Bool(adoption.confirmed)),
                );
            if self.managed_protocol == ManagedAdoptionProtocol::OrderedV3 {
                // A trainer can finish at a different tick during suffix recovery. The
                // sealed adoption identity binds the approved payload, RNG and batch at A.
                document = document.set("adoption_protocol", Json::str("ORDERED_AD_V3"))
                    .set("adoption_id", self.async_state.adoption.as_ref()
                        .and_then(|adoption| adoption.adoption_id.as_deref()).map_or(Json::Null, Json::str));
            } else {
                document = document.set("candidate_id", self.async_state.candidate.as_ref()
                    .map_or(Json::Null, |candidate| Json::str(candidate.candidate_id.clone())));
            }
        }
        self.chain = Digest::of_json(&document);
    }

    fn break_continuity(&mut self) {
        self.state.observations.fill(None);
        self.state.label = None;
        self.state.dropped_pending += self.state.pending.len() as u64;
        self.state.dropped_rows += self.state.rows.len() as u64;
        self.state.pending.clear();
        self.state.rows.clear();
        self.state.epoch += 1;
        self.state.quality_resets += 1;
        self.state.needs_new_model = true;
        self.output = None;
        if self.async_impl {
            // Revoke resumability before the next snapshot. Keep the in-process
            // thread handle until its result can be discarded, so a second fit
            // cannot start alongside it. A restored job may have no thread yet.
            if self.async_state.job.as_ref().is_some_and(|job| !job.matches_origin(&self.state)) {
                self.async_state.job = None;
            }
            self.candidate_checkpoint_requested = false;
            if self.async_state.candidate.take().is_some() {
                self.async_state.candidate_discards += 1;
            }
            self.candidate_prepared = None;
            self.async_state.candidate_durable_generation = None;
            self.async_state.candidate_attempts = 0;
            self.async_state.training_failed = None;
            self.async_state.exhausted_batch = None;
        }
    }

    fn fresh(&self, dep: &Dependency, event: &NormalizedMarketEvent) -> bool {
        let age = event.available_at_ns.saturating_sub(dep.cursor.at_ns);
        let allowance = self
            .source_ages
            .get(&dep.alias)
            .copied()
            .unwrap_or(0)
            .min(self.config.max_source_age_ns);
        let exact = dep.alias == event.binding.alias
            && dep.cursor.generation == event.source_generation
            && dep.cursor.sequence == event.source_sequence;
        exact || (allowance > 0 && (0..=allowance).contains(&age))
    }

    fn observe_features(&mut self, input: &ComponentInput<'_>) {
        let event = input.event;
        for (index, source) in self.features.iter().enumerate() {
            match source {
                InputSource::SourceField { alias, field } if *alias == event.binding.alias => {
                    self.state.observations[index] =
                        field_value(event, field).map(|raw| Observation {
                            value: decimal_feature(raw),
                            dependencies: vec![Dependency::current(event)],
                        });
                }
                InputSource::Upstream { instance_id, .. } => {
                    let current = input.upstream.get(instance_id).filter(|value| {
                        (self.clocked_inputs.contains(instance_id) && value.available_at_ns == event.available_at_ns)
                            || value.source_versions.iter().any(|version| {
                            version.alias == event.binding.alias
                                && version.source_generation == event.source_generation
                                && version.source_sequence == event.source_sequence
                        })
                    });
                    if let Some(value) = current {
                        let dependencies: Option<Vec<_>> = value
                            .source_versions
                            .iter()
                            .map(|version| {
                                let cursor = self.state.cursors.get(&version.alias)?;
                                if cursor.generation != version.source_generation
                                    || cursor.sequence != version.source_sequence
                                {
                                    return None;
                                }
                                Some(Dependency {
                                    alias: version.alias.clone(),
                                    cursor: cursor.clone(),
                                })
                            })
                            .collect();
                        self.state.observations[index] = match (value.numeric, dependencies) {
                            (Some(raw), Some(dependencies)) if value.is_ready() => {
                                Some(Observation {
                                    value: decimal_feature(raw),
                                    dependencies,
                                })
                            }
                            _ => None,
                        };
                    } else if input.upstream.get(instance_id).is_some_and(|value| {
                        !value.is_ready() && value.available_at_ns == event.available_at_ns
                    }) {
                        self.state.observations[index] = None;
                    }
                }
                _ => {}
            }
        }
    }

    fn observe_labels(&mut self, event: &NormalizedMarketEvent) -> Result<()> {
        if self.label.alias != event.binding.alias {
            return Ok(());
        }
        let Some(raw) = self.label.extract(event) else {
            self.break_continuity();
            return Err(model_error("visible label field missing"));
        };
        if self.config.label == Label::Return && raw <= 0 {
            self.break_continuity();
            return Err(model_error("return label requires positive values"));
        }
        self.state.label = Some(LabelObservation {
            raw,
            dependency: Dependency::current(event),
        });
        self.state.label_events += 1;
        if matches!(self.config.horizon, Horizon::Events(_)) {
            // Events delivered after a sample at the same availability instant do not
            // advance its strictly-future horizon. These samples form a queue suffix.
            for sample in self
                .state
                .pending
                .iter_mut()
                .rev()
                .take_while(|sample| sample.at_ns == event.available_at_ns)
            {
                sample.label_event = sample
                    .label_event
                    .checked_add(1)
                    .ok_or_else(|| model_error("label cursor overflow"))?;
            }
        }
        while let Some(next) = self.state.pending.front() {
            if event.available_at_ns <= next.at_ns
                || event.available_at_ns < next.due_ns
                || self.state.label_events < next.label_event
            {
                break;
            }
            let sample = self
                .state
                .pending
                .pop_front()
                .expect("mature pending sample");
            let delta = || {
                raw.checked_sub(sample.label_base)
                    .ok_or_else(|| model_error("label difference overflow"))
            };
            let y = match self.config.label {
                Label::Value => decimal_feature(raw),
                Label::Difference => decimal_feature(delta()?),
                Label::Return => (delta()? as f64 / sample.label_base as f64) as f32,
                Label::Direction => f32::from(u8::from(raw > sample.label_base)),
            };
            if !y.is_finite() {
                return Err(model_error("non-finite realized label"));
            }
            let delay = event.available_at_ns.saturating_sub(sample.at_ns);
            self.state.label_delay_min_ns = Some(
                self.state
                    .label_delay_min_ns
                    .map_or(delay, |n| n.min(delay)),
            );
            self.state.label_delay_max_ns = Some(
                self.state
                    .label_delay_max_ns
                    .map_or(delay, |n| n.max(delay)),
            );
            self.state.labels += 1;
            if self.state.rows.len() == self.config.window {
                self.state.rows.pop_front();
                self.state.dropped_rows += 1;
            }
            self.state.rows.push_back(Row {
                x: sample.values,
                y,
                index: self.state.labels,
            });
        }
        Ok(())
    }

    fn submit(&mut self, event: &NormalizedMarketEvent) -> Result<()> {
        let (Some(target), Some(features)) = (
            self.state
                .label
                .as_ref()
                .filter(|label| self.fresh(&label.dependency, event)),
            self.state
                .observations
                .iter()
                .map(Option::as_ref)
                .collect::<Option<Vec<_>>>(),
        ) else {
            self.output = Some(ComponentValue::not_ready(
                event,
                "awaiting visible features and label baseline",
            ));
            return Ok(());
        };
        if self.sample.extract(event).is_none()
            || features.iter().any(|feature| {
                feature
                    .dependencies
                    .iter()
                    .any(|dep| !self.fresh(dep, event))
            })
        {
            self.output = Some(ComponentValue::not_ready(
                event,
                "missing or stale features at sample visibility",
            ));
            return Ok(());
        }
        let values: Vec<_> = features.iter().map(|item| item.value).collect();
        let (label_event, due_ns) = match self.config.horizon {
            Horizon::Events(count) => (
                self.state
                    .label_events
                    .checked_add(count)
                    .ok_or_else(|| model_error("label cursor overflow"))?,
                event.available_at_ns,
            ),
            Horizon::Time(ns) => (
                self.state.label_events,
                event
                    .available_at_ns
                    .checked_add(ns)
                    .ok_or_else(|| model_error("label time overflow"))?,
            ),
        };
        self.state.samples += 1;
        if self.state.pending.len() == self.config.pending {
            self.state.pending.pop_front();
            self.state.dropped_pending += 1;
        }
        self.state.pending.push_back(Pending {
            values: values.clone(),
            label_base: target.raw,
            label_event,
            at_ns: event.available_at_ns,
            due_ns,
        });
        let output = if !self.state.needs_new_model && self.state.last_error.is_none() {
            let start = Instant::now();
            let prediction = self
                .inference
                .as_ref()
                .ok_or_else(|| model_error("published inference is missing"))?
                .predict(&values)
                .map_err(|error| model_error(format!("Candle inference failed: {error}")))?;
            let ns = elapsed(start);
            self.metrics.inference_count += 1;
            self.metrics.inference_total_ns = self.metrics.inference_total_ns.saturating_add(ns);
            self.metrics.inference_max_ns = self.metrics.inference_max_ns.max(ns);
            let scaled = f64::from(prediction) * SCALE as f64;
            if !scaled.is_finite() || scaled.abs() >= i128::MAX as f64 {
                return Err(model_error(
                    "prediction does not fit Myrmeon fixed-point output",
                ));
            }
            let mut output = ComponentValue::ready(
                scaled.round_ties_even() as i128,
                self.descriptor.output_unit,
                event,
            );
            for dep in features.iter().flat_map(|feature| &feature.dependencies) {
                let version = SourceVersion {
                    alias: dep.alias.clone(),
                    source_generation: dep.cursor.generation,
                    source_sequence: dep.cursor.sequence,
                    observed_at_ns: Some(dep.cursor.at_ns),
                };
                if !output.source_versions.contains(&version) {
                    output.source_versions.push(version);
                }
            }
            output
        } else if let Some(error) = &self.state.last_error {
            ComponentValue::invalid(event, error)
        } else {
            ComponentValue::not_ready(event, "awaiting first completed Candle model version")
        };
        self.output = Some(output);
        Ok(())
    }

    fn prepare(config: &Config, projection: &Projection, fit: Fit) -> Result<PreparedModel> {
        let device = graph::device(config.backend)
            .map_err(|error| model_error(format!("Candle backend unavailable: {error}")))?;
        let inference = Inference::new(config, &fit.state, projection, device)
            .map_err(|error| model_error(format!("Candle model publication failed: {error}")))?;
        let digest = Self::digest_model(&fit.state);
        Ok(PreparedModel {
            model: Arc::new(fit.state),
            rng: fit.rng,
            loss: fit.loss,
            layer_changed: fit.layer_changed,
            inference,
            digest,
        })
    }

    fn promote(&mut self, prepared: PreparedModel, time_ns: u64, rows: u64) -> Result<()> {
        self.metrics.fit_count += 1;
        self.metrics.fit_total_ns = self.metrics.fit_total_ns.saturating_add(time_ns);
        self.metrics.fit_max_ns = self.metrics.fit_max_ns.max(time_ns);
        self.metrics.loss = Some(prepared.loss);
        self.metrics.layer_changed = prepared.layer_changed;
        self.state.model_digest = prepared.digest;
        self.state.rng = prepared.rng;
        self.state.version += 1;
        self.state.trained_labels += rows;
        self.state.model = Some(prepared.model);
        self.state.needs_new_model = false;
        self.state.last_error = None;
        self.inference = Some(prepared.inference);
        Ok(())
    }

    fn launch(&mut self) -> Result<()> {
        let job = self.state.job.clone().expect("queued background fit");
        let config = self.config.clone();
        let projection = self.state.projection.clone();
        self.thread = Some(
            std::thread::Builder::new()
                .name("myrmeon-candle-fit".into())
                .spawn(move || {
                    let start = Instant::now();
                    let result = graph::fit(&config, None, &projection, &job.rows, job.rng);
                    let fit_ns = elapsed(start);
                    (result.and_then(|fit| Self::prepare(&config, &projection, fit)), fit_ns)
                })
                .map_err(|error| {
                    model_error(format!("starting background training failed: {error}"))
                })?,
        );
        Ok(())
    }

    fn poll(&mut self) -> Result<()> {
        if self.async_impl {
            return self.poll_async();
        }
        if self.state.job.is_none() {
            return Ok(());
        }
        if self.thread.is_none() {
            // Restore reschedules the same frozen input and RNG before any publication.
            self.launch()?;
        }
        if self.deterministic || self.thread.as_ref().is_some_and(JoinHandle::is_finished) {
            let thread = self.thread.take().expect("started background fit");
            let job = self.state.job.take().expect("queued background fit");
            let result = thread
                .join()
                .map_err(|_| model_error("background trainer panicked"));
            if job.epoch == self.state.epoch {
                let (fit, ns) = result?;
                self.promote(fit?, ns, job.rows.len() as u64)?;
            }
        }
        Ok(())
    }

    fn schedule(&mut self, now: i64) -> Result<()> {
        if self.async_impl {
            return self.schedule_async(now);
        }
        let more_labels = self.state.labels > self.state.trigger_label
            || self.config.training == Training::Online;
        if self.state.job.is_some()
            || !more_labels
            || self.state.rows.len() < self.config.min_samples
        {
            return Ok(());
        }
        let by_sample = self.config.every_samples > 0
            && match self.config.training {
                Training::Window => {
                    self.state.labels - self.state.trigger_label >= self.config.every_samples
                }
                Training::Online => self.state.rows.len() as u64 >= self.config.every_samples,
            };
        let by_event = self.config.every_events > 0
            && self.state.events - self.state.trigger_event >= self.config.every_events;
        let by_time = self.config.every_ns > 0
            && self
                .state
                .trigger_ns
                .is_some_and(|previous| now.saturating_sub(previous) >= self.config.every_ns);
        if !(by_sample || by_event || by_time) {
            return Ok(());
        }

        match self.config.training {
            Training::Online => {
                let size = self.config.batch.min(self.state.rows.len());
                let rows: Vec<_> = self.state.rows.iter().take(size).cloned().collect();
                let start = Instant::now();
                let base = if self.state.needs_new_model {
                    None
                } else {
                    self.state.model.as_deref()
                };
                let result = graph::fit(
                    &self.config,
                    base,
                    &self.state.projection,
                    &rows,
                    self.state.rng,
                );
                let fit_ns = elapsed(start);
                self.state.rows.drain(..size);
                let prepared = Self::prepare(&self.config, &self.state.projection, result?)?;
                self.promote(prepared, fit_ns, size as u64)?;
            }
            Training::Window => {
                self.state.job = Some(Arc::new(Job {
                    rows: self.state.rows.iter().cloned().collect(),
                    rng: self.state.rng,
                    epoch: self.state.epoch,
                }));
                self.launch()?;
            }
        }
        self.state.trigger_ns = Some(now);
        self.state.trigger_event = self.state.events;
        self.state.trigger_label = self.state.labels;
        Ok(())
    }

    /// Validate unique ordered sample identities and return the canonical batch
    /// digest. The frozen batch is the only sample authority a fit may consume.
    fn batch_identity(rows: &[Row]) -> Option<String> {
        if rows.is_empty() {
            return None;
        }
        let mut previous = None;
        for row in rows {
            if row.index == 0
                || !row.x.iter().all(|value| value.is_finite())
                || !row.y.is_finite()
                || previous.is_some_and(|index| row.index <= index)
            {
                return None;
            }
            previous = Some(row.index);
        }
        Some(batch_digest(rows))
    }

    fn candidate_identity(&self, job: &AsyncJob, prepared: &PreparedModel) -> CandidateIdentity {
        let mut candidate = CandidateIdentity {
            candidate_id: String::new(),
            base_version: job.base_version,
            base_model_digest: job.base_model_digest.clone(),
            model_digest: prepared.digest.clone(),
            rng: job.rng,
            // A window refit consumes initialization RNG even in deterministic
            // replay. Publish that progress only when the model is adopted.
            prepared_rng: (!self.deterministic || self.config.training == Training::Window)
                .then_some(prepared.rng),
            epoch: job.epoch,
            consumed_through: job.batch.last().map_or(0, |row| row.index),
            samples: job.samples,
            batch: job.batch.clone(),
            batch_digest: job.batch_digest.clone(),
            model_state: Some(prepared.model.clone()),
        };
        candidate.candidate_id = self.candidate_digest(&candidate);
        candidate
    }

    fn candidate_digest(&self, candidate: &CandidateIdentity) -> String {
        let body = Json::object()
            .set("schema", Json::str("myrmeon-candle-candidate/1"))
            .set("component", Json::str(ASYNC_COMPONENT))
            .set("implementation", Json::str(ASYNC_IMPLEMENTATION))
            .set("instance", Json::str(self.identity.hex()))
            .set("base_version", u64_json(candidate.base_version))
            .set("base_model_digest", Json::str(candidate.base_model_digest.clone()))
            .set("model_digest", Json::str(candidate.model_digest.clone()))
            .set("epoch", u64_json(candidate.epoch))
            .set("batch_digest", Json::str(candidate.batch_digest.clone()))
            .set("samples", u64_json(candidate.samples))
            .set("consumed_through", u64_json(candidate.consumed_through));
        let body = match candidate.prepared_rng {
            Some(prepared_rng) => body
                .set("rng", Json::str(candidate.rng.to_string()))
                .set("prepared_rng", Json::str(prepared_rng.to_string())),
            None => body.set("rng", u64_json(candidate.rng)),
        };
        Digest::of_json(&body).hex()
    }

    /// Start (or restart after restore) the existing `myrmeon-candle-fit` trainer thread
    /// for the exact frozen payload. No new executor or per-component thread pool is
    /// introduced: the fit, optimizer updates, parameter export, inference build and
    /// digest all run on this one background thread while the strategy thread keeps
    /// running the visible model.
    fn launch_async(&mut self) -> Result<()> {
        let job = self
            .async_state
            .job
            .clone()
            .ok_or_else(|| model_error("background training has no frozen sample batch"))?;
        // The previous model binds adoption for both modes. Only incremental
        // training also inherits its parameters, scaling and optimizer state.
        let base = if self.config.training == Training::Online && !self.state.needs_new_model {
            self.state.model.clone()
        } else {
            None
        };
        if !job.matches_origin(&self.state) {
            return Err(model_error(
                "ASYNC_ADOPTION_BASE_CHANGED: frozen background batch is bound to a different visible model version",
            ));
        }
        let config = self.config.clone();
        let projection = self.state.projection.clone();
        self.thread = Some(
            std::thread::Builder::new()
                .name("myrmeon-candle-fit".into())
                .spawn(move || {
                    let start = Instant::now();
                    let result =
                        graph::fit(&config, base.as_deref(), &projection, &job.batch, job.rng);
                    let fit_ns = elapsed(start);
                    (
                        result.and_then(|fit| Self::prepare(&config, &projection, fit)),
                        fit_ns,
                    )
                })
                .map_err(|error| {
                    model_error(format!("starting background training failed: {error}"))
                })?,
        );
        Ok(())
    }

    fn observe_background_fit(&mut self) -> Result<()> {
        let thread = self.thread.take().expect("started background fit");
        let job = self.async_state.job.take();
        let result = thread
            .join()
            .map_err(|_| model_error("background trainer panicked"));
        self.metrics.fit_count = self.metrics.fit_count.saturating_add(1);
        let Some(job) = job.filter(|job| job.matches_origin(&self.state)) else {
            // A revoked fit is never a candidate, even if its thread failed.
            self.async_state.late_results += 1;
            self.async_state.candidate_discards += 1;
            return Ok(());
        };
        let (prepared_result, fit_ns) = match result {
            Ok(value) => value,
            Err(error) => return self.record_fit_failure(&job, error),
        };
        let prepared = match prepared_result {
            Ok(prepared) => prepared,
            Err(error) => return self.record_fit_failure(&job, error),
        };
        self.metrics.fit_total_ns = self.metrics.fit_total_ns.saturating_add(fit_ns);
        self.metrics.fit_max_ns = self.metrics.fit_max_ns.max(fit_ns);
        // The scheduling or restore path already checked this immutable shared batch.
        self.metrics.loss = Some(prepared.loss);
        self.metrics.layer_changed = prepared.layer_changed.clone();
        let identity = self.candidate_identity(&job, &prepared);
        self.async_state.candidate = Some(identity);
        self.candidate_prepared = Some(prepared);
        self.candidate_checkpoint_requested = !self.deterministic;
        self.async_state.candidate_durable_generation = None;
        self.async_state.candidate_attempts = job.attempts;
        self.async_state.training_failed = None;
        Ok(())
    }

    /// A failed fit never consumes the frozen batch and never replaces the visible
    /// model. Retries repeat the exact same frozen identity and RNG at most
    /// `MAX_FIT_ATTEMPTS` times; afterwards the explicit failure is recorded.
    fn record_fit_failure(&mut self, job: &AsyncJob, error: EconError) -> Result<()> {
        self.async_state.fit_failures = self.async_state.fit_failures.saturating_add(1);
        let detail = error.to_string();
        self.async_state.last_fit_failure = Some(detail.clone());
        if job.attempts + 1 < MAX_FIT_ATTEMPTS {
            let retry = AsyncJob {
                attempts: job.attempts + 1,
                ..job.clone()
            };
            self.async_state.job = Some(Arc::new(retry));
            self.async_state.candidate_attempts = job.attempts + 1;
        } else {
            self.async_state.training_failed = Some(detail);
            self.async_state.candidate_attempts = job.attempts + 1;
            self.async_state.exhausted_batch = Some(ExhaustedBatch {
                base_version: job.base_version,
                base_model_digest: job.base_model_digest.clone(),
                epoch: job.epoch,
                first_index: job.batch.first().expect("validated frozen batch").index,
                last_index: job.batch.last().expect("validated frozen batch").index,
                samples: job.samples,
                batch_digest: job.batch_digest.clone(),
            });
        }
        Ok(())
    }

    fn poll_async(&mut self) -> Result<()> {
        // A restored frozen batch is re-launched from its persisted identity, never
        // re-frozen from the (possibly advanced) live window.
        if self.async_state.job.is_some() && self.thread.is_none() {
            self.launch_async()?;
        }
        // An ordered managed Worker adopts only a committed candidate at A. Offline
        // deterministic execution and legacy installations keep their fixed boundary.
        if self.thread.is_some()
            && (self.deterministic || (self.async_state.job.is_some()
                && self.config.training == Training::Window && self.managed_protocol == ManagedAdoptionProtocol::Legacy)
                || self.thread.as_ref().is_some_and(JoinHandle::is_finished))
        {
            self.observe_background_fit()?;
        }
        self.adopt_if_ready()
    }

    fn schedule_async(&mut self, now: i64) -> Result<()> {
        // One in-flight job and at most one immutable prepared candidate per
        // component. A second fit is never queued behind the visible model.
        if self.thread.is_some()
            || self.async_state.job.is_some()
            || self.async_state.candidate.is_some()
        {
            return Ok(());
        }
        let more_labels = self.state.labels > self.state.trigger_label
            || self.config.training == Training::Online;
        if !more_labels || self.state.rows.len() < self.config.min_samples {
            return Ok(());
        }
        let by_sample = self.config.every_samples > 0
            && match self.config.training {
                Training::Window => {
                    self.state.labels.saturating_sub(self.state.trigger_label)
                        >= self.config.every_samples
                }
                Training::Online => self.state.rows.len() as u64 >= self.config.every_samples,
            };
        let by_event = self.config.every_events > 0
            && self
                .state
                .events
                .saturating_sub(self.state.trigger_event)
                >= self.config.every_events;
        let by_time = self.config.every_ns > 0
            && self
                .state
                .trigger_ns
                .is_some_and(|previous| now.saturating_sub(previous) >= self.config.every_ns);
        if !(by_sample || by_event || by_time) {
            return Ok(());
        }
        // Freeze the bounded batch. Online freezes the prefix it is about to learn;
        // Window freezes the visible window exactly like version 1.
        let size = match self.config.training {
            Training::Online => self.config.batch.min(self.state.rows.len()),
            Training::Window => self.state.rows.len(),
        };
        let base_model_digest = self.state.training_base_digest();
        if self.async_state.exhausted_batch.as_ref().is_some_and(|batch| {
            batch.epoch == self.state.epoch
                && batch.base_version == self.state.version
                && batch.base_model_digest == base_model_digest
                && batch.matches_prefix(&self.state.rows, size)
        }) {
            return Ok(());
        }
        let batch: Vec<Row> = self.state.rows.iter().take(size).cloned().collect();
        let Some(digest) = Self::batch_identity(&batch) else {
            self.async_state.candidate_discards += 1;
            return Ok(());
        };
        let job = AsyncJob {
            base_version: self.state.version,
            base_model_digest: base_model_digest.to_owned(),
            rng: self.state.rng,
            epoch: self.state.epoch,
            samples: batch.len() as u64,
            batch: Arc::new(batch),
            batch_digest: digest,
            attempts: 0,
        };
        self.async_state.job = Some(Arc::new(job));
        self.async_state.candidate_attempts = 0;
        self.async_state.training_failed = None;
        self.async_state.exhausted_batch = None;
        self.launch_async()?;
        self.state.trigger_ns = Some(now);
        self.state.trigger_event = self.state.events;
        self.state.trigger_label = self.state.labels;
        Ok(())
    }

    /// Adopt the immutable prepared candidate at an ordered decision boundary.
    ///
    /// Non-deterministic mode requires the Worker to have observed its committed
    /// payload generation. At most one adoption may be unconfirmed per instance, so
    /// the next candidate waits (bounded to this one immutable image) until the
    /// numbered durable confirmation sets `V_c == V_e`.
    fn adopt_if_ready(&mut self) -> Result<()> {
        let Some(identity) = self.async_state.candidate.as_ref() else {
            return Ok(());
        };
        if self.candidate_prepared.is_none() {
            // Restored candidates have no prepared tensors and are never adopted
            // from a file. Drop the record; the live window is untouched.
            self.async_state.candidate = None;
            self.async_state.candidate_durable_generation = None;
            self.async_state.candidate_discards += 1;
            return Ok(());
        }
        let payload_generation = self.async_state.candidate_durable_generation;
        if !self.deterministic && payload_generation.is_none() {
            return Ok(());
        }
        if !self.deterministic
            && self
                .async_state
                .adoption
                .as_ref()
                .is_some_and(|adoption| !adoption.confirmed)
        {
            return Ok(());
        }
        // The candidate is bound to the exact base model it was trained from. Any
        // drift invalidates it instead of mixing two strategy states.
        let base_ok = identity.base_version == self.state.version
            && identity.base_model_digest == self.state.training_base_digest();
        let batch_ok = identity.epoch == self.state.epoch
            && identity.consumed_through <= self.state.labels;
        if !base_ok || !batch_ok {
            self.async_state.candidate = None;
            self.candidate_prepared = None;
            self.async_state.candidate_durable_generation = None;
            self.async_state.candidate_discards += 1;
            return Ok(());
        }
        let consumed_rows = if self.config.training == Training::Online {
            // Consume exactly the frozen rows, once, by unique label index. Rows
            // already evicted by the bounded visible window were counted as dropped
            // and stay part of the trained batch identity; nothing is re-consumed.
            let frozen: BTreeSet<u64> = identity.batch.iter().map(|row| row.index).collect();
            let consumed = self
                .state
                .rows
                .iter()
                .take_while(|row| row.index <= identity.consumed_through);
            if consumed.clone().any(|row| !frozen.contains(&row.index)) {
                self.async_state.candidate = None;
                self.candidate_prepared = None;
                self.async_state.candidate_durable_generation = None;
                self.async_state.candidate_discards += 1;
                return Ok(());
            }
            consumed.count()
        } else {
            0
        };
        let version = identity
            .base_version
            .checked_add(1)
            .ok_or_else(|| model_error("model version overflow"))?;
        let trained_labels = self
            .state
            .trained_labels
            .checked_add(identity.samples)
            .ok_or_else(|| model_error("training label counter overflow"))?;
        let prepared = self
            .candidate_prepared
            .take()
            .expect("validated prepared candidate");
        let optimizer_step = prepared.model.optimizer_step;
        self.state.rows.drain(..consumed_rows);
        self.state.model_digest = identity.model_digest.clone();
        self.state.rng = identity.prepared_rng.unwrap_or(identity.rng);
        self.state.version = version;
        self.state.trained_labels = trained_labels;
        self.state.model = Some(prepared.model);
        self.state.needs_new_model = false;
        self.state.last_error = None;
        self.inference = Some(prepared.inference);
        self.async_state.consumed_through = identity.consumed_through;
        self.async_state.candidate_durable_generation = None;
        self.async_state.candidate_attempts = 0;
        self.async_state.adoptions = self.async_state.adoptions.saturating_add(1);
        self.async_state.adoption = Some(AdoptionRecord {
            version,
            base_version: identity.base_version,
            base_model_digest: identity.base_model_digest.clone(),
            model_digest: identity.model_digest.clone(),
            candidate_id: identity.candidate_id.clone(),
            batch_digest: identity.batch_digest.clone(),
            samples_consumed: identity.samples,
            consumed_through: identity.consumed_through,
            continuity_epoch: self.state.epoch,
            rng: self.state.rng,
            optimizer_step,
            core_boundary: self.async_state.boundary,
            taken: self.deterministic,
            confirmed: self.deterministic,
            adoption_id: None,
            adoption_cursor: None,
            confirmed_input_cursor: None,
            confirmed_generation: None,
            payload_generation,
            scope: None,
        });
        self.async_state.candidate = None;
        Ok(())
    }

    fn step(&mut self, input: &ComponentInput<'_>) -> Result<()> {
        if self.async_impl {
            self.async_state.boundary = self.async_state.boundary.saturating_add(1);
        }
        let event = input.event;
        let alias = &event.binding.alias;
        let timeline = event.logical_time.timeline_id.as_str();
        if self
            .state
            .clock
            .as_deref()
            .is_some_and(|clock| clock != timeline)
            || self
                .state
                .at_ns
                .is_some_and(|at| event.available_at_ns < at)
        {
            self.break_continuity();
            return Err(model_error(
                "market visibility moved backwards or changed timeline",
            ));
        }
        self.state.clock.get_or_insert_with(|| timeline.to_owned());
        self.state.at_ns = Some(event.available_at_ns);
        self.state.trigger_ns.get_or_insert(event.available_at_ns);
        let previous = self.state.cursors.insert(
            alias.clone(),
            Cursor {
                generation: event.source_generation,
                sequence: event.source_sequence,
                at_ns: event.available_at_ns,
            },
        );
        if previous.is_some_and(|cursor| cursor.generation != event.source_generation) {
            self.break_continuity();
        }
        if event.continuity.status != QualityStatus::Complete {
            self.break_continuity();
            self.output = Some(ComponentValue::unknown(
                event,
                "declared training source has a gap",
            ));
            return Ok(());
        }
        if self.state.blocked {
            self.output = Some(ComponentValue::unknown(
                event,
                "training dependency is blocked by market quality",
            ));
            return Ok(());
        }
        self.state.events += 1;
        self.poll()?;
        self.observe_features(input);
        self.observe_labels(event)?;
        self.schedule(event.available_at_ns)?;
        if self.sample.alias == *alias {
            self.submit(event)?;
        }
        Ok(())
    }

    fn value(&self, event: &NormalizedMarketEvent) -> ComponentValue {
        let mut value = self.output
            .clone()
            .unwrap_or_else(|| ComponentValue::not_ready(event, "awaiting first training sample"));
        value.unit = self.descriptor.output_unit;
        value
    }
}

impl Learner {
    fn checkpoint_header(&self) -> Json {
        Json::object()
            .set("schema", Json::str(SCHEMA))
            .set("identity", Json::str(self.identity.hex()))
            .set("event_chain", Json::str(self.chain.hex()))
            .set(
                "value",
                self.output
                    .as_ref()
                    .map_or(Json::Null, ComponentValue::checkpoint_json),
            )
    }

    /// Exact version 1 state validation, shared by both semantic versions so the
    /// legacy `/1`/`/2` restore rules stay byte-for-byte identical.
    fn valid_stored(&self, state: &Stored, output: &Option<ComponentValue>) -> bool {
        let row_valid = |row: &Row| {
            row.x.len() == self.config.features
                && row.x.iter().all(|n| n.is_finite())
                && row.y.is_finite()
                && row.index <= state.labels
        };
        let uninitialized = state.projection.is_empty() && state.rng == self.config.seed
            && state.events == 0 && state.seen.is_empty() && state.cursors.is_empty()
            && state.model.is_none() && state.job.is_none() && state.pending.is_empty() && state.rows.is_empty();
        (state.projection.valid(&self.config) || uninitialized)
            && state.seen.len() <= SEEN
            && state.pending.len() <= self.config.pending
            && state.trigger_label <= state.labels
            && state.trigger_event <= state.events
            && state.rows.len() <= self.config.window
            && state.rows.iter().all(row_valid)
            && state.observations.len() == self.config.features
            && state
                .observations
                .iter()
                .flatten()
                .all(|obs| obs.value.is_finite() && !obs.dependencies.is_empty())
            && state.pending.iter().all(|sample| {
                sample.values.len() == self.config.features
                    && (self.config.label != Label::Return || sample.label_base > 0)
                    && sample.values.iter().all(|n| n.is_finite())
                    && sample.due_ns >= sample.at_ns
            })
            && state.job.as_ref().is_none_or(|job| {
                !job.rows.is_empty()
                    && job.rows.len() <= self.config.window
                    && job.rows.iter().all(row_valid)
                    && job.epoch <= state.epoch
                    && self.config.training == Training::Window
            })
            && state.model.as_ref().is_none_or(|model| {
                model.valid(&self.config) && state.model_digest == Self::digest_model(model)
            })
            && (state.model.is_some() == (state.version > 0))
            && (state.needs_new_model || state.model.is_some())
            && output.as_ref().is_none_or(|value| {
                value.unit == self.descriptor.output_unit
                    && (value.numeric.is_some() == (value.state == ValueState::Ready))
            })
    }

    /// Version 2 state validation: the version 1 document plus the frozen batch,
    /// candidate, adoption and confirmation identities. Anything inconsistent is
    /// rejected instead of being adopted or silently migrated.
    fn valid_async_state(&self, state: &Stored, async_state: &AsyncState) -> bool {
        // version 2 only ever stores its frozen work in the async image.
        if state.job.is_some() {
            return false;
        }
        if async_state.consumed_through > state.labels {
            return false;
        }
        let row_valid = |row: &Row| {
            row.x.len() == self.config.features
                && row.x.iter().all(|n| n.is_finite())
                && row.y.is_finite()
                && row.index > 0
                && row.index <= state.labels
        };
        let bounded = match self.config.training {
            Training::Online => self.config.batch,
            Training::Window => self.config.window,
        };
        let batch_valid = |batch: &[Row], digest: &str, samples: u64, consumed_through: u64| {
            !batch.is_empty()
                && batch.len() <= bounded
                && batch.len() <= self.config.window
                && batch.iter().all(row_valid)
                && batch.windows(2).all(|pair| pair[0].index < pair[1].index)
                && batch.last().is_some_and(|row| row.index == consumed_through)
                && samples == batch.len() as u64
                && batch_digest(batch) == digest
        };
        let base_valid = |base_version: u64, base_model_digest: &str| {
            base_version == state.version
                && base_model_digest == state.training_base_digest()
        };
        if let Some(batch) = &async_state.exhausted_batch {
            if async_state.job.is_some()
                || async_state.candidate.is_some()
                || async_state.training_failed.is_none()
                || async_state.candidate_attempts != MAX_FIT_ATTEMPTS
                || batch.epoch != state.epoch
                || !base_valid(batch.base_version, &batch.base_model_digest)
                || batch.first_index == 0
                || batch.first_index > batch.last_index
                || batch.last_index > state.labels
                || batch.samples == 0
                || batch.samples > bounded.min(self.config.window) as u64
                || batch.samples > batch.last_index - batch.first_index + 1
                || Digest::parse_hex(&batch.batch_digest).is_err()
            {
                return false;
            }
            if state.rows.front().is_some_and(|row| row.index == 0)
                || state
                    .rows
                    .iter()
                    .zip(state.rows.iter().skip(1))
                    .any(|(left, right)| left.index >= right.index)
            {
                return false;
            }
            let size = batch.samples as usize;
            if batch.matches_prefix(&state.rows, size)
                && batch_digest(state.rows.iter().take(size)) != batch.batch_digest
            {
                return false;
            }
        }
        if let Some(candidate) = &async_state.candidate {
            if async_state.job.is_some()
                || !batch_valid(
                    &candidate.batch,
                    &candidate.batch_digest,
                    candidate.samples,
                    candidate.consumed_through,
                )
                || !base_valid(candidate.base_version, &candidate.base_model_digest)
                || (candidate.prepared_rng.is_some() && candidate.model_state.is_none())
                || Digest::parse_hex(&candidate.model_digest).is_err()
                || candidate.model_state.as_ref().is_some_and(|model| {
                    !model.valid(&self.config) || Self::digest_model(model) != candidate.model_digest
                })
                || candidate.epoch != state.epoch
                || self.candidate_digest(candidate) != candidate.candidate_id
                || async_state.candidate_durable_generation == Some(0)
            {
                return false;
            }
        }
        if let Some(job) = &async_state.job {
            if !batch_valid(&job.batch, &job.batch_digest, job.samples, job.batch.last().map_or(0, |row| row.index))
                || !job.matches_origin(state)
                || job.attempts >= MAX_FIT_ATTEMPTS
            {
                return false;
            }
        }
        match &async_state.adoption {
            None => state.version == 0,
            Some(adoption) => {
                adoption.version == state.version
                    && adoption.base_version.checked_add(1) == Some(adoption.version)
                    && adoption.samples_consumed > 0
                    && adoption.consumed_through == async_state.consumed_through
                    && adoption.continuity_epoch <= state.epoch
                    && adoption.model_digest == state.model_digest
                    && state.model.as_ref().is_some_and(|model| model.optimizer_step == adoption.optimizer_step)
                    && adoption.rng == state.rng
                    && Digest::parse_hex(&adoption.candidate_id).is_ok()
                    && Digest::parse_hex(&adoption.batch_digest).is_ok()
                    && adoption.core_boundary > 0
                    && adoption.core_boundary <= async_state.boundary
                    && self.valid_adoption_binding(adoption)
            }
        }
    }

    fn valid_adoption_binding(&self, record: &AdoptionRecord) -> bool {
        let (Some(scope), Some(adoption_id), Some(cursor), Some(payload_generation)) = (
            &record.scope, &record.adoption_id, record.adoption_cursor, record.payload_generation,
        ) else {
            // Offline adoptions and historical unbound states have no ordered D.
            return record.scope.is_none() && record.adoption_id.is_none()
                && record.adoption_cursor.is_none() && record.confirmed_input_cursor.is_none()
                && record.confirmed_generation.is_none() && record.payload_generation != Some(0)
                && (!record.confirmed || record.payload_generation.is_none());
        };
        if !record.taken || cursor == 0 || payload_generation == 0 || scope.scope.is_empty()
            || Digest::parse_hex(&scope.manifest_digest).is_err()
            || Digest::of_json(&self.scoped_adoption_body(record, scope, cursor)).hex() != *adoption_id
        {
            return false;
        }
        if record.confirmed {
            record.confirmed_input_cursor.is_some_and(|confirmed| confirmed > cursor)
                && record.confirmed_generation.is_some_and(|generation| generation > payload_generation)
        } else {
            record.confirmed_input_cursor.is_none() && record.confirmed_generation.is_none()
        }
    }

    fn checkpoint_header_async(&self) -> Json {
        Json::object()
            .set("schema", Json::str(ASYNC_SCHEMA))
            .set("identity", Json::str(self.identity.hex()))
            .set("event_chain", Json::str(self.chain.hex()))
            .set(
                "value",
                self.output
                    .as_ref()
                    .map_or(Json::Null, ComponentValue::checkpoint_json),
            )
    }

    fn snapshot_v2(&self) -> Json {
        self.checkpoint_header_async()
            .set(
                "checkpoint",
                Json::str(
                    serde_json::to_string(&self.state)
                        .expect("validated learning checkpoint serialization"),
                ),
            )
            .set(
                "async",
                Json::str(
                    serde_json::to_string(&self.async_state)
                        .expect("validated async learning state serialization"),
                ),
            )
    }

    fn freeze_snapshot_v2(&self) -> FrozenJson {
        let header = self.checkpoint_header_async();
        let state = self.state.clone();
        let async_state = self.async_state.clone();
        FrozenJson::new(move || {
            header
                .clone()
                .set(
                    "checkpoint",
                    Json::str(
                        serde_json::to_string(&state)
                            .expect("validated learning checkpoint serialization"),
                    ),
                )
                .set(
                    "async",
                    Json::str(
                        serde_json::to_string(&async_state)
                            .expect("validated async learning state serialization"),
                    ),
                )
        })
    }

    fn restore_v2(&mut self, snapshot: &Json) -> Result<()> {
        let schema = snapshot.str_field("schema")?;
        if schema != ASYNC_SCHEMA {
            // Explicit compatibility reject: old checkpoint files are never
            // migrated or rewritten in place. They stay restorable by version 1.
            return Err(model_error(format!(
                "CANDLE_ASYNC_V2_REQUIRES_STATE_V3: online.candle@2 refuses {schema}; legacy /1 and /2 checkpoints remain pinned to online.candle@1"
            )));
        }
        if snapshot.str_field("identity")? != self.identity.hex() {
            return Err(model_error(
                "checkpoint schema or component configuration does not match",
            ));
        }
        let state: Stored = serde_json::from_str(snapshot.str_field("checkpoint")?)
            .map_err(|error| model_error(format!("invalid learning checkpoint: {error}")))?;
        let async_state: AsyncState = serde_json::from_str(snapshot.str_field("async")?)
            .map_err(|error| model_error(format!("invalid async learning checkpoint: {error}")))?;
        let chain = Digest::parse_hex(snapshot.str_field("event_chain")?)?;
        let mut output = match snapshot.get("value") {
            Some(Json::Null) => None,
            Some(value) => Some(ComponentValue::from_json(value)?),
            None => return Err(model_error("checkpoint has no value field")),
        };
        if let Some(value) = &mut output {
            value.unit = self.descriptor.output_unit;
        }
        if !self.valid_stored(&state, &output) || !self.valid_async_state(&state, &async_state) {
            return Err(model_error(
                "checkpoint dimensions, numbers, async payload identities or model identity are invalid",
            ));
        }
        if chain == self.chain && snapshot == &self.snapshot() {
            // Paper-style replay can snapshot and restore the same instance every
            // decision. Keep in-progress background work attached when identical.
            return Ok(());
        }
        let inference = match state.model.as_ref() {
            Some(model) => {
                let device = graph::device(self.config.backend).map_err(|error| {
                    model_error(format!("restore backend unavailable: {error}"))
                })?;
                Some(
                    Inference::new(&self.config, model, &state.projection, device)
                        .map_err(|error| model_error(format!("restore model failed: {error}")))?,
                )
            }
            None => None,
        };
        if let Some(thread) = self.thread.take() {
            // Restore is a management/replay boundary; finish old work first.
            let _ = thread.join();
        }
        self.inference = inference;
        self.state = state;
        self.output = output;
        self.chain = chain;
        // A restored candidate is never adopted from a file. The live window and
        // every uncertainty counter are preserved; only the prepared payload is
        // dropped (bounded to one candidate).
        self.async_state = async_state;
        self.discard_unadopted_candidate();
        Ok(())
    }

    fn adoption_fact_json(&self, record: &AdoptionRecord) -> Json {
        let fact = Json::object()
            .set("instance", Json::str(self.id.clone()))
            .set("component", Json::str(ASYNC_COMPONENT))
            .set("semantic_version", Json::str("2"))
            .set("core_boundary", u64_json(record.core_boundary))
            .set("version", u64_json(record.version))
            .set("base_version", u64_json(record.base_version))
            .set("base_model_digest", Json::str(record.base_model_digest.clone()))
            .set("model_digest", Json::str(record.model_digest.clone()))
            .set("candidate_id", Json::str(record.candidate_id.clone()))
            .set("batch_digest", Json::str(record.batch_digest.clone()))
            .set("samples_consumed", u64_json(record.samples_consumed))
            .set("consumed_through", u64_json(record.consumed_through))
            .set("continuity_epoch", u64_json(record.continuity_epoch))
            .set("rng", Json::str(record.rng.to_string()))
            .set("optimizer_step", u64_json(record.optimizer_step));
        if let Some(generation) = record.payload_generation {
            fact.set("payload_generation", u64_json(generation))
        } else {
            fact
        }
    }

    fn scoped_adoption_body(&self, record: &AdoptionRecord, scope: &AdoptionScope, cursor: u64) -> Json {
        self.adoption_fact_json(record)
            .set("scope", Json::str(scope.scope.clone()))
            .set("manifest_digest", Json::str(scope.manifest_digest.clone()))
            .set("adoption_cursor", u64_json(cursor))
    }

    fn scoped_adoption_fact(&self, record: &AdoptionRecord) -> Option<Json> {
        Some(self.scoped_adoption_body(record, record.scope.as_ref()?, record.adoption_cursor?)
            .set("adoption_id", Json::str(record.adoption_id.as_ref()?.clone())))
    }

    fn async_diagnostics(&self, report: Json) -> Json {
        let candidate = self.async_state.candidate.as_ref();
        let job = self.async_state.job.as_ref();
        report
            .set("component", Json::str(ASYNC_COMPONENT))
            .set("semantic_version", Json::str("2"))
            .set("implementation", Json::str(ASYNC_IMPLEMENTATION))
            .set("state_schema", Json::str(ASYNC_SCHEMA))
            .set("background_pending", Json::Bool(job.is_some() || self.thread.is_some()))
            .set("frozen_batch_samples", u64_json(job.map_or(0, |job| job.samples)))
            .set(
                "frozen_batch_digest",
                job.map_or(Json::Null, |job| Json::str(job.batch_digest.clone())),
            )
            .set("candidate_ready", Json::Bool(candidate.is_some()))
            .set(
                "candidate_id",
                candidate.map_or(Json::Null, |candidate| Json::str(candidate.candidate_id.clone())),
            )
            .set(
                "candidate_model_digest",
                candidate.map_or(Json::Null, |candidate| Json::str(candidate.model_digest.clone())),
            )
            .set(
                "candidate_batch_digest",
                candidate.map_or(Json::Null, |candidate| Json::str(candidate.batch_digest.clone())),
            )
            .set(
                "candidate_samples",
                u64_json(candidate.map_or(0, |candidate| candidate.samples)),
            )
            .set(
                "candidate_durable_generation",
                self.async_state
                    .candidate_durable_generation
                    .map_or(Json::Null, u64_json),
            )
            .set(
                "candidate_attempts",
                u64_json(self.async_state.candidate_attempts),
            )
            .set("fit_failures", u64_json(self.async_state.fit_failures))
            .set("late_results", u64_json(self.async_state.late_results))
            .set("candidate_discards", u64_json(self.async_state.candidate_discards))
            .set(
                "stale_confirmations",
                u64_json(self.async_state.stale_confirmations),
            )
            .set("adoptions", u64_json(self.async_state.adoptions))
            .set("core_boundary", u64_json(self.async_state.boundary))
            .set(
                "consumed_through",
                u64_json(self.async_state.consumed_through),
            )
            .set(
                "unconfirmed_adoptions",
                u64_json(self.async_state.adoption.as_ref().is_some_and(|a| !a.confirmed) as u64),
            )
            .set(
                "training_failed",
                self.async_state
                    .training_failed
                    .as_ref()
                    .map_or(Json::Null, |error| Json::str(error.clone())),
            )
            .set(
                "last_fit_failure",
                self.async_state
                    .last_fit_failure
                    .as_ref()
                    .map_or(Json::Null, |error| Json::str(error.clone())),
            )
            .set(
                "adoption",
                self.async_state
                    .adoption
                    .as_ref()
                    .map_or(Json::Null, AdoptionRecord::to_json),
            )
    }
}

impl ManagedLearning for Learner {
    fn enable_managed_adoption_training(&mut self, ordered_window: bool) {
        use ManagedAdoptionProtocol::{Legacy, OrderedV2};
        self.set_managed_adoption_protocol(if ordered_window { OrderedV2 } else { Legacy });
    }

    fn set_managed_adoption_protocol(&mut self, protocol: ManagedAdoptionProtocol) {
        self.managed_protocol = if self.async_impl { protocol } else { ManagedAdoptionProtocol::Legacy };
        self.deterministic = self.legacy_deterministic_window;
    }

    fn candidate_identities(&self) -> Json {
        if !self.async_impl {
            return Json::Null;
        }
        match &self.async_state.candidate {
            Some(candidate) => Json::array(vec![Json::object()
                .set("instance", Json::str(self.id.clone()))
                .set("candidate_id", Json::str(candidate.candidate_id.clone()))
                .set("base_version", u64_json(candidate.base_version))
                .set("model_digest", Json::str(candidate.model_digest.clone()))
                .set("batch_digest", Json::str(candidate.batch_digest.clone()))
                .set("samples", u64_json(candidate.samples))]),
            None => Json::array(Vec::new()),
        }
    }

    fn discard_unadopted_candidate(&mut self) {
        if self.async_state.candidate.take().is_some() {
            self.async_state.candidate_discards = self.async_state.candidate_discards.saturating_add(1);
        }
        self.async_state.candidate_durable_generation = None;
        self.candidate_prepared = None;
        self.candidate_checkpoint_requested = false;
    }

    fn on_candidate_durable(&mut self, generation: u64, candidate_id: &str) -> bool {
        if !self.async_impl || generation == 0 {
            return false;
        }
        let Some(candidate) = &self.async_state.candidate else {
            return false;
        };
        if candidate.candidate_id != candidate_id || self.candidate_prepared.is_none() {
            return false;
        }
        // The first acknowledgment fixes the generation used by adoption, even if
        // another checkpoint already saved the same still-pending candidate.
        self.async_state.candidate_durable_generation.get_or_insert(generation);
        true
    }

    fn take_candidate_checkpoint_request(&mut self) -> bool {
        std::mem::take(&mut self.candidate_checkpoint_requested)
            && self.async_state.candidate.is_some()
    }

    fn adoption_publication_needed(&self) -> bool {
        self.async_state.adoption.as_ref().is_some_and(|adoption| !adoption.confirmed && !adoption.taken)
    }

    fn bind_adoption(&mut self, fact: &Json) -> Result<()> {
        let conflict = || model_error("MODEL_ADOPTION_CONFLICT: fact does not match the executed adoption");
        let record = self.async_state.adoption.as_ref().ok_or_else(conflict)?;
        if let Some(bound) = self.scoped_adoption_fact(record) {
            return if &bound == fact { Ok(()) } else { Err(conflict()) };
        }
        let scope = AdoptionScope {
            scope: fact.str_field("scope")?.to_owned(),
            manifest_digest: fact.str_field("manifest_digest")?.to_owned(),
        };
        let cursor = fact.uint_field::<u64>("adoption_cursor")?;
        if !record.taken || record.confirmed || record.payload_generation.is_none()
            || scope.scope.is_empty() || Digest::parse_hex(&scope.manifest_digest).is_err() || cursor == 0
        {
            return Err(conflict());
        }
        let body = self.scoped_adoption_body(record, &scope, cursor);
        let id = Digest::of_json(&body).hex();
        if &body.set("adoption_id", Json::str(id.clone())) != fact {
            return Err(conflict());
        }
        let record = self.async_state.adoption.as_mut().expect("validated adoption");
        record.scope = Some(scope);
        record.adoption_cursor = Some(cursor);
        record.adoption_id = Some(id);
        Ok(())
    }

    fn adoption_blocks(&self, input_cursor: u64) -> bool {
        self.async_state.adoption.as_ref().is_some_and(|adoption| {
            !adoption.confirmed || adoption.confirmed_input_cursor.is_some_and(|cursor| input_cursor <= cursor)
        })
    }

    fn take_adoptions(&mut self) -> Json {
        if !self.async_impl {
            return Json::Null;
        }
        let Some(adoption) = self.async_state.adoption.as_mut() else {
            return Json::array(Vec::new());
        };
        if adoption.confirmed || adoption.taken {
            return Json::array(Vec::new());
        }
        adoption.taken = true;
        let record = adoption.clone();
        let fact = self.adoption_fact_json(&record);
        Json::array(vec![fact])
    }

    fn pending_adoptions(&self) -> Json {
        if !self.async_impl {
            return Json::Null;
        }
        match self.async_state.adoption.as_ref() {
            Some(adoption) if !adoption.confirmed => {
                Json::array(vec![self.scoped_adoption_fact(adoption)
                    .unwrap_or_else(|| self.adoption_fact_json(adoption))])
            }
            _ => Json::array(Vec::new()),
        }
    }

    fn adoption_state(&self) -> Option<Json> {
        if !self.async_impl {
            return None;
        }
        Some(
            Json::object()
                .set("component", Json::str(ASYNC_COMPONENT))
                .set("semantic_version", Json::str("2"))
                .set("state_schema", Json::str(ASYNC_SCHEMA))
                .set(
                    "unconfirmed_adoption",
                    Json::Bool(self.async_state.adoption.as_ref().is_some_and(|a| !a.confirmed)),
                )
                .set(
                    "adoption",
                    self.async_state
                        .adoption
                        .as_ref()
                        .map_or(Json::Null, |adoption| adoption.to_json().set(
                            "scoped_fact",
                            self.scoped_adoption_fact(adoption).unwrap_or(Json::Null),
                        )),
                )
                .set(
                    "candidate",
                    self.async_state
                        .candidate
                        .as_ref()
                        .map_or(Json::Null, |candidate| {
                            Json::object()
                                .set("candidate_id", Json::str(candidate.candidate_id.clone()))
                                .set("base_version", u64_json(candidate.base_version))
                                .set("model_digest", Json::str(candidate.model_digest.clone()))
                                .set("batch_digest", Json::str(candidate.batch_digest.clone()))
                                .set("samples", u64_json(candidate.samples))
                        }),
                )
                .set(
                    "consumed_through",
                    u64_json(self.async_state.consumed_through),
                )
                .set("boundary", u64_json(self.async_state.boundary)),
        )
    }

    fn confirm_adoption(
        &mut self,
        adoption_id: &str,
        confirmed_input_cursor: u64,
        checkpoint_generation: u64,
    ) -> Result<()> {
        if !self.async_impl {
            return Ok(());
        }
        let Some(adoption) = self.async_state.adoption.as_mut() else {
            self.async_state.stale_confirmations =
                self.async_state.stale_confirmations.saturating_add(1);
            return Ok(());
        };
        let matches_bound_fact = adoption.adoption_id.as_deref() == Some(adoption_id)
            && adoption.scope.is_some()
            && adoption.adoption_cursor.is_some_and(|cursor| confirmed_input_cursor > cursor)
            && adoption.payload_generation.is_some_and(|generation| checkpoint_generation > generation);
        if !matches_bound_fact {
            self.async_state.stale_confirmations =
                self.async_state.stale_confirmations.saturating_add(1);
            return Ok(());
        }
        if adoption.confirmed {
            // The first numbered confirmation fixes D. A duplicate can only
            // advance the verified checkpoint generation.
            adoption.confirmed_generation = Some(adoption.confirmed_generation.map_or(
                checkpoint_generation,
                |current| current.max(checkpoint_generation),
            ));
            return Ok(());
        }
        adoption.confirmed = true;
        adoption.confirmed_input_cursor = Some(confirmed_input_cursor);
        adoption.confirmed_generation = Some(checkpoint_generation);
        Ok(())
    }
}

impl CalculationComponent for Learner {
    fn instance_id(&self) -> &str {
        &self.id
    }

    fn descriptor(&self) -> &ComponentDescriptor {
        &self.descriptor
    }

    fn bind_sources(&mut self, sources: &BTreeMap<String, SourceBinding>) {
        let delta = |alias: &str| sources.get(alias).is_some_and(|s| s.channel == ChannelKind::BookDelta);
        self.legacy_delta_inputs = delta(&self.sample.alias) || delta(&self.label.alias)
            || self.features.iter().any(|input| match input {
                InputSource::SourceField { alias, .. } => delta(alias),
                InputSource::Upstream { .. } => sources.values().any(|s| s.channel == ChannelKind::BookDelta),
            });
        self.source_ages = sources
            .iter()
            .map(|(alias, binding)| (alias.clone(), binding.freshness_ns))
            .collect();
    }

    fn bind_clocked_inputs(&mut self, inputs: BTreeSet<String>) {
        self.clocked_inputs = inputs;
    }

    fn set_deterministic_replay(&mut self, enabled: bool) {
        self.deterministic = enabled;
    }

    fn managed_learning(&self) -> Option<&dyn ManagedLearning> { Some(self) }

    fn managed_learning_mut(&mut self) -> Option<&mut dyn ManagedLearning> { Some(self) }

    fn set_dependency_blocked(&mut self, blocked: bool) {
        if blocked != self.state.blocked {
            self.state.blocked = blocked;
            if blocked {
                self.break_continuity();
            }
            self.commit(Digest::of(&[u8::from(blocked)]));
        }
    }

    fn asynchronous_checkpoint(&self) -> bool {
        true
    }

    fn update(&mut self, input: &ComponentInput<'_>) -> Result<ComponentValue> {
        let event = input.event;
        let alias = &event.binding.alias;
        let occurrence = Digest::of_json(&Json::array(vec![
            Json::str(alias),
            Json::str(event.logical_occurrence()),
        ]))
        .hex();
        if self.state.cursors.get(alias).is_some_and(|cursor| {
            (event.source_generation, event.source_sequence) <= (cursor.generation, cursor.sequence)
        }) || self.state.seen.contains(&occurrence)
        {
            return Ok(self.value(event));
        }
        // The factory is also used to estimate an unapproved manifest. Generate
        // the projection only when the installed plan actually receives an input.
        if self.config.rff > 0 && self.state.projection.is_empty() {
            let mut rng = Rng(self.state.rng);
            self.state.projection = Arc::new(Projection::new(&self.config, &mut rng)?);
            self.state.rng = rng.0;
        }
        if self.state.seen.len() == SEEN {
            self.state.seen.pop_front();
        }
        self.state.seen.push_back(occurrence);
        if let Err(error) = self.step(input) {
            self.state.numeric_errors += 1;
            let detail = error.to_string();
            self.state.last_error = Some(detail.clone());
            self.output = Some(ComponentValue::invalid(event, &detail));
        }
        if let Some(output) = &mut self.output {
            output.unit = self.descriptor.output_unit;
        }
        self.commit(event.digest());
        Ok(self.value(event))
    }

    fn decision_state(&self) -> Json {
        if self.async_impl {
            // Version 2 decision identity includes the ordered adoption/confirmation
            // state so a replay of the same ordered facts reproduces the same
            // decision digest and NO_ORDER boundary.
            return Json::object()
                .set("schema", Json::str(ASYNC_SCHEMA))
                .set("event_chain", Json::str(self.chain.hex()))
                .set(
                    "consumed_through",
                    u64_json(self.async_state.consumed_through),
                )
                .set(
                    "adoption",
                    self.async_state
                        .adoption
                        .as_ref()
                        .map_or(Json::Null, AdoptionRecord::to_json),
                );
        }
        Json::object()
            .set("schema", Json::str(SCHEMA))
            .set("event_chain", Json::str(self.chain.hex()))
    }

    fn snapshot(&self) -> Json {
        if self.async_impl {
            return self.snapshot_v2();
        }
        self.checkpoint_header().set("checkpoint", Json::str(serde_json::to_string(&self.state)
            .expect("validated learning checkpoint serialization")))
    }

    fn freeze_snapshot(&self) -> FrozenJson {
        if self.async_impl {
            return self.freeze_snapshot_v2();
        }
        let header = self.checkpoint_header();
        // Model weights, optimizer state, projection and frozen training job share
        // immutable Arc ownership. Mutable sample/label windows are typed copies.
        let state = self.state.clone();
        FrozenJson::new(move || header.clone().set("checkpoint", Json::str(serde_json::to_string(&state)
            .expect("validated learning checkpoint serialization"))))
    }

    fn restore(&mut self, snapshot: &Json) -> Result<()> {
        if self.async_impl {
            return self.restore_v2(snapshot);
        }
        let schema = snapshot.str_field("schema")?;
        if schema == LEGACY_SCHEMA && self.legacy_delta_inputs {
            return Err(model_error("legacy checkpoint can include sparse book training inputs; replay the source history"));
        }
        if !matches!(schema, SCHEMA | LEGACY_SCHEMA)
            || snapshot.str_field("identity")? != self.identity.hex()
        {
            return Err(model_error(
                "checkpoint schema or component configuration does not match",
            ));
        }
        let state: Stored = serde_json::from_str(snapshot.str_field("checkpoint")?)
            .map_err(|error| model_error(format!("invalid learning checkpoint: {error}")))?;
        let chain = Digest::parse_hex(snapshot.str_field("event_chain")?)?;
        let mut output = match snapshot.get("value") {
            Some(Json::Null) => None,
            Some(value) => Some(ComponentValue::from_json(value)?),
            None => return Err(model_error("checkpoint has no value field")),
        };
        if let Some(value) = &mut output {
            if schema == LEGACY_SCHEMA {
                if value.unit != ComponentUnit::Ratio {
                    return Err(model_error("invalid legacy prediction unit"));
                }
                value.unit = self.descriptor.output_unit;
            }
        }
        let valid = self.valid_stored(&state, &output);
        if !valid {
            return Err(model_error(
                "checkpoint dimensions, numbers or model identity are invalid",
            ));
        }
        if chain == self.chain && snapshot == &self.snapshot() {
            // Paper-style replay can snapshot and restore the same instance every decision.
            // Leave in-progress work attached when the complete state is already identical.
            return Ok(());
        }
        let inference = match state.model.as_ref() {
            Some(model) => {
                let device = graph::device(self.config.backend).map_err(|error| {
                    model_error(format!("restore backend unavailable: {error}"))
                })?;
                Some(
                    Inference::new(&self.config, model, &state.projection, device)
                        .map_err(|error| model_error(format!("restore model failed: {error}")))?,
                )
            }
            None => None,
        };
        if let Some(thread) = self.thread.take() {
            // Restore is a management/replay boundary. Finish old work before replacing it.
            let _ = thread.join();
        }
        self.inference = inference;
        self.state = state;
        self.output = output;
        self.chain = chain;
        Ok(())
    }

    fn restored_output(&self) -> Option<&Option<ComponentValue>> {
        Some(&self.output)
    }

    fn diagnostics(&self) -> Option<Json> {
        let number = |value: u64| Json::int(value.min(i64::MAX as u64) as i64);
        let component = if self.async_impl {
            ASYNC_COMPONENT
        } else {
            "online.candle@1"
        };
        let mut report = Json::object()
                .set("component", Json::str(component))
                .set("output_unit", Json::str(self.descriptor.output_unit.as_str()))
                .set("candle_version", Json::str("0.11.1"))
                .set("backend", Json::str(self.config.backend.name()))
                .set(
                    "training",
                    Json::str(match self.config.training {
                        Training::Online => "online",
                        Training::Window => "window",
                    }),
                )
                .set("deterministic_replay", Json::Bool(self.deterministic))
                .set("model_version", number(self.state.version))
                .set("model_digest", Json::str(&self.state.model_digest))
                .set(
                    "optimizer_step",
                    number(
                        self.state
                            .model
                            .as_ref()
                            .map_or(0, |model| model.optimizer_step),
                    ),
                )
                .set("samples", number(self.state.samples))
                .set("visible_labels", number(self.state.labels))
                .set("label_rows_trained", number(self.state.trained_labels))
                .set("pending_labels", number(self.state.pending.len() as u64))
                .set("dropped_pending", number(self.state.dropped_pending))
                .set("dropped_rows", number(self.state.dropped_rows))
                .set("quality_resets", number(self.state.quality_resets))
                .set("numeric_errors", number(self.state.numeric_errors))
                .set(
                    "last_error",
                    self.state.last_error.as_ref().map_or(Json::Null, Json::str),
                )
                .set(
                    "min_label_delay_ns",
                    self.state.label_delay_min_ns.map_or(Json::Null, Json::int),
                )
                .set(
                    "max_label_delay_ns",
                    self.state.label_delay_max_ns.map_or(Json::Null, Json::int),
                )
                .set("background_pending", Json::Bool(self.state.job.is_some()))
                .set(
                    "last_loss",
                    self.metrics
                        .loss
                        .map_or(Json::Null, |loss| Json::str(loss.to_string())),
                )
                .set(
                    "last_fit_layers_changed",
                    Json::array(
                        self.metrics
                            .layer_changed
                            .iter()
                            .map(|changed| Json::Bool(*changed))
                            .collect(),
                    ),
                )
                .set("fit_count_this_process", number(self.metrics.fit_count))
                .set("fit_total_wall_ns", number(self.metrics.fit_total_ns))
                .set("fit_max_wall_ns", number(self.metrics.fit_max_ns))
                .set(
                    "inferences_this_process",
                    number(self.metrics.inference_count),
                )
                .set(
                    "inference_total_wall_ns",
                    number(self.metrics.inference_total_ns),
                )
                .set(
                    "inference_max_wall_ns",
                    number(self.metrics.inference_max_ns),
                );
        if self.async_impl {
            report = self.async_diagnostics(report);
        }
        Some(report)
    }
}

#[cfg(test)]
mod tests;
