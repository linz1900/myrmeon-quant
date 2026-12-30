use super::{model_error, Backend, MAX_FEATURES};
use crate::error::{EconError, Result};
use crate::json::Json;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Activation {
    Linear,
    Relu,
    Tanh,
    Sigmoid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Loss {
    Mse,
    Huber,
    BinaryCrossEntropy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Optimizer {
    Sgd,
    AdamW,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Initialization {
    Zero,
    Xavier,
    He,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Label {
    Value,
    Difference,
    Return,
    Direction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Training {
    Online,
    Window,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Horizon {
    Events(u64),
    Time(i64),
}

/// Deterministic, per-instance fit fault control. Unit tests that need to block
/// or fail the existing trainer attach one of these to the exact component
/// instance under test, so parallel tests and other components never observe
/// the fault. Compiled out of production builds.
#[cfg(test)]
#[derive(Debug)]
pub(super) struct TestFitControl {
    block_from_call: u64,
    block_ms: u64,
    fail_from_call: u64,
    fail_until_call: u64,
    pub calls: std::sync::atomic::AtomicU64,
    hold: Option<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

#[cfg(test)]
impl TestFitControl {
    pub fn block_then_pass(block_from_call: u64, block_ms: u64) -> Self {
        Self {
            block_from_call,
            block_ms,
            hold: None,
            fail_from_call: u64::MAX,
            fail_until_call: u64::MAX,
            calls: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub fn fail_first(fail_count: u64) -> Self {
        Self {
            block_from_call: u64::MAX,
            block_ms: 0,
            fail_from_call: 0,
            fail_until_call: fail_count,
            hold: None,
            calls: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Fail fit calls in `[from, until)` while every other call succeeds.
    pub fn fail_between(from: u64, until: u64) -> Self {
        Self {
            block_from_call: u64::MAX,
            block_ms: 0,
            fail_from_call: from,
            fail_until_call: until,
            hold: None,
            calls: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub fn hold_second() -> Self {
        Self {
            hold: Some((std::sync::Mutex::new(false), std::sync::Condvar::new())),
            ..Self::block_then_pass(u64::MAX, 0)
        }
    }

    pub fn release(&self) {
        let (released, wake) = self.hold.as_ref().expect("no pending test barrier");
        *released.lock().unwrap() = true;
        wake.notify_all();
    }

    /// Returns true when this fit invocation must fail after any configured block.
    pub fn enter(&self) -> bool {
        let call = self
            .calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let (1, Some((released, wake))) = (call, &self.hold) {
            let (flag, _) = wake.wait_timeout_while(
                released.lock().unwrap(), std::time::Duration::from_secs(5), |flag| !*flag,
            ).unwrap();
            assert!(*flag, "second fit was never released");
        }
        if call >= self.block_from_call && self.block_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(self.block_ms));
        }
        call >= self.fail_from_call && call < self.fail_until_call
    }
}

#[derive(Clone)]
pub(super) struct Config {
    pub features: usize,
    pub layers: Vec<(usize, Activation)>,
    pub output: Activation,
    pub loss: Loss,
    pub huber_delta: f64,
    pub optimizer: Optimizer,
    pub momentum: f64,
    pub beta1: f64,
    pub beta2: f64,
    pub epsilon: f64,
    pub weight_decay: f64,
    pub learning_rate: f64,
    pub learning_rate_decay: f64,
    pub l1: f64,
    pub l2: f64,
    pub initialization: Initialization,
    pub seed: u64,
    pub rff: usize,
    pub gamma: f64,
    pub standardize: bool,
    pub label: Label,
    pub horizon: Horizon,
    pub max_source_age_ns: i64,
    pub training: Training,
    pub batch: usize,
    pub min_samples: usize,
    pub every_samples: u64,
    pub every_events: u64,
    pub every_ns: i64,
    pub window: usize,
    pub pending: usize,
    pub epochs: usize,
    pub forgetting: f64,
    pub backend: Backend,
    #[cfg(test)]
    pub test_fit: Option<std::sync::Arc<TestFitControl>>,
}

fn opt_enum<T: Copy>(value: &Json, key: &str, default: T, options: &[(&str, T)]) -> Result<T> {
    match value.get(key) {
        None => Ok(default),
        Some(raw) => options
            .iter()
            .find_map(|(name, setting)| (raw.as_str() == Some(name)).then_some(*setting))
            .ok_or_else(|| model_error(format!("unsupported parameter {key}"))),
    }
}

fn integer(value: &Json, key: &str, default: i64, min: i64, max: i64) -> Result<i64> {
    let raw = match value.get(key) {
        None => Some(default),
        Some(raw) => raw.as_i64(),
    };
    raw.filter(|n| (min..=max).contains(n))
        .ok_or_else(|| model_error(format!("{key} must be an integer in {min}..={max}")))
}

fn size(value: &Json, key: &str, default: i64) -> Result<usize> {
    usize::try_from(integer(value, key, default, 1, i64::MAX)?)
        .map_err(|_| model_error(format!("{key} does not fit this platform")))
}

pub(super) fn representable_f32(value: f64) -> bool {
    (value as f32).is_finite() && (value == 0.0 || value as f32 != 0.0)
}

pub(super) fn decay_factor(rate: f64, weight_decay: f64) -> Option<f64> {
    let factor = 1.0 - rate * weight_decay;
    (representable_f32(factor) && (rate == 0.0 || weight_decay == 0.0 || factor as f32 != 1.0)).then_some(factor)
}

#[derive(Clone, Copy)]
enum DecimalDomain {
    PositiveTensor,
    NonnegativeTensor,
    NonnegativeHost,
    Momentum,
    AdamBeta,
    Forgetting,
    RffGamma,
    HalfPenalty,
}

// At one the forgetting and momentum operators change between decay,
// persistence and amplification. A spelling rounded to one by the f64 parser
// must not silently select a different mode.
fn literal_is_one(mantissa: &str, exponent: &str) -> bool {
    let mantissa = mantissa.strip_prefix('+').unwrap_or(mantissa);
    let whole = mantissa.split('.').next().unwrap_or("");
    let mut digits = mantissa.bytes().filter(|b| *b != b'.').enumerate();
    let Some((position, b'1')) = digits.find(|(_, digit)| *digit != b'0') else { return false; };
    let Some(power) = exponent.parse::<i64>().ok() else { return false; };
    digits.all(|(_, digit)| digit == b'0') && (whole.len() as i64).checked_add(power) == Some(position as i64 + 1)
}

fn decimal(value: &Json, key: &str, default: f64, domain: DecimalDomain) -> Result<f64> {
    let raw = match value.get(key) {
        None => Some(default),
        Some(Json::Int(n)) => Some(*n as f64),
        Some(Json::Str(text)) => text.parse::<f64>().ok().filter(|n| {
            let (mantissa, exponent) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
            (*n != 0.0 || !mantissa.bytes().any(|digit| matches!(digit, b'1'..=b'9')))
                && (*n != 1.0 || !matches!(domain, DecimalDomain::Momentum | DecimalDomain::Forgetting)
                    || literal_is_one(mantissa, exponent))
        }),
        _ => None,
    };
    raw.filter(|&n| n.is_finite() && n >= 0.0 && match domain {
        DecimalDomain::PositiveTensor => n > 0.0 && representable_f32(n),
        DecimalDomain::NonnegativeTensor => representable_f32(n),
        DecimalDomain::NonnegativeHost => true,
        DecimalDomain::Momentum => representable_f32(n) && (n == 1.0 || n as f32 != 1.0),
        DecimalDomain::AdamBeta => representable_f32(n) && (n as f32) < 1.0,
        DecimalDomain::Forgetting => n <= 1.0 && representable_f32(n),
        DecimalDomain::RffGamma => representable_f32((2.0 * n).sqrt()),
        DecimalDomain::HalfPenalty => n == 0.0 || ((n * 0.5) as f32 > 0.0 && representable_f32(n * 0.5)),
    }).ok_or_else(|| model_error(format!("{key} is outside the operator's numeric domain or precision")))
}

const ACTIVATIONS: &[(&str, Activation)] = &[
    ("linear", Activation::Linear),
    ("relu", Activation::Relu),
    ("tanh", Activation::Tanh),
    ("sigmoid", Activation::Sigmoid),
];

impl Config {
    pub fn parse(value: &Json, features: usize) -> Result<Self> {
        const KEYS: &[&str] = &[
            "layers",
            "output",
            "loss",
            "huber_delta",
            "optimizer",
            "momentum",
            "beta1",
            "beta2",
            "epsilon",
            "weight_decay",
            "learning_rate",
            "learning_rate_decay",
            "l1",
            "l2",
            "initialization",
            "seed",
            "rff_features",
            "rff_gamma",
            "standardize",
            "label",
            "horizon_events",
            "horizon_ns",
            "max_source_age_ns",
            "training",
            "batch_size",
            "min_samples",
            "train_every_samples",
            "train_every_events",
            "train_every_ns",
            "window_size",
            "pending_limit",
            "epochs",
            "forgetting",
            "backend",
            "deterministic_worker_recovery",
        ];
        let object = value
            .as_object()
            .ok_or_else(|| model_error("parameters must be an object"))?;
        for key in object.keys() {
            if !KEYS.contains(&key.as_str()) {
                return Err(model_error(format!("unknown parameter {key}")));
            }
        }
        if let Some(recovery) = object.get("deterministic_worker_recovery") {
            if recovery.as_bool().is_none() ||
                recovery.as_bool() == Some(true) && object.get("backend").and_then(Json::as_str) == Some("cuda")
            {
                return Err(model_error("deterministic_worker_recovery requires a boolean and a CPU backend"));
            }
        }
        if !(1..=MAX_FEATURES).contains(&features) {
            return Err(model_error(
                "one to eight contiguous feature ports are required",
            ));
        }
        let mut layers = Vec::new();
        if let Some(raw) = value.get("layers") {
            let list = raw
                .as_array()
                .ok_or_else(|| model_error("layers must be an array"))?;
            for layer in list {
                let object = layer
                    .as_object()
                    .ok_or_else(|| model_error("layer must be an object"))?;
                if !object.contains_key("width")
                    || object
                        .keys()
                        .any(|key| key != "width" && key != "activation")
                {
                    return Err(model_error(
                        "each layer requires width and accepts activation",
                    ));
                }
                layers.push((
                    size(layer, "width", 0)?,
                    opt_enum(layer, "activation", Activation::Relu, ACTIVATIONS)?,
                ));
            }
        }
        let output = opt_enum(value, "output", Activation::Linear, ACTIVATIONS)?;
        let loss = opt_enum(
            value,
            "loss",
            Loss::Mse,
            &[
                ("mse", Loss::Mse),
                ("huber", Loss::Huber),
                ("bce", Loss::BinaryCrossEntropy),
            ],
        )?;
        let optimizer = opt_enum(
            value,
            "optimizer",
            Optimizer::Sgd,
            &[("sgd", Optimizer::Sgd), ("adamw", Optimizer::AdamW)],
        )?;
        let initialization = opt_enum(
            value,
            "initialization",
            Initialization::Xavier,
            &[
                ("zero", Initialization::Zero),
                ("xavier_uniform", Initialization::Xavier),
                ("he_uniform", Initialization::He),
            ],
        )?;
        let label = opt_enum(
            value,
            "label",
            Label::Return,
            &[
                ("value", Label::Value),
                ("difference", Label::Difference),
                ("return", Label::Return),
                ("direction", Label::Direction),
            ],
        )?;
        let horizon = match (value.get("horizon_events"), value.get("horizon_ns")) {
            (Some(_), Some(_)) => return Err(model_error("choose one prediction horizon")),
            (_, Some(_)) => Horizon::Time(integer(value, "horizon_ns", 0, 1, i64::MAX)?),
            _ => Horizon::Events(integer(value, "horizon_events", 1, 1, i64::MAX)? as u64),
        };
        let training = opt_enum(
            value,
            "training",
            Training::Online,
            &[("online", Training::Online), ("window", Training::Window)],
        )?;
        let backend = opt_enum(
            value,
            "backend",
            Backend::Cpu,
            &[("cpu", Backend::Cpu), ("cuda", Backend::Cuda)],
        )?;
        if backend == Backend::Cuda && !cfg!(feature = "candle-cuda") {
            return Err(EconError::Unsupported(
                "Candle CUDA was not enabled in this build",
            ));
        }
        let standardize = match value.get("standardize") {
            None => true,
            Some(Json::Bool(enabled)) => *enabled,
            Some(_) => return Err(model_error("standardize must be a boolean")),
        };
        let batch = size(value, "batch_size", 1)?;
        let window = size(value, "window_size", 128)?;
        let min_samples = integer(value, "min_samples", batch as i64, 1, window as i64)? as usize;
        let every_samples = integer(
            value,
            "train_every_samples",
            if value.get("train_every_events").is_some() || value.get("train_every_ns").is_some() {
                0
            } else {
                batch as i64
            },
            0,
            i64::MAX,
        )? as u64;
        let every_events = integer(value, "train_every_events", 0, 0, i64::MAX)? as u64;
        let every_ns = integer(value, "train_every_ns", 0, 0, i64::MAX)?;
        let epochs = size(value, "epochs", 1)?;
        let momentum = decimal(value, "momentum", 0.0, DecimalDomain::Momentum)?;
        let weight_decay = decimal(value, "weight_decay", 0.0, DecimalDomain::NonnegativeHost)?;
        let learning_rate = decimal(value, "learning_rate", 0.01, DecimalDomain::NonnegativeTensor)?;
        if batch > window || (training == Training::Online && (epochs != 1 || min_samples > batch))
        {
            return Err(model_error(
                "online training needs one epoch and min_samples <= batch_size <= window_size",
            ));
        }
        if every_samples == 0 && every_events == 0 && every_ns == 0 {
            return Err(model_error(
                "at least one training threshold must be active",
            ));
        }
        if (optimizer == Optimizer::AdamW && momentum != 0.0)
            || (optimizer == Optimizer::Sgd && weight_decay != 0.0)
            || decay_factor(learning_rate, weight_decay).is_none()
        {
            return Err(model_error(
                "invalid optimizer momentum or decoupled weight decay",
            ));
        }
        if !layers.is_empty() && initialization == Initialization::Zero {
            return Err(model_error("zero initialization requires no hidden layers"));
        }
        if loss == Loss::BinaryCrossEntropy
            && (output != Activation::Sigmoid || label != Label::Direction)
        {
            return Err(model_error(
                "bce requires sigmoid output and direction labels",
            ));
        }
        let pending = size(value, "pending_limit", 128)?;
        if matches!(horizon, Horizon::Events(n) if n > pending as u64) {
            return Err(model_error(
                "pending_limit must hold the prediction horizon",
            ));
        }

        Ok(Self {
            features,
            layers,
            output,
            loss,
            huber_delta: decimal(value, "huber_delta", 1.0, DecimalDomain::PositiveTensor)?,
            optimizer,
            momentum,
            beta1: decimal(value, "beta1", 0.9, DecimalDomain::AdamBeta)?,
            beta2: decimal(value, "beta2", 0.999, DecimalDomain::AdamBeta)?,
            epsilon: decimal(value, "epsilon", 1e-8, DecimalDomain::PositiveTensor)?,
            weight_decay,
            learning_rate,
            learning_rate_decay: decimal(value, "learning_rate_decay", 0.0, DecimalDomain::NonnegativeHost)?,
            l1: decimal(value, "l1", 0.0, DecimalDomain::NonnegativeTensor)?,
            l2: decimal(value, "l2", 0.0, DecimalDomain::HalfPenalty)?,
            initialization,
            seed: integer(value, "seed", 1, 0, i64::MAX)? as u64,
            rff: usize::try_from(integer(value, "rff_features", 0, 0, i64::MAX)?)
                .map_err(|_| model_error("rff_features does not fit this platform"))?,
            gamma: decimal(value, "rff_gamma", 1.0, DecimalDomain::RffGamma)?,
            standardize,
            label,
            horizon,
            max_source_age_ns: integer(value, "max_source_age_ns", 0, 0, i64::MAX)?,
            training,
            batch,
            min_samples,
            every_samples,
            every_events,
            every_ns,
            window,
            pending,
            epochs,
            forgetting: decimal(value, "forgetting", 1.0, DecimalDomain::Forgetting)?,
            backend,
            #[cfg(test)]
            test_fit: None,
        })
    }

    pub fn dimensions(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        std::iter::once(if self.rff == 0 {
            self.features
        } else {
            self.rff
        })
        .chain(self.layers.iter().map(|(width, _)| *width))
        .zip(self.layers.iter().map(|(width, _)| *width).chain([1]))
    }

    pub fn bounds(&self) -> Result<(u64, u64)> {
        // Check before allocating tensors. Estimates must fit both addressable
        // storage and the signed resource counters used by the manifest wire format.
        let estimate = || -> Option<(usize, usize)> {
            let weights = self.dimensions().try_fold(0usize, |total, (input, output)| {
                total.checked_add(input.checked_add(1)?.checked_mul(output)?)
            })?;
            let row = 64 + 21 * self.features;
            let projection = self.rff.checked_mul(self.features.checked_add(1)?)?;
            // Account for live windows and up to three frozen images (in-flight,
            // pending and replacement being installed). Jobs/weights share immutable
            // versions, but different generations may coexist. This is a conservative
            // declaration estimate, not a measured allocator/GPU RSS guarantee.
            let rows = match self.training {
                Training::Window => self.window.checked_mul(8)?,
                Training::Online => self.window.checked_mul(4)?.checked_add(self.batch)?,
            }.checked_add(self.pending.checked_mul(4)?)?;
            let input_width = self.features.max(self.rff);
            let activations = self.dimensions().try_fold(input_width, |n, (_, width)| n.checked_add(width))?;
            let scratch = self.batch.checked_mul(activations)?.checked_mul(16)?;
            let state = weights.checked_mul(128)?.checked_add(48_000)?.checked_add(projection.checked_mul(21)?)?
                .checked_add(row.checked_mul(rows)?)?.checked_add(scratch)?;
            let fitted = match self.training {
                Training::Online => self.batch,
                Training::Window => self.window.checked_mul(self.epochs)?,
            };
            let operations = weights.checked_add(projection)?.checked_add(self.features)?;
            let work = operations.checked_mul(fitted.checked_mul(12)?.checked_add(1)?)?;
            Some((state, work))
        };
        let (state, work) = estimate().filter(|(state, work)|
            i64::try_from(*state).is_ok() && i64::try_from(*work).is_ok())
            .ok_or_else(|| model_error("model shape or training window exceeds representable resource limits"))?;
        Ok((state as u64, work as u64))
    }

    /// Declared resource bounds for the async background-trainer semantic
    /// version (`online.candle@2`).
    ///
    /// V2 keeps the visible model usable while one full immutable candidate
    /// payload may coexist: the trained model copy, the frozen bounded sample
    /// batch with its unique row identities, the adoption record and the
    /// version-3 state header. The persistence ceiling is enforced by the
    /// Worker's bounded state parser; a shape that cannot be represented raises
    /// the explicit `ASYNC_ADOPTION_STATE_BUDGET` rejection instead of being
    /// silently inflated.
    pub fn bounds_async(&self) -> Result<(u64, u64)> {
        let (state, work) = self.bounds()?;
        let candidate = (|| -> Option<u64> {
            let weights = self.dimensions().try_fold(0u64, |total, (input, output)| {
                total.checked_add((input as u64).checked_add(1)?.checked_mul(output as u64)?)
            })?;
            let row = 64u64.checked_add(21u64.checked_mul(self.features as u64)?)?;
            let frozen_batch = (self.batch as u64).checked_mul(row)?;
            weights
                .checked_mul(128)?
                .checked_add(frozen_batch)?
                .checked_add(8_192)
        })();
        let state = candidate
            .and_then(|extra| state.checked_add(extra))
            .filter(|state| i64::try_from(*state).is_ok())
            .ok_or_else(|| {
                model_error(
                    "ASYNC_ADOPTION_STATE_BUDGET: async candidate payload and frozen sample batch exceed the representable persisted state budget",
                )
            })?;
        Ok((state, work))
    }
}
