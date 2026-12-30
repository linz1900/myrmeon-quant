//! Independent strategy Worker process.
//!
//! Two execution paths share this process and the same declared decision flow:
//!
//! * `engine = legacy` (the historical `program` + `fast_period`/`slow_period` config):
//!   the explicit legacy fixed dual-EMA engine, kept only for existing artifacts;
//! * `engine = component-plan` (`source_bindings` + `component_plan` in the config, or a
//!   version 2 `manifest`): the agent-driven component plan runtime. Only declared
//!   components run, only on declared channels, and a step that does not hit a declared
//!   decision channel produces no proposal at all.
//!
//! Market input / hot-path rules (MC/1 D02, D12):
//!
//! * an independent socket reader feeds a bounded FIFO. A saturated local queue
//!   backpressures this socket reader while preserving every frame and its position;
//! * every declared typed event is applied to the declared components **before** any
//!   decision/send consideration. An expired opportunity, an unavailable fund, a rate
//!   limit or a Journal backlog never skips independent component calculation: those are
//!   send-boundary facts owned by the service/Gateway, not market-data facts;
//! * decision logs and state snapshots are written by an independent bounded background
//!   writer; a slow disk never blocks market processing and drops are counted, not waited
//!   on. No synchronous WAL is introduced;
//! * private-state restore is never a silent `cursor = 0` fallback. It reports
//!   `EQUIVALENT_RESTORE`, `APPROVED_REINITIALIZATION` or `UNRECOVERABLE` with the real
//!   accepted cursor read from the snapshot itself;
//! * an optional env-gated JSONL trace (`MYRMEON_TRACE_DIR`) records per-step component values
//!   and intents for the joint Paper-vs-Backtest validation. It is diagnostics, never
//!   economic data, and uses a bounded background writer with counted drops.

use crate::jsonutil;
use crate::protocol;
use crate::recovery;
use myrmeon_core::component::{CalculationPlan, ComponentLimits, ComponentValue, InputSource, ManagedAdoptionProtocol};
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::{DecisionProposal, DecisionReceipt, Disposition, ExactCutRef, MarketCut};
use myrmeon_core::fixed::Cash;
use myrmeon_core::ids::{
    ChannelId, DecisionKey, DecisionSlot, Digest, LogicalRunId, Mode, Product, ScopeId, StrategyId,
    TriggerKey,
};
use myrmeon_core::json::Json;
use myrmeon_core::market::{
    ChannelKind, NormalizedMarketEvent, QualityStatus, SourceBinding,
};
use myrmeon_core::strategy::{
    cut_events, AccountView, ComponentPlanEngine, ExecutionScope, Expr, NativeProgramEngine,
    Operand, Program, StrategyEngine, StrategyInput, StrategyManifest, TruthValue, WorkerState,
};
use myrmeon_core::time::{LogicalClock, LogicalTime, TimelineId};
use myrmeon_platform::clock::boot_namespace;
use myrmeon_platform::ipc::{handshake_client, read_frame, set_timeouts, write_frame, write_frame_to, PeerRole};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
pub mod paused;
#[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
pub mod held_rejection;
pub mod covered;
pub(crate) mod reviewed_events;
pub mod fill_history;
pub(crate) mod receipts;
#[cfg(all(test, feature = "paper-fee-fixtures"))]
mod suffix_review;
#[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
mod paused_batch;
#[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
pub(crate) mod managed_observer;
#[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
pub(crate) mod paused_fills;

/// Environment variable that enables the optional diagnostics JSONL trace.
pub const TRACE_ENV: &str = crate::product_env::TRACE_DIR;
/// Worker trace file name inside `MYRMEON_TRACE_DIR` (shared with the replay-paper agent).
pub const TRACE_FILE: &str = "worker-trace.jsonl";
/// Bounded trace queue: diagnostics may drop (and count) but never block the hot path.
const TRACE_QUEUE: usize = 8192;

#[derive(Debug, Clone)]
pub struct WorkerConfig {
    pub service_addr: String,
    pub token: String,
    pub boot_file: PathBuf,
    pub strategy_id: String,
    pub venue: String,
    pub instrument: String,
    pub manifest: StrategyManifest,
    pub program: Program,
    /// Required for the legacy fixed-EMA engine only.
    pub fast_period: Option<i64>,
    pub slow_period: Option<i64>,
    pub logical_run: String,
    pub mode: Mode,
    pub state_path: PathBuf,
    pub log_path: PathBuf,
    pub ready_file: PathBuf,
    pub report_path: Option<PathBuf>,
    /// Explicit component plan runtime selection.
    pub component_plan: Option<CalculationPlan>,
    pub source_bindings: Vec<SourceBinding>,
    pub decision_triggers: Vec<ChannelKind>,
    pub product: Product,
    pub authorized_capabilities: Vec<String>,
    pub engine_mode: String,
    /// When true a worker that cannot prove a real restore of its private state must not
    /// start trading at all (fail-closed); a missing/unreadable snapshot is UNRECOVERABLE
    /// unless an approved reinitialization is configured.
    pub require_restore: bool,
    /// Approved reinitialization reference. Absent means reinitialization of private state
    /// is not approved (only an explicit first start with no snapshot is allowed).
    pub reinitialize_approval: Option<String>,
    /// Free-form reason carried with an approved reinitialization (evidence/report only).
    pub reinitialize_reason: String,
    /// Market-workspace configured schedule boundary offset (ns) used when a typed relay
    /// frame carries no exact cut boundary. Declared through `market_policy.cut_deadline_ns`;
    /// legacy/frozen configs without it keep the historical 5s so experiment identities are
    /// unchanged. This is frozen cut identity, never the per-strategy order deadline.
    pub cut_deadline_ns: i64,
}

impl WorkerConfig {
    pub fn load(path: &Path) -> Result<WorkerConfig> {
        Self::from_document(jsonutil::load(path)?)
    }

    fn from_document(value: Json) -> Result<WorkerConfig> {
        let strategy_id = jsonutil::string(&value, "strategy_id")?;
        let manifest = match value.get("manifest") {
            Some(Json::Str(path)) => {
                StrategyManifest::from_json(&jsonutil::load(Path::new(path))?)?
            }
            Some(inline) => StrategyManifest::from_json(inline)?,
            None => StrategyManifest::with_defaults(&strategy_id)?,
        };
        manifest.check_service_eligibility()?;
        let component_plan = match value.get("component_plan") {
            Some(Json::Null) | None => match manifest.calculation_plan.as_ref() {
                Some(plan) => Some(plan.clone()),
                None => None,
            },
            Some(plan) => Some(CalculationPlan::from_json(plan)?),
        };
        let source_bindings = match value.get("source_bindings") {
            Some(Json::Array(items)) => items
                .iter()
                .map(SourceBinding::from_json)
                .collect::<Result<Vec<_>>>()?,
            Some(Json::Null) | None => manifest.source_bindings.clone(),
            Some(_) => {
                return Err(EconError::InvalidJson(
                    "source_bindings must be an array".into(),
                ))
            }
        };
        let decision_triggers = match value.get("decision_triggers") {
            Some(Json::Array(items)) => items
                .iter()
                .map(|item| {
                    item.as_str()
                        .ok_or_else(|| EconError::InvalidJson("trigger is not a string".into()))
                        .and_then(ChannelKind::parse)
                })
                .collect::<Result<Vec<_>>>()?,
            Some(Json::Null) | None => manifest.decision_triggers.clone(),
            Some(_) => {
                return Err(EconError::InvalidJson(
                    "decision_triggers must be an array".into(),
                ))
            }
        };
        let product = Product::parse(value.config_str("product")?.unwrap_or("SPOT"))?;
        let mut authorized_capabilities = match value.get("authorized_capabilities") {
            Some(Json::Array(items)) => items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| EconError::InvalidJson("capability is not a string".into()))
                })
                .collect::<Result<Vec<_>>>()?,
            Some(Json::Null) | None => manifest.authorized_capabilities.clone(),
            Some(_) => {
                return Err(EconError::InvalidJson(
                    "authorized_capabilities must be an array".into(),
                ))
            }
        };
        if authorized_capabilities.is_empty() {
            authorized_capabilities.push("READ_MARKET".into());
        }
        let explicit_engine = value.config_str("engine")?.map(str::to_string);
        let engine_mode = match explicit_engine.as_deref() {
            Some("legacy") | Some("legacy_n_ema") => "legacy".to_string(),
            Some("component-plan") | Some("component") => "component-plan".to_string(),
            Some(other) => {
                return Err(EconError::InvalidInput(format!(
                    "unknown worker engine {other}"
                )))
            }
            None => {
                if component_plan.is_some() {
                    "component-plan".to_string()
                } else {
                    "legacy".to_string()
                }
            }
        };
        let reinitialize = match value.get("reinitialize") {
            Some(Json::Null) | None => (None, String::new()),
            Some(block) => (
                block.config_str("approval_ref")?
                    .map(str::to_string),
                block.config_str("reason")?
                    .unwrap_or("APPROVED_REINITIALIZATION")
                    .to_string(),
            ),
        };
        let reinitialize_approval = value.config_str("reinitialize_approval")?
            .map(str::to_string)
            .or(reinitialize.0);
        Ok(WorkerConfig {
            service_addr: jsonutil::string(&value, "service_addr")?,
            token: jsonutil::string(&value, "token")?,
            boot_file: PathBuf::from(jsonutil::string(&value, "boot_file")?),
            strategy_id,
            venue: value.config_str("venue")?.unwrap_or("sim").to_string(),
            instrument: value.config_str("instrument")?.unwrap_or("BTCUSDT")
                .to_string(),
            manifest,
            program: Program::from_json(jsonutil::object(&value, "program")?)?,
            fast_period: value.config_integer_in("fast_period", 1, i64::MAX)?,
            slow_period: value.config_integer_in("slow_period", 1, i64::MAX)?,
            logical_run: jsonutil::string(&value, "logical_run")?,
            mode: Mode::parse(value.str_field("mode")?)?,
            state_path: PathBuf::from(jsonutil::string(&value, "state_path")?),
            log_path: PathBuf::from(jsonutil::string(&value, "log_path")?),
            ready_file: PathBuf::from(jsonutil::string(&value, "ready_file")?),
            report_path: value.config_str("report_path")?
                .map(|text| PathBuf::from(text)),
            component_plan,
            source_bindings,
            decision_triggers,
            product,
            authorized_capabilities,
            engine_mode,
            require_restore: value.config_bool("require_restore")?
                .unwrap_or(false),
            reinitialize_approval,
            reinitialize_reason: reinitialize.1,
            cut_deadline_ns: jsonutil::cut_deadline(&value)?,
        })
    }
}

/// Logical clock driven by the logical time carried in each market step.
struct CutClock {
    timeline: std::sync::Mutex<TimelineId>,
    ticks: std::sync::atomic::AtomicI64,
}

impl CutClock {
    fn new() -> CutClock {
        CutClock {
            timeline: std::sync::Mutex::new(TimelineId::new("unset").expect("static")),
            ticks: std::sync::atomic::AtomicI64::new(0),
        }
    }

    fn set(&self, time: &LogicalTime) {
        if let Ok(mut timeline) = self.timeline.lock() {
            *timeline = time.timeline_id.clone();
        }
        self.ticks
            .store(time.ticks_ns, std::sync::atomic::Ordering::Release);
    }
}

impl LogicalClock for CutClock {
    fn now(&self) -> LogicalTime {
        let timeline = self
            .timeline
            .lock()
            .map(|t| t.clone())
            .unwrap_or_else(|_| TimelineId::new("poisoned").expect("static"));
        LogicalTime::new(
            timeline,
            self.ticks
                .load(std::sync::atomic::Ordering::Acquire),
        )
    }
}

// ---------------------------------------------------------------------------------------
// Independent market-input consumer queue (bounded FIFO; never drops/coalesces)
// ---------------------------------------------------------------------------------------

const WORKER_IPC_QUEUE_FRAMES: usize = 1024;
// Permit one maximum legal frame, including its wire length prefix. The reader
// may also own the one frame it is currently admitting.
const WORKER_IPC_QUEUE_BYTES: usize = myrmeon_platform::ipc::MAX_FRAME_BYTES + 4;

struct QueueInner {
    items: VecDeque<(Json, Instant, usize)>,
    bytes: usize,
    peak_bytes: usize,
    blocked_producer_count: u64,
    closed: bool,
    read_failure: Option<&'static str>,
    enqueued: u64,
    dequeued: u64,
    peak: usize,
    max_wait_ns: u64,
}

/// The component consumer never waits on producer capacity. A full queue
/// pauses only its socket reader and the oldest admitted frame stays first.
struct MessageQueue {
    inner: Mutex<QueueInner>,
    cv: Condvar,
}

impl MessageQueue {
    fn new() -> MessageQueue {
        MessageQueue {
            inner: Mutex::new(QueueInner {
                items: VecDeque::new(),
                bytes: 0,
                peak_bytes: 0,
                blocked_producer_count: 0,
                closed: false,
                read_failure: None,
                enqueued: 0,
                dequeued: 0,
                peak: 0,
                max_wait_ns: 0,
            }),
            cv: Condvar::new(),
        }
    }

    fn push(&self, value: Json, wire_bytes: usize) -> bool {
        let Ok(mut inner) = self.inner.lock() else { return false };
        let began = Instant::now();
        let full = |inner: &QueueInner| inner.items.len() >= WORKER_IPC_QUEUE_FRAMES
            || inner.bytes.saturating_add(wire_bytes) > WORKER_IPC_QUEUE_BYTES;
        if full(&inner) {
            inner.blocked_producer_count = inner.blocked_producer_count.saturating_add(1);
        }
        while !inner.closed && full(&inner) {
            let Ok(next) = self.cv.wait(inner) else { return false };
            inner = next;
        }
        if inner.closed {
            return false;
        }
        inner.items.push_back((value, began, wire_bytes));
        inner.bytes += wire_bytes;
        inner.enqueued = inner.enqueued.saturating_add(1);
        inner.peak = inner.peak.max(inner.items.len());
        inner.peak_bytes = inner.peak_bytes.max(inner.bytes);
        self.cv.notify_one();
        true
    }

    fn close(&self) {
        self.finish_input(None);
    }

    fn finish_input(&self, failure: Option<&'static str>) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.read_failure = inner.read_failure.or(failure);
            inner.closed = true;
        }
        self.cv.notify_all();
    }

    // A verified final checkpoint owns the clean exit. Draining the FIFO
    // after an EOF, reader panic or failed read cannot create that proof.
    fn exit_cause(&self, verified_stop: bool) -> Option<&'static str> {
        if verified_stop {
            return None;
        }
        Some(self.inner.lock().ok().and_then(|inner| inner.read_failure)
            .unwrap_or("WORKER_INPUT_ABORTED"))
    }

    /// Block for the next message; `None` = the connection closed and the FIFO is drained.
    fn pop(&self) -> Option<(Json, Duration)> {
        let mut inner = self.inner.lock().ok()?;
        loop {
            if let Some((value, enqueued, wire_bytes)) = inner.items.pop_front() {
                inner.bytes -= wire_bytes;
                self.cv.notify_one();
                inner.dequeued = inner.dequeued.saturating_add(1);
                let waited = enqueued.elapsed();
                inner.max_wait_ns = inner.max_wait_ns.max(
                    waited.as_nanos().min(u64::MAX as u128) as u64,
                );
                return Some((value, waited));
            }
            if inner.closed {
                return None;
            }
            inner = self.cv.wait(inner).ok()?;
        }
    }

    /// Some(None) is an idle tick; None is closed and drained. Only negotiated
    /// managed recovery uses this wakeup, not the ordinary strategy path.
    fn poll(&self, timeout: Duration) -> Option<Option<(Json, Duration)>> {
        self.poll_matching(timeout, None)
    }

    // During managed catch-up only unnumbered checkpoint controls can pass the
    // FIFO. All other frames keep their original order, byte charge and capacity.
    fn poll_matching(&self, timeout: Duration, checkpoint_since: Option<Instant>) -> Option<Option<(Json, Duration)>> {
        let mut inner = self.inner.lock().ok()?;
        let position = |inner: &QueueInner| match checkpoint_since {
            None => (!inner.items.is_empty()).then_some(0),
            Some(_) => inner.items.iter().position(|(frame, _, _)| {
                matches!(frame.str_field("type"), Ok("WORKER_CHECKPOINT_VERIFIED" | "WORKER_CHECKPOINT_REJECTED"))
                    && frame.get("worker_input_cursor").is_none()
            }),
        };
        let mut index = position(&inner);
        if index.is_none() && !inner.closed {
            let (guard, _) = self.cv.wait_timeout(inner, timeout).ok()?;
            inner = guard;
            index = position(&inner);
        }
        if checkpoint_since.is_some() && inner.closed { return None; }
        if let Some(index) = index {
            let (value, enqueued, wire_bytes) = inner.items.remove(index)?;
            inner.bytes -= wire_bytes;
            self.cv.notify_one();
            inner.dequeued = inner.dequeued.saturating_add(1);
            let waited = enqueued.elapsed();
            inner.max_wait_ns = inner.max_wait_ns.max(waited.as_nanos().min(u64::MAX as u128) as u64);
            if checkpoint_since.is_some_and(|start| enqueued < start) { return Some(None); }
            Some(Some((value, waited)))
        } else if inner.closed { None } else { Some(None) }
    }

    fn backlog(&self) -> Json {
        let inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(_) => return Json::object(),
        };
        let oldest = inner
            .items
            .front()
            .map(|(_, enqueued, _)| enqueued.elapsed())
            .map(|elapsed| elapsed.as_nanos().min(i64::MAX as u128) as i64)
            .unwrap_or(0);
        Json::object()
            .set("queued", Json::int(inner.items.len() as i64))
            .set("peak", Json::int(inner.peak as i64))
            .set("queued_wire_bytes", Json::int(inner.bytes as i64))
            .set("peak_wire_bytes", Json::int(inner.peak_bytes as i64))
            .set("blocked_producer_count", Json::int(inner.blocked_producer_count as i64))
            .set(
                "received_total",
                Json::int(inner.enqueued.min(i64::MAX as u64) as i64),
            )
            .set(
                "consumed_total",
                Json::int(inner.dequeued.min(i64::MAX as u64) as i64),
            )
            .set(
                "oldest_queued_ns",
                Json::int(oldest),
            )
            .set(
                "max_wait_ns",
                Json::int(inner.max_wait_ns.min(i64::MAX as u64) as i64),
            )
    }
}

struct CloseInputQueue(Arc<MessageQueue>);

impl Drop for CloseInputQueue {
    fn drop(&mut self) {
        self.0.close();
    }
}

fn read_failure_code(error: &myrmeon_platform::ipc::IpcError) -> &'static str {
    use myrmeon_platform::ipc::IpcError;
    use std::io::ErrorKind;
    match error {
        IpcError::Io(err) => match err.kind() {
            ErrorKind::TimedOut | ErrorKind::WouldBlock => "WORKER_INPUT_TIMEOUT",
            ErrorKind::UnexpectedEof => "WORKER_INPUT_EOF",
            ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe =>
                "WORKER_INPUT_RESET",
            _ => "WORKER_INPUT_IO",
        },
        IpcError::Closed => "WORKER_INPUT_EOF",
        IpcError::Unauthorized(_) | IpcError::Protocol(_) => "WORKER_INPUT_PROTOCOL",
    }
}

/// Independent socket reader: only this producer waits for a free queue slot.
fn spawn_message_reader(mut stream: TcpStream, queue: Arc<MessageQueue>) {
    std::thread::spawn(move || {
        let _close = CloseInputQueue(Arc::clone(&queue));
        loop {
            match myrmeon_platform::ipc::read_frame_with_wire_bytes(&mut stream) {
                Ok((value, wire_bytes)) => {
                    if !queue.push(value, wire_bytes) { break; }
                }
                Err(error) => {
                    queue.finish_input(Some(read_failure_code(&error)));
                    break;
                }
            }
        }
    });
}

// ---------------------------------------------------------------------------------------
// Background writer for decision logs / state snapshots (existing non-WAL path)
// ---------------------------------------------------------------------------------------

fn save_readable_checkpoint(path: &Path, value: &Json) -> Result<()> {
    let bytes = value.canonical_bytes();
    if bytes.len() > myrmeon_core::json::MAX_DOCUMENT_BYTES {
        return Err(EconError::LimitExceeded {
            rule: "worker_checkpoint_document_bytes",
            limit: myrmeon_core::json::MAX_DOCUMENT_BYTES.to_string(),
            observed: bytes.len().to_string(),
        });
    }
    // Never replace the last readable checkpoint with an oversized document.
    jsonutil::save_bytes_durable(path, &bytes)
}

enum CheckpointPayload {
    Private(crate::worker_checkpoint::PreparedCheckpoint),
    Quality(Json),
}
impl CheckpointPayload {
    fn save(&self, path: &Path) -> Result<Option<Json>> {
        match self {
            Self::Private(value) => value.save(path),
            Self::Quality(value) => save_readable_checkpoint(path, value).map(|_| None),
        }
    }
}

/// R9 02: the checkpoint pipeline stages are counted separately. In particular a normal
/// decision receipt must not look like a full-state save, and a file write is not an
/// acknowledgement until the Service has verified the real committed file.
#[derive(Default)]
struct CheckpointMetrics {
    /// Checkpoint candidates requested (state was dirty at a trigger boundary).
    dirty: AtomicU64,
    /// Immutable candidates frozen for the background writer.
    freeze: AtomicU64,
    /// Frozen candidates actually selected/materialized out of the coalescing slot.
    selected: AtomicU64,
    /// Candidates encoded (sealed in memory) successfully.
    encoded: AtomicU64,
    /// Candidates whose fsync + rename + read-back commit succeeded.
    file_committed: AtomicU64,
    /// Versioned commit acknowledgements handed to the single Worker socket writer.
    ack_sent: AtomicU64,
    /// Commit acknowledgements the Service verified against the real file.
    ack_verified: AtomicU64,
    /// Commit acknowledgements definitively rejected by the Service (or exhausted retries).
    ack_rejected: AtomicU64,
    /// Control messages that do not apply to the current installation/pending generation
    /// (late, foreign-session or unknown-generation ACK traffic). Observable, never applied.
    ack_ignored: AtomicU64,
    /// Bounded retransmissions of the latest same-generation acknowledgement.
    ack_retried: AtomicU64,
    failed: AtomicU64,
}
impl CheckpointMetrics {
    fn json(&self) -> Json {
        let count = |value: &AtomicU64| Json::int(value.load(Ordering::Relaxed).min(i64::MAX as u64) as i64);
        Json::object()
            .set("dirty", count(&self.dirty))
            .set("freeze", count(&self.freeze))
            .set("selected", count(&self.selected))
            .set("encoded", count(&self.encoded))
            .set("file_committed", count(&self.file_committed))
            .set("ack_sent", count(&self.ack_sent))
            .set("ack_verified", count(&self.ack_verified))
            .set("ack_rejected", count(&self.ack_rejected))
            .set("ack_ignored", count(&self.ack_ignored))
            .set("ack_retried", count(&self.ack_retried))
            .set("failed", count(&self.failed))
    }
}

/// The single latest acknowledged commit awaiting Service verification. Deliberately one
/// slot: a lost acknowledgement is retransmitted, never queued per generation.
struct PendingCommitAck {
    ack: Json,
    generation: u64,
    sent_at: Instant,
    attempts: u32,
}
const CHECKPOINT_ACK_RETRY_INTERVAL: Duration = Duration::from_secs(1);
const CHECKPOINT_ACK_MAX_ATTEMPTS: u32 = 3;

enum BackgroundItem {
    Log(String),
    FlushState,
}

/// Coalesced checkpoints are replaced atomically by the background writer. A failed
/// destination retains the latest complete snapshot and retries independently.
struct BackgroundWriter {
    tx: SyncSender<BackgroundItem>,
    handle: Option<std::thread::JoinHandle<()>>,
    pending_state: Arc<Mutex<Option<CheckpointPayload>>>,
    pending_quality: Arc<Mutex<Option<CheckpointPayload>>>,
    dropped: Arc<AtomicU64>,
    written_state: Arc<AtomicU64>,
    requested_state: AtomicU64,
    committed_state: Arc<Mutex<Option<Json>>>,
    /// R9 03: the one final normal-STOP checkpoint candidate. It is coalesced into its own
    /// single slot so an ordinary dirty save can never overwrite the final boundary image.
    pending_final: Arc<Mutex<Option<CheckpointPayload>>>,
    committed_final: Arc<Mutex<Option<Json>>>,
    failures: Arc<[AtomicU64; 2]>,
    metrics: Arc<CheckpointMetrics>,
}

impl BackgroundWriter {
    #[cfg(test)]
    fn spawn(log_path: PathBuf, state_path: PathBuf, capacity: usize, fault: crate::faults::Context) -> Self {
        Self::spawn_from_generation(0, log_path, state_path, capacity, fault)
    }

    fn spawn_from_generation(initial: u64, log_path: PathBuf, state_path: PathBuf, capacity: usize, fault: crate::faults::Context) -> Self {
        if let Some(parent) = log_path.parent() { let _ = std::fs::create_dir_all(parent); }
        let (tx, rx) = std::sync::mpsc::sync_channel(capacity.max(1));
        let pending_state: Arc<Mutex<Option<CheckpointPayload>>> = Arc::new(Mutex::new(None));
        let pending_quality: Arc<Mutex<Option<CheckpointPayload>>> = Arc::new(Mutex::new(None));
        let written_state = Arc::new(AtomicU64::new(0));
        let dropped = Arc::new(AtomicU64::new(0));
        let failures = Arc::new([AtomicU64::new(0), AtomicU64::new(0)]);
        let metrics = Arc::new(CheckpointMetrics::default());
        let next_generation = Arc::new(AtomicU64::new(initial));
        let sinks = [(state_path.clone(), pending_state.clone()),
            (state_path.with_added_extension("gaps.json"), pending_quality.clone())];
        let written = written_state.clone();
        let failed = failures.clone();
        let committed_state = Arc::new(Mutex::new(None));
        let committed = committed_state.clone();
        let writer_metrics = metrics.clone();
        let writer_generation = next_generation.clone();
        let pending_final: Arc<Mutex<Option<CheckpointPayload>>> = Arc::new(Mutex::new(None));
        let committed_final: Arc<Mutex<Option<Json>>> = Arc::new(Mutex::new(None));
        let final_pending = pending_final.clone();
        let final_committed = committed_final.clone();
        let final_path = state_path.clone();
        let handle = std::thread::spawn(move || {
            use std::io::Write;
            use std::sync::mpsc::RecvTimeoutError;
            let mut retry_at = [Instant::now(); 2];
            let mut interrupted = [false; 2];
            let mut final_retry_at = Instant::now();
            let mut final_sealed = false;
            loop {
                let mut closing = false;
                match rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(BackgroundItem::Log(line)) => {
                        if std::fs::OpenOptions::new().create(true).append(true).open(&log_path)
                            .and_then(|mut file| writeln!(file, "{line}")).is_err() {
                            crate::faults::notice_sink_failure();
                        }
                    }
                    Ok(BackgroundItem::FlushState) | Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => closing = true,
                }
                for (index, (path, slot)) in sinks.iter().enumerate() {
                    if index == 0 && final_sealed {
                        slot.lock().unwrap().take();
                        continue;
                    }
                    if !closing && Instant::now() < retry_at[index] { continue; }
                    let snapshot = slot.lock().unwrap().take();
                    let Some(value) = snapshot else { continue; };
                    if index == 0 { writer_metrics.selected.fetch_add(1, Ordering::Relaxed); }
                    let result: Result<()> = match (&value, index) {
                        (CheckpointPayload::Private(private), 0) => {
                            // Generation is assigned at selection, after coalescing. Encoding
                            // happens once for the selected image and is counted separately
                            // from the real file commit.
                            let generation = writer_generation.fetch_add(1, Ordering::SeqCst) + 1;
                            match private.encode_generation(generation) {
                                Ok(encoded) => {
                                    writer_metrics.encoded.fetch_add(1, Ordering::Relaxed);
                                    match encoded.commit(path) {
                                        Ok(committed_checkpoint) => {
                                            writer_metrics.file_committed.fetch_add(1, Ordering::Relaxed);
                                            if let Some(ack) = committed_checkpoint.ack {
                                                let ack = ack.set("worker_counters", writer_metrics.json());
                                                *committed.lock().unwrap() = Some(ack);
                                            }
                                            Ok(())
                                        }
                                        Err(error) => Err(error),
                                    }
                                }
                                Err(error) => Err(error),
                            }
                        }
                        _ => value.save(path).map(|watermark| {
                            if index == 0 {
                                if let Some(watermark) = watermark { *committed.lock().unwrap() = Some(watermark); }
                            }
                        }),
                    };
                    match result {
                        Ok(()) => {
                            if index == 0 { written.fetch_add(1, Ordering::Relaxed); }
                            if std::mem::take(&mut interrupted[index]) {
                                fault.persist(&fault.observe("WORKER", "WORKER_CHECKPOINT",
                                    "PROGRESS_CONFIRMED", "CHECKPOINT_SYNC_SUCCEEDED")
                                    .set("last_progress", Json::object()
                                        .set("committed_state_writes", Json::int(written.load(Ordering::Relaxed) as i64))));
                            }
                        }
                        Err(_) => {
                            failed[index].fetch_add(1, Ordering::Relaxed);
                            writer_metrics.failed.fetch_add(1, Ordering::Relaxed);
                            if !std::mem::replace(&mut interrupted[index], true) {
                                fault.persist(&fault.observe("WORKER", "WORKER_CHECKPOINT",
                                    "INTERRUPTED", if index == 0 { "STATE_CHECKPOINT_WRITE_FAILED" } else { "QUALITY_CHECKPOINT_WRITE_FAILED" })
                                    .set("last_progress", Json::object()
                                        .set("committed_state_writes", Json::int(written.load(Ordering::Relaxed) as i64))));
                            }
                            slot.lock().unwrap().get_or_insert(value);
                            retry_at[index] = Instant::now() + Duration::from_millis(200);
                        }
                    }
                }
                // R9 03: the final normal-STOP checkpoint has its own single slot. It is
                // assigned the next immutable generation and committed through exactly the
                // same fsync + rename + read-back path; only then is its ACK published.
                if !closing && Instant::now() >= final_retry_at {
                    if let Some(snapshot) = final_pending.lock().unwrap().take() {
                        let generation = writer_generation.fetch_add(1, Ordering::SeqCst) + 1;
                        let result = match &snapshot {
                            CheckpointPayload::Private(private) => private
                                .encode_generation(generation)
                                .and_then(|encoded| {
                                    writer_metrics.freeze.fetch_add(1, Ordering::Relaxed);
                                    let encoded_ok = encoded.commit(&final_path)?;
                                    final_sealed = true;
                                    writer_metrics.file_committed.fetch_add(1, Ordering::Relaxed);
                                    match encoded_ok.ack {
                                        Some(ack) => {
                                            let ack = ack
                                                .set("worker_counters", writer_metrics.json())
                                                .set("final_boundary", Json::Bool(true));
                                            *final_committed.lock().unwrap() = Some(ack);
                                            Ok(())
                                        }
                                        None => Err(EconError::InvalidJson(
                                            "final checkpoint produced no managed commit extension".into(),
                                        )),
                                    }
                                }),
                            CheckpointPayload::Quality(_) => Err(EconError::InvalidInput(
                                "quality facts are not a final checkpoint".into(),
                            )),
                        };
                        if let Err(_error) = result {
                            writer_metrics.failed.fetch_add(1, Ordering::Relaxed);
                            fault.persist(&fault.observe("WORKER", "WORKER_CHECKPOINT",
                                "INTERRUPTED", "FINAL_CHECKPOINT_WRITE_FAILED")
                                .set("last_progress", Json::object()
                                    .set("committed_state_writes", Json::int(written.load(Ordering::Relaxed) as i64))));
                            final_pending.lock().unwrap().get_or_insert(snapshot);
                            final_retry_at = Instant::now() + Duration::from_millis(200);
                        }
                    }
                }
                if closing { break; }
            }
        });
        Self { tx, handle: Some(handle), pending_state, pending_quality, dropped, written_state,
            requested_state: AtomicU64::new(0), committed_state, pending_final, committed_final,
            failures, metrics }
    }

    fn log(&self, value: &Json) {
        if self.tx.try_send(BackgroundItem::Log(value.canonical_string())).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn save_state(&self, state: crate::worker_checkpoint::PreparedCheckpoint) {
        self.metrics.dirty.fetch_add(1, Ordering::Relaxed);
        *self.pending_state.lock().unwrap() = Some(CheckpointPayload::Private(state));
        self.requested_state.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.try_send(BackgroundItem::FlushState);
    }

    /// R9 03: freeze exactly one clean-close final checkpoint candidate.
    fn save_final(&self, state: crate::worker_checkpoint::PreparedCheckpoint) {
        self.pending_state.lock().unwrap().take();
        self.metrics.dirty.fetch_add(1, Ordering::Relaxed);
        self.metrics.freeze.fetch_add(1, Ordering::Relaxed);
        *self.pending_final.lock().unwrap() = Some(CheckpointPayload::Private(state));
        self.requested_state.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.try_send(BackgroundItem::FlushState);
    }

    fn take_committed_final(&self) -> Option<Json> {
        self.committed_final.lock().unwrap().take()
    }

    fn take_committed_state(&self) -> Option<Json> {
        self.committed_state.lock().unwrap().take()
    }

    fn save_quality(&self, quality: Json) {
        *self.pending_quality.lock().unwrap() = Some(CheckpointPayload::Quality(quality));
        let _ = self.tx.try_send(BackgroundItem::FlushState);
    }

    fn note_freeze(&self) { self.metrics.freeze.fetch_add(1, Ordering::Relaxed); }
    fn note_ack_sent(&self) { self.metrics.ack_sent.fetch_add(1, Ordering::Relaxed); }
    fn note_ack_verified(&self) { self.metrics.ack_verified.fetch_add(1, Ordering::Relaxed); }
    fn note_ack_rejected(&self) { self.metrics.ack_rejected.fetch_add(1, Ordering::Relaxed); }
    fn note_ack_ignored(&self) { self.metrics.ack_ignored.fetch_add(1, Ordering::Relaxed); }
    fn note_ack_retried(&self) { self.metrics.ack_retried.fetch_add(1, Ordering::Relaxed); }
    fn metrics_json(&self) -> Json { self.metrics.json() }

    fn finish(mut self) -> (u64, u64, u64, u64) {
        drop(self.tx);
        if let Some(handle) = self.handle.take() { let _ = handle.join(); }
        (self.written_state.load(Ordering::Relaxed), self.dropped.load(Ordering::Relaxed),
         self.failures[0].load(Ordering::Relaxed), self.failures[1].load(Ordering::Relaxed))
    }
}

// ---------------------------------------------------------------------------------------
// Optional diagnostics trace hook (MYRMEON_TRACE_DIR), bounded background writer
// ---------------------------------------------------------------------------------------

struct TraceWriter {
    run: String,
    strategy: String,
    tx: Option<SyncSender<Json>>,
    handle: Option<std::thread::JoinHandle<()>>,
    dropped: Arc<AtomicU64>,
    written: Arc<AtomicU64>,
    path: PathBuf,
    open_error: Option<String>,
}

impl TraceWriter {
    /// Open the diagnostics trace only when `MYRMEON_TRACE_DIR` is set. Never participates in
    /// economic state; a full queue drops records and counts them.
    fn open(dir: Option<String>, run: String, strategy: &str) -> Option<TraceWriter> {
        let dir = dir.filter(|dir| !dir.trim().is_empty())?;
        let path = PathBuf::from(dir).join(TRACE_FILE);
        let mut open_error = None;
        if let Some(parent) = path.parent() {
            if let Err(err) = std::fs::create_dir_all(parent) {
                open_error = Some(format!("trace dir: {err}"));
            }
        }
        let (tx, rx) = std::sync::mpsc::sync_channel::<Json>(TRACE_QUEUE);
        let dropped = Arc::new(AtomicU64::new(0));
        let written = Arc::new(AtomicU64::new(0));
        let thread_written = written.clone();
        let thread_path = path.clone();
        let handle = std::thread::spawn(move || {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&thread_path)
                .ok();
            while let Ok(line) = rx.recv() {
                if let Some(file) = file.as_mut() {
                    if writeln!(file, "{}", line.canonical_string()).is_ok() {
                        thread_written.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        });
        Some(TraceWriter {
            run,
            strategy: strategy.to_owned(),
            tx: Some(tx),
            handle: Some(handle),
            dropped,
            written,
            path,
            open_error,
        })
    }

    fn record(&self, value: Json) {
        if let Some(tx) = self.tx.as_ref() {
            // Bind every diagnostic kind here, including callbacks between cuts and
            // suppressed admissions. Payloads cannot override the writer's identity.
            let value = value
                .set("schema", Json::str("myrmeon-worker-trace/1"))
                .set("run", Json::str(&self.run))
                .set("strategy", Json::str(&self.strategy))
                .set("pid", Json::int(std::process::id() as i64));
            if tx.try_send(value).is_err() {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn finish(mut self) -> (u64, u64) {
        self.tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        (
            self.written.load(Ordering::Relaxed),
            self.dropped.load(Ordering::Relaxed),
        )
    }

    fn to_json(&self, written: u64, dropped: u64) -> Json {
        Json::object()
            .set("enabled", Json::Bool(true))
            .set("path", Json::str(self.path.display().to_string()))
            .set("written", Json::int(written as i64))
            .set("dropped", Json::int(dropped as i64))
            .set("bounded_queue", Json::int(TRACE_QUEUE as i64))
            .set(
                "open_error",
                match &self.open_error {
                    Some(error) => Json::str(error.clone()),
                    None => Json::Null,
                },
            )
    }
}

// ---------------------------------------------------------------------------------------
// Worker engines (legacy fixed-EMA / agent-driven component plan)
// ---------------------------------------------------------------------------------------

/// Execution engine selection; both variants expose the frozen `StrategyEngine` path.
enum WorkerEngine {
    Legacy(NativeProgramEngine),
    Component(ComponentPlanEngine),
}

impl WorkerEngine {
    /// The installed manifest digest (identity of the exact artifact this process runs).
    fn installed_manifest_digest(&self, fallback: &StrategyManifest) -> Digest {
        match self {
            WorkerEngine::Legacy(_) => fallback.digest(),
            WorkerEngine::Component(engine) => engine
                .manifest()
                .map(StrategyManifest::digest)
                .unwrap_or_else(|| fallback.digest()),
        }
    }

    fn mode_name(&self) -> &'static str {
        match self {
            WorkerEngine::Legacy(_) => "legacy-ema",
            WorkerEngine::Component(_) => "component-plan",
        }
    }

    fn on_event(
        &mut self,
        state: &mut WorkerState,
        input: &StrategyInput,
        clock: &dyn LogicalClock,
        execution: Option<&MarketCut>,
    ) -> Result<myrmeon_core::strategy::DecisionDraft> {
        match self {
            WorkerEngine::Legacy(engine) => StrategyEngine::on_event(engine, state, input, clock),
            WorkerEngine::Component(engine) => {
                if let Some(m) = &engine.callback_memory { crate::python_worker::set_state(m)?; }
                let draft = engine.on_event_with_execution(state, input, clock, execution)?;
                if let Some(m) = &mut engine.callback_memory {
                    *m = m.clone().set("state", Json::str(crate::python_worker::state()));
                }
                Ok(draft)
            }
        }
    }

    fn on_decision_receipt(
        &mut self,
        state: &mut WorkerState,
        receipt: &myrmeon_core::event::DecisionReceipt,
    ) {
        match self {
            WorkerEngine::Legacy(engine) => StrategyEngine::on_decision_receipt(engine, state, receipt),
            WorkerEngine::Component(engine) => {
                StrategyEngine::on_decision_receipt(engine, state, receipt)
            }
        }
    }

    fn snapshot(&self, state: &WorkerState) -> Vec<u8> {
        match self {
            WorkerEngine::Legacy(engine) => StrategyEngine::snapshot(engine, state),
            WorkerEngine::Component(engine) => StrategyEngine::snapshot(engine, state),
        }
    }

    fn restore(&mut self, bytes: &[u8], cursor: u64) -> Result<WorkerState> {
        match self {
            WorkerEngine::Legacy(engine) => StrategyEngine::restore(engine, bytes, cursor),
            WorkerEngine::Component(engine) => StrategyEngine::restore(engine, bytes, cursor),
        }
    }

    /// Observe the generation inside the validated event's producer namespace. Repair-only
    /// sibling snapshots also cross this boundary before quality can unblock a delta alias.
    fn observe_source_generation(&mut self, event: &NormalizedMarketEvent) -> Result<bool> {
        match self {
            WorkerEngine::Component(engine) => engine.observe_source_generation(event),
            WorkerEngine::Legacy(_) => Ok(true),
        }
    }

    /// Component/indicator values for the diagnostics trace (declared instances only).
    fn trace_values(&self, state: &WorkerState) -> Vec<Json> {
        match self {
            WorkerEngine::Legacy(_) => vec![
                Json::object()
                    .set("instance_id", Json::str("legacy_ema_fast"))
                    .set(
                        "value",
                        Json::object()
                            .set("state", Json::str(if state.samples > 0 { "READY" } else { "NOT_READY" }))
                            .set("numeric", Json::str(Cash(state.ema_fast).to_canonical()))
                            .set("unit", Json::str("PRICE"))
                            .set("available_at_ns", Json::int(0))
                            .set("reason", Json::str("legacy-n-ema@1")),
                    ),
                Json::object()
                    .set("instance_id", Json::str("legacy_ema_slow"))
                    .set(
                        "value",
                        Json::object()
                            .set("state", Json::str(if state.samples > 0 { "READY" } else { "NOT_READY" }))
                            .set("numeric", Json::str(Cash(state.ema_slow).to_canonical()))
                            .set("unit", Json::str("PRICE"))
                            .set("available_at_ns", Json::int(0))
                            .set("reason", Json::str("legacy-n-ema@1")),
                    ),
            ],
            WorkerEngine::Component(engine) => engine
                .values()
                .iter()
                .map(|(instance_id, value): (&String, &ComponentValue)| {
                    Json::object()
                        .set("instance_id", Json::str(instance_id.clone()))
                        .set("value", value.to_json())
                })
                .collect(),
        }
    }

    fn uses_background_checkpoint(&self) -> bool {
        matches!(self, WorkerEngine::Component(engine) if engine.uses_background_checkpoint())
    }

    fn report(&self, state: &WorkerState) -> Json {
        match self {
            WorkerEngine::Legacy(engine) => {
                let _ = engine;
                Json::object()
                    .set("schema", Json::str("myrmeon-worker-report/1"))
                    .set("engine", Json::str("legacy-ema"))
                    .set("state_digest", Json::str(state.digest().hex()))
            }
            WorkerEngine::Component(engine) => {
                let calls = engine
                    .values()
                    .keys()
                    .map(|instance_id| {
                        (
                            instance_id.clone(),
                            Json::int(engine.component_calls(instance_id) as i64),
                        )
                    })
                    .collect();
                let report = Json::object()
                    .set("schema", Json::str("myrmeon-worker-report/1"))
                    .set("engine", Json::str("component-plan"))
                    .set(
                        "plan_digest",
                        Json::str(
                            engine
                                .plan()
                                .map(|plan| plan.digest().hex())
                                .unwrap_or_default(),
                        ),
                    )
                    .set("updates", Json::int(engine.updates() as i64))
                    .set("total_component_calls", Json::int(engine.total_component_calls() as i64))
                    .set("component_calls", Json::Object(calls))
                    .set("state_digest", Json::str(state.digest().hex()));
                if engine.has_managed_learning() {
                    report.set("component_diagnostics", engine.component_diagnostics())
                } else {
                    report
                }
            }
        }
    }
}

/// Validate the worker's declared source bindings against the feeds the service has
/// announced. An unsupported declaration is rejected explicitly, never silently starved.
fn validate_bindings(
    bindings: &[SourceBinding],
    capabilities: &[protocol::MarketCapability],
) -> Result<Json> {
    if bindings.is_empty() {
        return Ok(Json::object()
            .set("validated", Json::Bool(true))
            .set("reason", Json::str("NO_DECLARED_SOURCE_BINDINGS")));
    }
    if capabilities.is_empty() {
        // The Reader has not announced a feed yet. Delivery is still declared; the status
        // says explicitly that capability validation is pending rather than pretending it
        // passed.
        return Ok(Json::object()
            .set("validated", Json::Bool(false))
            .set("reason", Json::str("NO_READER_CAPABILITY_ANNOUNCED"))
            .set(
                "pending",
                Json::array(
                    bindings
                        .iter()
                        .map(|binding| Json::str(binding.alias.clone()))
                        .collect(),
                ),
            ));
    }
    let mut matched = Vec::new();
    for binding in bindings {
        let mut reasons: Vec<&str> = Vec::new();
        let mut found = false;
        for feed in capabilities {
            match feed.supports(binding) {
                Ok(()) => {
                    found = true;
                    matched.push(
                        Json::object()
                            .set("alias", Json::str(binding.alias.clone()))
                            .set("channel", Json::str(binding.channel.as_str()))
                            .set("feed", Json::str(feed.feed.clone())),
                    );
                    break;
                }
                Err(reason) => {
                    if !reasons.contains(&reason) {
                        reasons.push(reason);
                    }
                }
            }
        }
        if !found {
            return Err(EconError::InvalidInput(match reasons.first() {
                Some(reason) => format!(
                    "UNSUPPORTED_SOURCE_BINDING: declared source binding {} (channel {}) is not provided by any announced feed: {reason}",
                    binding.alias,
                    binding.channel.as_str()
                ),
                None => format!(
                    "UNSUPPORTED_SOURCE_BINDING: declared source binding {} is not provided by any announced feed",
                    binding.alias
                ),
            }));
        }
    }
    Ok(Json::object()
        .set("validated", Json::Bool(true))
        .set("reason", Json::str("MATCHED_ANNOUNCED_FEEDS"))
        .set("matched", Json::array(matched)))
}

fn build_component_engine(
    config: &WorkerConfig,
    capabilities: &[protocol::MarketCapability],
    managed_ordered_candle: bool,
) -> Result<(ComponentPlanEngine, Json)> {
    let component_plan = config
        .component_plan
        .as_ref()
        .ok_or_else(|| EconError::InvalidInput("component plan mode requires a plan".into()))?;
    let registry = myrmeon_core::strategy::builtins::registry()?;
    let product = config.product;
    let capabilities_list = if config.authorized_capabilities.is_empty() {
        vec!["READ_MARKET".to_string()]
    } else {
        config.authorized_capabilities.clone()
    };
    let mut manifest = config.manifest.clone();
    if manifest.source_bindings != config.source_bindings
        || manifest.decision_triggers != config.decision_triggers
        || manifest.calculation_plan.as_ref() != Some(component_plan)
    {
        if config.manifest.order_deadline_ns.is_some() {
            return Err(EconError::InvalidInput("declared execution manifest cannot be replaced by a different worker plan".into()));
        }
        manifest = StrategyManifest::component_plan_manifest(
            &config.strategy_id,
            &config.manifest.strategy_version,
            component_plan.clone(),
            config.source_bindings.clone(),
            config.decision_triggers.clone(),
            product,
            capabilities_list,
            &registry,
        )?;
    }
    let bindings = manifest.source_bindings.clone();
    // Full typed dispatch: every declared channel (book/trade/quote/perp*/observation) is
    // deliverable through the typed relay path. Only actual feed capability may reject it,
    // and that rejection is explicit with a named reason.
    let capability_status = validate_bindings(&bindings, capabilities)?;
    let mut engine = ComponentPlanEngine::new(config.program.clone())?;
    if config.program.requires_external_strategy() {
        let paper = config.mode == Mode::Paper && manifest.mode_compat == ["BACKTEST", "PAPER"]
            && manifest.native_program_digest.is_none();
        if (!paper && (!config.mode.uses_native_venue() || manifest.native_program_digest != Some(config.program.digest())))
            || manifest.order_deadline_ns.is_none() || !manifest.mode_compat.iter().any(|m| m == config.mode.as_str()) {
            return Err(EconError::Unsupported("External Worker requires pinned execution manifest and deadline"));
        }
        if paper {
            crate::python_worker::bind_paper(&mut engine)?;
        } else {
            crate::python_worker::bind(&mut engine)?;
        }
    }
    engine.set_execution_scope(ExecutionScope {
        venue: myrmeon_core::ids::VenueId::new(config.venue.clone())?,
        instrument: myrmeon_core::ids::InstrumentId::new(config.instrument.clone())?,
        product,
    })?;
    engine.install_component_plan(
        &manifest,
        component_plan,
        &registry,
        ComponentLimits::for_plan(component_plan),
    )?;
    if engine.has_managed_learning() && config.mode.uses_native_venue() && !managed_ordered_candle {
        return Err(EconError::Unsupported("native asynchronous learning requires the managed ordered Candle contract"));
    }
    Ok((engine, capability_status))
}

fn build_engine(
    config: &WorkerConfig,
    capabilities: &[protocol::MarketCapability],
    managed_ordered_candle: bool,
) -> Result<(WorkerEngine, Vec<SourceBinding>, Json)> {
    if config.engine_mode == "component-plan" {
        let (engine, capability_status) = build_component_engine(config, capabilities, managed_ordered_candle)?;
        let bindings = config.source_bindings.clone();
        if bindings.is_empty() {
            // The engine installed its manifest bindings; mirror what it declares.
            let engine_bindings = engine
                .declared_bindings()
                .to_vec();
            if !engine_bindings.is_empty() {
                return Ok((
                    WorkerEngine::Component(engine),
                    engine_bindings,
                    capability_status,
                ));
            }
        }
        Ok((WorkerEngine::Component(engine), bindings, capability_status))
    } else {
        if config.program.requires_external_strategy() {
            return Err(EconError::Unsupported("External strategies require the component-plan Worker"));
        }
        let fast = config.fast_period.ok_or_else(|| {
            EconError::InvalidInput("legacy engine requires fast_period".into())
        })?;
        let slow = config.slow_period.ok_or_else(|| {
            EconError::InvalidInput("legacy engine requires slow_period".into())
        })?;
        let mut engine = NativeProgramEngine::new(config.program.clone(), fast, slow)?;
        engine.set_scope(
            myrmeon_core::ids::VenueId::new(config.venue.clone())?,
            myrmeon_core::ids::InstrumentId::new(config.instrument.clone())?,
        );
        engine.install(&config.manifest)?;
        Ok((
            WorkerEngine::Legacy(engine),
            Vec::new(),
            Json::object()
                .set("validated", Json::Bool(true))
                .set("reason", Json::str("LEGACY_CUT_TRANSPORT")),
        ))
    }
}

// ---------------------------------------------------------------------------------------
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreKind {
    /// Private state restored exactly from the snapshot at its recorded accepted cursor.
    EquivalentRestore,
    /// Private state deliberately reinitialized (approved) or a genuine first start with no
    /// snapshot. Warm-up applies and no order may be produced by the reinitialization.
    ApprovedReinitialization,
    /// Private state cannot be proven: the worker must not trade (fail-closed).
    Unrecoverable,
}

impl RestoreKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RestoreKind::EquivalentRestore => "EQUIVALENT_RESTORE",
            RestoreKind::ApprovedReinitialization => "APPROVED_REINITIALIZATION",
            RestoreKind::Unrecoverable => "UNRECOVERABLE",
        }
    }

    fn from_mode(mode: recovery::StrategyStateMode) -> RestoreKind {
        match mode {
            recovery::StrategyStateMode::EquivalentRestore => RestoreKind::EquivalentRestore,
            recovery::StrategyStateMode::ApprovedReinitialization => {
                RestoreKind::ApprovedReinitialization
            }
            recovery::StrategyStateMode::Unrecoverable => RestoreKind::Unrecoverable,
        }
    }
}

struct RestoreOutcome {
    kind: RestoreKind,
    state: WorkerState,
    cursor: u64,
    reason: String,
    approval_ref: Option<String>,
    detail: Option<String>,
    /// Machine-readable `classify_strategy_state` decision (mode/warmup/cursor/manifest).
    decision: Option<Json>,
    required_approval_ref: Option<String>,
}

/// Parse what recovery found on disk: the durable private-state envelope, with a legacy raw
/// worker snapshot still inspectable (manifest identity unproven -> UNRECOVERABLE unless an
/// explicit reinitialization approval exists).
#[cfg(test)]
fn persisted_strategy_state(path: &Path, strategy_instance: &str) -> recovery::PersistedStrategyState {
    crate::worker_checkpoint::read(path, strategy_instance).1
}

/// Build a fresh state at the Core accepted cursor through the engine's own restore path so
/// a component-plan engine's internal cursor is aligned too (never a silent cursor 0).
fn reinitialized_state_at(
    engine: &mut WorkerEngine,
    core_cursor: u64,
) -> Result<WorkerState> {
    let fresh = WorkerState::new("myrmeon-state/1");
    let raw = engine.snapshot(&fresh);
    let mut state = engine.restore(&raw, core_cursor)?;
    state.accepted_cursor = core_cursor;
    state.samples = 0;
    Ok(state)
}

#[cfg(test)]
fn restore_worker_state(
    engine: &mut WorkerEngine,
    config: &WorkerConfig,
    installed_manifest_digest: Digest,
    core_cursor: u64,
) -> Result<RestoreOutcome> {
    let persisted = persisted_strategy_state(&config.state_path, &config.strategy_id);
    restore_private(engine, config, installed_manifest_digest, core_cursor, persisted, core_cursor == 0)
}

fn restore_private(
    engine: &mut WorkerEngine, config: &WorkerConfig, installed_manifest_digest: Digest,
    core_cursor: u64, persisted: recovery::PersistedStrategyState, first_start: bool,
) -> Result<RestoreOutcome> {
    if matches!(&persisted, recovery::PersistedStrategyState::Unreadable { reason } if reason == "MODEL_ADOPTION_UNRECORDED") {
        return Ok(RestoreOutcome {
            kind: RestoreKind::Unrecoverable, state: WorkerState::default(), cursor: core_cursor,
            reason: "MODEL_ADOPTION_UNRECORDED".into(), approval_ref: None,
            detail: Some("The last committed candidate cannot establish the executed adoption boundary".into()),
            decision: None, required_approval_ref: None,
        });
    }
    // A genuine first start (no file has ever been written) is not a restore. It is an
    // explicit reinitialization at the Core accepted cursor, never a cursor-0 fallback.
    if matches!(persisted, recovery::PersistedStrategyState::Missing)
        && config.reinitialize_approval.is_none()
        && !config.require_restore
        && core_cursor == 0 && first_start
    {
        let state = reinitialized_state_at(engine, core_cursor)?;
        return Ok(RestoreOutcome {
            kind: RestoreKind::ApprovedReinitialization,
            state,
            cursor: core_cursor,
            reason: "FIRST_START_NO_PRIVATE_STATE".to_string(),
            approval_ref: None,
            detail: Some("first start; warm-up required".into()),
            decision: Some(
                Json::object()
                    .set("mode", Json::str("APPROVED_REINITIALIZATION"))
                    .set("reason", Json::str("FIRST_START_NO_PRIVATE_STATE"))
                    .set("core_cursor", Json::int(core_cursor as i64)),
            ),
            required_approval_ref: None,
        });
    }
    let input = recovery::StrategyStateInput {
        strategy_instance: config.strategy_id.clone(),
        installed_manifest_digest,
        expected_state_schema: "myrmeon-state/1".to_string(),
        persisted,
        core_accepted_decision_cursor: recovery::CoreAcceptedDecisionCursor(core_cursor),
        approved_reinitialization: config.reinitialize_approval.clone(),
    };
    let decision = recovery::classify_strategy_state(&input);
    let kind = RestoreKind::from_mode(decision.mode);
    let decision_json = decision.to_json();
    match kind {
        RestoreKind::EquivalentRestore => {
            let Some(restored) = decision.restored_state.as_ref() else {
                return Ok(RestoreOutcome {
                    kind: RestoreKind::Unrecoverable,
                    state: reinitialized_state_at(engine, core_cursor)?,
                    cursor: core_cursor,
                    reason: "EQUIVALENT_RESTORE_WITHOUT_DOCUMENT".into(),
                    approval_ref: None,
                    detail: None,
                    decision: Some(decision_json),
                    required_approval_ref: decision.required_approval_ref.clone(),
                });
            };
            match engine.restore(&restored.raw_state, core_cursor) {
                Ok(state) => Ok(RestoreOutcome {
                    kind: RestoreKind::EquivalentRestore,
                    state,
                    cursor: core_cursor,
                    reason: decision.reason.clone(),
                    approval_ref: None,
                    detail: Some(format!("{} state bytes", restored.raw_state.len())),
                    decision: Some(decision_json),
                    required_approval_ref: None,
                }),
                Err(error) => Ok(RestoreOutcome {
                    kind: RestoreKind::Unrecoverable,
                    state: reinitialized_state_at(engine, core_cursor)?,
                    cursor: core_cursor,
                    reason: format!("PRIVATE_STATE_RESTORE_REJECTED: {error}"),
                    approval_ref: None,
                    detail: None,
                    decision: Some(decision_json),
                    required_approval_ref: Some("strategy-private-state-reinitialization".into()),
                }),
            }
        }
        RestoreKind::ApprovedReinitialization => {
            let state = reinitialized_state_at(engine, core_cursor)?;
            Ok(RestoreOutcome {
                kind: RestoreKind::ApprovedReinitialization,
                state,
                cursor: core_cursor,
                reason: decision.reason.clone(),
                approval_ref: decision.approval_ref.clone(),
                detail: Some(format!(
                    "warm-up reset for approved reinitialization; previous samples {}",
                    decision.warmup.samples()
                )),
                decision: Some(decision_json),
                required_approval_ref: None,
            })
        }
        RestoreKind::Unrecoverable => Ok(RestoreOutcome {
            kind: RestoreKind::Unrecoverable,
            state: reinitialized_state_at(engine, core_cursor)?,
            cursor: core_cursor,
            reason: decision.reason.clone(),
            approval_ref: None,
            detail: config.reinitialize_reason.clone().into_non_empty(),
            decision: Some(decision_json),
            required_approval_ref: decision.required_approval_ref.clone(),
        }),
    }
}

trait IntoNonEmpty {
    fn into_non_empty(self) -> Option<String>;
}

impl IntoNonEmpty for String {
    fn into_non_empty(self) -> Option<String> {
        if self.trim().is_empty() {
            None
        } else {
            Some(self)
        }
    }
}

fn restore_json(outcome: &RestoreOutcome) -> Json {
    Json::object()
        .set("outcome", Json::str(outcome.kind.as_str()))
        .set("cursor", Json::int(outcome.cursor as i64))
        .set("reason", Json::str(outcome.reason.clone()))
        .set(
            "approval_ref",
            match &outcome.approval_ref {
                Some(value) => Json::str(value.clone()),
                None => Json::Null,
            },
        )
        .set(
            "detail",
            match &outcome.detail {
                Some(value) => Json::str(value.clone()),
                None => Json::Null,
            },
        )
        .set(
            "warmup_required",
            Json::Bool(outcome.kind == RestoreKind::ApprovedReinitialization),
        )
        .set(
            "equivalent",
            Json::Bool(outcome.kind == RestoreKind::EquivalentRestore),
        )
        .set(
            "reinitialized",
            Json::Bool(outcome.kind == RestoreKind::ApprovedReinitialization),
        )
        .set(
            "unrecoverable",
            Json::Bool(outcome.kind == RestoreKind::Unrecoverable),
        )
        .set(
            "required_approval_ref",
            match &outcome.required_approval_ref {
                Some(value) => Json::str(value.clone()),
                None => Json::Null,
            },
        )
        .set(
            "decision",
            match &outcome.decision {
                Some(value) => value.clone(),
                None => Json::Null,
            },
        )
}

// ---------------------------------------------------------------------------------------
// Cross-generation occurrence dedup
// ---------------------------------------------------------------------------------------

/// Worker-side occurrence guard. The service/Reader guarantee ordering, but a reconnect or
/// a replay may re-deliver the same underlying occurrence under a different source
/// generation. The same occurrence must never update a component twice, and a generation
/// bump never creates new financial responsibility for an already-seen occurrence.
///
/// Book snapshots are exempt from the cross-generation rule: a re-snapshot is a controlled
/// book repair (idempotent state replacement), not a new occurrence of a financial fact.
struct OccurrenceDedup {
    last: BTreeMap<String, (u64, u64, String)>,
    seen: BTreeSet<(String, String)>,
    order: VecDeque<(String, String)>,
    capacity: usize,
    duplicates: u64,
    stale_generations: u64,
}

impl OccurrenceDedup {
    fn new(capacity: usize) -> OccurrenceDedup {
        OccurrenceDedup {
            last: BTreeMap::new(),
            seen: BTreeSet::new(),
            order: VecDeque::new(),
            capacity: capacity.max(64),
            duplicates: 0,
            stale_generations: 0,
        }
    }

    /// `true` = apply the event; `false` = duplicate/stale, skip it.
    fn accept(&mut self, event: &NormalizedMarketEvent) -> bool {
        let alias = event.binding.alias.clone();
        let key = (alias.clone(), event.native_occurrence_id.clone());
        if let Some((generation, sequence, occurrence)) = self.last.get(&alias) {
            if event.source_generation < *generation {
                self.stale_generations += 1;
                return false;
            }
            if event.source_generation == *generation {
                if event.source_sequence <= *sequence
                    || event.native_occurrence_id == *occurrence
                {
                    self.duplicates += 1;
                    return false;
                }
            } else if self.seen.contains(&key) {
                // Higher generation but the same underlying occurrence: it was already
                // counted under the earlier generation; never double count.
                self.duplicates += 1;
                return false;
            }
        }
        self.last.insert(
            alias,
            (
                event.source_generation,
                event.source_sequence,
                event.native_occurrence_id.clone(),
            ),
        );
        if self.seen.insert(key.clone()) {
            self.order.push_back(key);
            while self.order.len() > self.capacity {
                if let Some(old) = self.order.pop_front() {
                    self.seen.remove(&old);
                }
            }
        }
        true
    }

    fn to_json(&self) -> Json {
        Json::object()
            .set("duplicate_events", Json::int(self.duplicates as i64))
            .set(
                "stale_generation_events",
                Json::int(self.stale_generations as i64),
            )
            .set("window", Json::int(self.capacity as i64))
            .set(
                "last_by_source",
                Json::Object(
                    self.last
                        .iter()
                        .map(|(alias, (generation, sequence, occurrence))| {
                            (
                                alias.clone(),
                                Json::object()
                                    .set("generation", Json::int(*generation as i64))
                                    .set("sequence", Json::int(*sequence as i64))
                                    .set("occurrence", Json::str(occurrence.clone())),
                            )
                        })
                        .collect(),
                ),
            )
    }

    fn checkpoint(&self) -> Json {
        self.to_json().set("recent", Json::array(self.order.iter()
            .map(|(alias, id)| Json::array(vec![Json::str(alias), Json::str(id)])).collect()))
    }

    fn restore(&mut self, value: &Json) -> Result<()> {
        // Replay must preserve the observations already recorded in a clean
        // checkpoint. Older readers could omit the two diagnostic counters.
        let count = |key: &str| value.get(key).map(|_| value.uint_field::<u64>(key)).transpose();
        let duplicates = count("duplicate_events")?.unwrap_or(0);
        let stale_generations = count("stale_generation_events")?.unwrap_or(0);
        let last = value.get("last_by_source").and_then(Json::as_object)
            .ok_or_else(|| EconError::InvalidInput("missing source watermarks".into()))?;
        for (alias, v) in last {
            self.last.insert(alias.clone(), (v.uint_field("generation")?,
                v.uint_field("sequence")?, v.str_field("occurrence")?.into()));
        }
        let recent = value.get("recent").and_then(Json::as_array)
            .filter(|rows| rows.len() <= self.capacity).ok_or_else(|| EconError::InvalidInput("invalid occurrence window".into()))?;
        for row in recent {
            let pair = row.as_array().filter(|r| r.len() == 2).ok_or_else(|| EconError::InvalidInput("invalid occurrence pair".into()))?;
            let key = (pair[0].as_str().ok_or(EconError::Unsupported("occurrence alias"))?.to_owned(),
                       pair[1].as_str().ok_or(EconError::Unsupported("occurrence id"))?.to_owned());
            if !self.seen.insert(key.clone()) {
                return Err(EconError::InvalidInput("duplicate saved occurrence".into()));
            }
            self.order.push_back(key);
        }
        self.duplicates = duplicates;
        self.stale_generations = stale_generations;
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------
// I02: GAP / INVALID quality facts, declared dependency classification and decision gate
// ---------------------------------------------------------------------------------------

/// Trust state of one declared dependency after a market quality fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum DependencyState {
    /// Affected earlier but repaired by a valid complete book snapshot/bridge.
    Recovered,
    /// Affected; only a correct current-book snapshot/bridge repairs it (no fake price).
    NotReady,
    /// Affected; a new snapshot cannot repair it. An explicit gap fill / equivalent replay /
    /// approved reinitialization is required before dependent output is trusted again.
    Unrecoverable,
}

impl DependencyState {
    fn as_str(self) -> &'static str {
        match self {
            DependencyState::Recovered => "RECOVERED",
            DependencyState::NotReady => "NOT_READY",
            DependencyState::Unrecoverable => "UNRECOVERABLE",
        }
    }

    fn blocks(self) -> bool {
        self != DependencyState::Recovered
    }

    /// Severity order: Recovered < NotReady < Unrecoverable.
    fn worst(self, other: DependencyState) -> DependencyState {
        if other > self {
            other
        } else {
            self
        }
    }
}

fn is_book_channel(channel: ChannelKind) -> bool {
    matches!(
        channel,
        ChannelKind::BookSnapshot | ChannelKind::BookDelta | ChannelKind::Quote
    )
}

const QUALITY_EVIDENCE_KEPT: usize = 32;

/// Declared source/channel/component dependency classification for market quality facts.
///
/// A sibling snapshot may certify the current book without becoming a subscribed sample.
pub(crate) fn book_repair_image(binding: &SourceBinding, event: &NormalizedMarketEvent) -> bool {
    binding.channel == ChannelKind::BookDelta
        && event.kind == ChannelKind::BookSnapshot
        && event.binding.channel == ChannelKind::BookSnapshot
        && binding.venue == event.binding.venue
        && binding.product == event.binding.product
        && binding.instrument == event.binding.instrument
        && binding.authorized_scope == event.binding.authorized_scope
        && binding.schema_version == event.schema_version
        && binding.schema_version == event.binding.schema_version
        && event.continuity.status == QualityStatus::Complete
        && matches!(
            &event.payload,
            myrmeon_core::market::MarketPayload::Book { is_snapshot: true, bids, asks, .. }
                if bids.len().min(asks.len()) >= binding.required_depth.max(1) as usize
        )
}

/// A GAP/INVALID/partial fact is a *quality fact*, never a normal input: it is never applied
/// to component state. Instead it is classified against the strategy's declared dependencies:
/// current-book dependants can recover through a correct snapshot/bridge, while dependants
/// that need missing trade history / long windows / perp history cannot be cleared by a new
/// snapshot and stay `UNRECOVERABLE`. Completely unrelated dependencies keep running.
pub(crate) struct WorkerQuality {
    execution_market: (String, Product, String),
    bindings: BTreeMap<String, SourceBinding>,
    current_image: BTreeSet<String>,
    // Keep the original gap fact per source even after a book image is repaired.
    // A restarted engine may have checkpointed before that image.
    last_gap: BTreeMap<String, NormalizedMarketEvent>,
    last_repair: BTreeMap<String, NormalizedMarketEvent>,
    binding_channels: BTreeMap<String, ChannelKind>,
    instance_channels: BTreeMap<String, BTreeSet<ChannelKind>>,
    instance_aliases: BTreeMap<String, BTreeSet<String>>,
    dependents: BTreeMap<String, BTreeSet<String>>,
    rule_instances: BTreeSet<String>,
    rule_inputs: Vec<(String, BTreeSet<String>, BTreeSet<String>)>,
    rule_aliases: BTreeSet<String>,
    instance_states: BTreeMap<String, DependencyState>,
    alias_states: BTreeMap<String, DependencyState>,
    channel_states: BTreeMap<ChannelKind, DependencyState>,
    decision_channels: BTreeSet<ChannelKind>,
    gaps_observed: u64,
    invalid_observed: u64,
    partial_observed: u64,
    repair_events: u64,
    gated_steps: u64,
    suppressed_actions: u64,
    declared_instances: usize,
    evidence: VecDeque<Json>,
}

impl WorkerQuality {
    pub(crate) fn classify(
        bindings: &[SourceBinding],
        plan: Option<&CalculationPlan>,
        program: &Program,
        decision_triggers: &[ChannelKind],
        execution_market: (String, Product, String),
    ) -> WorkerQuality {
        let mut current_image = BTreeSet::new();
        let mut binding_channels = BTreeMap::new();
        for binding in bindings {
            binding_channels.insert(binding.alias.clone(), binding.channel);
        }
        let rule_inputs: Vec<_> = program.rules.iter().map(|rule| {
            let (instances, aliases) = rule_references(rule);
            (rule.id.clone(), instances, aliases)
        }).collect();
        let rule_instances = rule_inputs.iter().flat_map(|(_, ids, _)| ids.iter().cloned()).collect();
        let rule_aliases = rule_inputs.iter().flat_map(|(_, _, aliases)| aliases.iter().cloned()).collect();
        let mut instance_channels = BTreeMap::new();
        let mut instance_aliases = BTreeMap::new();
        let mut dependents: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut declared_instances = 0usize;
        if let Some(plan) = plan {
            declared_instances = plan.instances.len();
            let registry = myrmeon_core::strategy::builtins::registry().ok();
            for instance in &plan.instances {
                if registry.as_ref().is_some_and(|r| {
                    r.current_image_suffices(&instance.component_id, &instance.semantic_version)
                }) {
                    current_image.insert(instance.instance_id.clone());
                }
                let mut channels = BTreeSet::new();
                let mut aliases = BTreeSet::new();
                for input in &instance.inputs {
                    if let InputSource::SourceField { alias, .. } = &input.source {
                        if let Some(channel) = binding_channels.get(alias) {
                            channels.insert(*channel);
                        }
                        aliases.insert(alias.clone());
                    }
                }
                if channels.is_empty() {
                    // Zero-input components (e.g. funding_rate) declare their update channel
                    // in the factory descriptor; nothing is inferred from unrelated sources.
                    if let Some(descriptor) = registry.as_ref().and_then(|registry| {
                        registry.describe(&instance.component_id, &instance.semantic_version)
                    }) {
                        for channel in descriptor.update_channels {
                            channels.insert(channel);
                        }
                    }
                }
                instance_channels.insert(instance.instance_id.clone(), channels);
                instance_aliases.insert(instance.instance_id.clone(), aliases);
            }
            for (from, to) in &plan.edges {
                dependents.entry(from.clone()).or_default().insert(to.clone());
            }
            for instance in &plan.instances {
                for input in &instance.inputs {
                    if let InputSource::Upstream { instance_id, .. } = &input.source {
                        dependents
                            .entry(instance_id.clone())
                            .or_default()
                            .insert(instance.instance_id.clone());
                    }
                }
            }
        }
        let mut decision_channels: BTreeSet<ChannelKind> =
            decision_triggers.iter().copied().collect();
        if decision_channels.is_empty() {
            for binding in bindings {
                decision_channels.insert(binding.channel);
            }
        }
        // A pointwise consumer of a recursive EMA still needs its upstream history.
        let mut historical: Vec<_> = instance_channels
            .keys()
            .filter(|id| !current_image.contains(*id))
            .cloned()
            .collect();
        while let Some(id) = historical.pop() {
            if let Some(children) = dependents.get(&id) {
                for child in children {
                    if current_image.remove(child) {
                        historical.push(child.clone());
                    }
                }
            }
        }
        WorkerQuality {
            execution_market,
            bindings: bindings
                .iter()
                .map(|b| (b.alias.clone(), b.clone()))
                .collect(),
            current_image,
            last_gap: BTreeMap::new(),
            last_repair: BTreeMap::new(),
            binding_channels,
            instance_channels,
            instance_aliases,
            dependents,
            rule_instances,
            rule_inputs,
            rule_aliases,
            instance_states: BTreeMap::new(),
            alias_states: BTreeMap::new(),
            channel_states: BTreeMap::new(),
            decision_channels,
            gaps_observed: 0,
            invalid_observed: 0,
            partial_observed: 0,
            repair_events: 0,
            gated_steps: 0,
            suppressed_actions: 0,
            declared_instances,
            evidence: VecDeque::new(),
        }
    }

    /// Record a decision that the quality gate suppressed, exactly as the live Worker does.
    /// Replay still emits no accepted proposal for it; this only keeps the diagnostic counts
    /// comparable between the two execution paths.
    pub(crate) fn note_gated(&mut self, actions: u64) {
        self.gated_steps += 1;
        self.suppressed_actions += actions;
    }

    fn push_evidence(&mut self, record: Json) {
        if self.evidence.len() >= QUALITY_EVIDENCE_KEPT {
            self.evidence.pop_front();
        }
        self.evidence.push_back(record);
    }

    pub(crate) fn observe_depth_shortfall(&mut self, event: &NormalizedMarketEvent, required: u32) -> bool {
        if authoritative_depth(event).is_some_and(|depth| depth < required as usize) {
            let mut missing = event.clone();
            missing.continuity.status = QualityStatus::Partial;
            missing.continuity.reason = "DECLARED_DEPTH_SHORTFALL".into();
            self.observe_quality_fact("PARTIAL", &missing);
            return true;
        }
        false
    }

    /// Declared direct dependants of one source fact, closed over the plan's dataflow
    /// (upstream effects propagate to their downstream instances/strategies).
    fn affected_instances(&self, channel: ChannelKind, alias: &str) -> BTreeSet<String> {
        let mut roots: BTreeSet<String> = BTreeSet::new();
        for (instance, channels) in &self.instance_channels {
            if self
                .instance_aliases
                .get(instance)
                .is_none_or(|a| a.is_empty())
                && channels.contains(&channel)
            {
                roots.insert(instance.clone());
            }
        }
        for (instance, aliases) in &self.instance_aliases {
            if aliases.contains(alias) {
                roots.insert(instance.clone());
            }
        }
        let mut affected = roots.clone();
        let mut queue: VecDeque<String> = roots.into_iter().collect();
        while let Some(instance) = queue.pop_front() {
            if let Some(children) = self.dependents.get(&instance) {
                for child in children {
                    if affected.insert(child.clone()) {
                        queue.push_back(child.clone());
                    }
                }
            }
        }
        affected
    }

    /// Record a GAP / INVALID / partial quality fact against the declared dependencies.
    pub(crate) fn observe_quality_fact(&mut self, kind: &'static str, event: &NormalizedMarketEvent) {
        let channel = event.kind;
        let alias = event.binding.alias.clone();
        let book_recoverable = is_book_channel(channel);
        if self.last_gap.get(&alias).is_none_or(|old| {
            (old.source_generation, old.source_sequence)
                <= (event.source_generation, event.source_sequence)
        }) {
            self.last_gap.insert(alias.clone(), event.clone());
            self.last_repair.remove(&alias);
        }
        let fact_state = if book_recoverable {
            DependencyState::NotReady
        } else {
            DependencyState::Unrecoverable
        };
        let affected = self.affected_instances(channel, &alias);
        for instance in &affected {
            let state = if book_recoverable && self.current_image.contains(instance) {
                DependencyState::NotReady
            } else {
                DependencyState::Unrecoverable
            };
            let entry = self
                .instance_states
                .entry(instance.clone())
                .or_insert(DependencyState::Recovered);
            *entry = entry.worst(state);
        }
        let prior = self
            .channel_states
            .get(&channel)
            .copied()
            .unwrap_or(DependencyState::Recovered);
        self.channel_states.insert(channel, prior.worst(fact_state));
        let prior = self
            .alias_states
            .get(&alias)
            .copied()
            .unwrap_or(DependencyState::Recovered);
        self.alias_states.insert(alias.clone(), prior.worst(fact_state));
        match kind {
            "GAP" => self.gaps_observed += 1,
            "INVALID" => self.invalid_observed += 1,
            _ => self.partial_observed += 1,
        }
        let recovery = if book_recoverable {
            "BOOK_SNAPSHOT_BRIDGE"
        } else {
            "GAP_FILL_OR_EQUIVALENT_REPLAY_OR_APPROVED_REINITIALIZATION"
        };
        let historical_instances = affected.iter().filter(|id| {
            self.instance_states.get(*id) == Some(&DependencyState::Unrecoverable)
        });
        let rule_dependent = self.rule_instances.intersection(&affected).cloned().collect::<Vec<_>>();
        let dependent_rules = self.rule_inputs.iter().filter(|(_, instances, aliases)| {
            !instances.is_disjoint(&affected) || aliases.contains(&alias)
        }).map(|(rule, _, _)| Json::str(rule)).collect();
        let record = Json::object()
            .set("dependent_rules", Json::array(dependent_rules))
            .set("kind", Json::str(kind))
            .set("channel", Json::str(channel.as_str()))
            .set("alias", Json::str(alias))
            .set("occurrence", Json::str(event.native_occurrence_id.clone()))
            .set("generation", Json::int(event.source_generation as i64))
            .set("sequence", Json::int(event.source_sequence as i64))
            .set("quality_status", Json::str(event.continuity.status.as_str()))
            .set("reason", Json::str(event.continuity.reason.clone()))
            .set("recovery", Json::str(recovery))
            .set("unrecoverable_instances", Json::array(
                historical_instances.map(|id| Json::str(id.clone())).collect()
            ))
            .set(
                "affected_instances",
                Json::array(affected.iter().map(|id| Json::str(id.clone())).collect()),
            )
            .set(
                "rule_dependent_instances",
                Json::array(rule_dependent.iter().map(|id| Json::str(id.clone())).collect()),
            )
            .set(
                "unrelated_dependencies_continue",
                Json::Bool(affected.is_empty()),
            )
            .set("at_ns", Json::int(event.available_at_ns));
        self.push_evidence(record);
    }

    /// A complete book snapshot/bridge repairs only the current-book dependency family. It
    /// never clears trade-history/long-window/perp-history state: that would fabricate
    /// continuity. Recovery is evidence, not an automatic cleanup of the report.
    pub(crate) fn observe_complete_event(&mut self, event: &NormalizedMarketEvent) {
        if event.continuity.status != QualityStatus::Complete {
            return;
        }
        let snapshot = matches!(
            event.payload,
            myrmeon_core::market::MarketPayload::Book {
                is_snapshot: true,
                ..
            }
        );
        let pinned = matches!(event.payload, myrmeon_core::market::MarketPayload::Book { image: Some(_), .. });
        if !snapshot && !pinned {
            // A newly observed trade/rate is an exact point sample. It replaces a
            // pre-gap raw field, but cannot reconstruct missing history for an EMA.
            if !is_book_channel(event.kind) && self.alias_states.get(&event.binding.alias).is_some_and(|s| s.blocks())
                && self.last_gap.get(&event.binding.alias).is_some_and(|gap| {
                event.logical_time.timeline_id == gap.logical_time.timeline_id
                    && event.available_at_ns >= gap.available_at_ns
                    && (event.source_generation, event.source_sequence) > (gap.source_generation, gap.source_sequence)
            }) {
                self.alias_states.insert(event.binding.alias.clone(), DependencyState::Recovered);
                self.last_repair.insert(event.binding.alias.clone(), event.clone());
                self.repair_events += 1;
            }
            return;
        }
        let mut repaired_aliases = Vec::new();
        for (alias, state) in &mut self.alias_states {
            if *state != DependencyState::NotReady {
                continue;
            }
            let Some(gap) = self.last_gap.get(alias) else {
                continue;
            };
            let a = &gap.binding;
            // The repair contract is the strategy's declared binding depth, not the feed
            // adapter's requested capability depth. The event binding records what the feed
            // requested (e.g. publish_depth 5); using it here would permanently block a
            // strategy whose declared required depth is already satisfied by the snapshot.
            let expected = self.bindings.get(alias).unwrap_or(a);
            let b = &event.binding;
            if expected.venue == b.venue
                && expected.instrument == b.instrument
                && expected.product == b.product
                && expected.authorized_scope == b.authorized_scope
                && gap.provenance == event.provenance && gap.schema_version == event.schema_version
                && (snapshot || gap.continuity.reason == "DECLARED_DEPTH_SHORTFALL")
                && gap.logical_time.timeline_id == event.logical_time.timeline_id
                && (a.alias == b.alias
                    || book_repair_image(expected, event))
                && event.available_at_ns >= gap.available_at_ns
                && (event.source_generation, event.source_sequence)
                    >= (gap.source_generation, gap.source_sequence)
            {
                *state = DependencyState::Recovered;
                repaired_aliases.push(alias.clone());
            }
        }
        let mut repaired_channels = Vec::new();
        for (channel, state) in &mut self.channel_states {
            if *state == DependencyState::NotReady
                && !self
                    .alias_states
                    .iter()
                    .any(|(a, v)| v.blocks() && self.binding_channels.get(a) == Some(channel))
            {
                *state = DependencyState::Recovered;
                repaired_channels.push(channel.as_str());
            }
        }
        let remaining: BTreeSet<_> = self
            .alias_states
            .iter()
            .filter(|(_, v)| v.blocks())
            .filter_map(|(a, _)| {
                self.binding_channels
                    .get(a)
                    .map(|c| self.affected_instances(*c, a))
            })
            .flatten()
            .collect();
        let mut repaired_instances = Vec::new();
        for (id, state) in &mut self.instance_states {
            if *state == DependencyState::NotReady && !remaining.contains(id) {
                *state = DependencyState::Recovered;
                repaired_instances.push(id.clone());
            }
        }
        if repaired_channels.is_empty() && repaired_aliases.is_empty() && repaired_instances.is_empty() {
            return;
        }
        for alias in &repaired_aliases { self.last_repair.insert(alias.clone(), event.clone()); }
        self.repair_events += 1;
        let record = Json::object()
            .set("kind", Json::str("RECOVERED"))
            .set("channel", Json::str(event.kind.as_str()))
            .set("alias", Json::str(event.binding.alias.clone()))
            .set("occurrence", Json::str(event.native_occurrence_id.clone()))
            .set("repair", Json::str(if snapshot { "COMPLETE_BOOK_SNAPSHOT_BRIDGE" } else { "PINNED_DEPTH_RESTORED" }))
            .set(
                "repaired_channels",
                Json::array(repaired_channels.iter().map(|ch| Json::str(*ch)).collect()),
            )
            .set(
                "repaired_aliases",
                Json::array(repaired_aliases.iter().map(|alias| Json::str(alias.clone())).collect()),
            )
            .set(
                "repaired_instances",
                Json::array(repaired_instances.iter().map(|id| Json::str(id.clone())).collect()),
            )
            .set("at_ns", Json::int(event.available_at_ns));
        self.push_evidence(record);
    }

    fn gap_checkpoint(&self, manifest: Digest) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-worker-gap-checkpoint/1"))
            .set("manifest", Json::str(manifest.hex()))
            .set("repairs", Json::Object(self.last_repair.iter().map(|(alias, event)| (alias.clone(), event.to_json())).collect()))
            .set(
                "gaps",
                Json::array(self.last_gap.values().map(|e| e.to_json()).collect()),
            )
    }

    fn restore_gaps(&mut self, value: &Json, manifest: Digest) -> Result<()> {
        if value.str_field("schema")? != "myrmeon-worker-gap-checkpoint/1"
            || value.str_field("manifest")? != manifest.hex()
        {
            return Err(EconError::InvalidInput(
                "quality checkpoint identity mismatch".into(),
            ));
        }
        for raw in value
            .get("gaps")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidInput("missing quality facts".into()))?
        {
            let event = NormalizedMarketEvent::from_json(raw)?;
            let declared = self
                .bindings
                .get(&event.binding.alias)
                .ok_or_else(|| EconError::InvalidInput("undeclared saved GAP".into()))?;
            if declared.venue != event.binding.venue
                || declared.product != event.binding.product
                || declared.instrument != event.binding.instrument
            {
                return Err(EconError::InvalidInput("saved GAP source mismatch".into()));
            }
            self.observe_quality_fact("GAP", &event);
        }
        if let Some(rows) = value.get("repairs").and_then(Json::as_object) {
            for raw in rows.values() {
                self.observe_complete_event(&NormalizedMarketEvent::from_json(raw)?);
            }
        }
        Ok(())
    }

    /// For a step, gate only its common execution book or its triggering facts. Individual
    /// rule operands already carry UNKNOWN into the evaluator. Without a step, report
    /// whether *all* declared rule dependencies are trusted (aggregate health).
    pub(crate) fn gate(&self, triggers: Option<&[NormalizedMarketEvent]>) -> Option<Json> {
        let mut reasons: Vec<String> = Vec::new();
        let blocked_instances: Vec<String> = self
            .instance_states
            .iter()
            .filter(|(_, state)| state.blocks())
            .map(|(instance, _)| instance.clone())
            .collect();
        let blocked_aliases: Vec<String> = self
            .alias_states
            .iter()
            .filter(|(_, state)| state.blocks())
            .map(|(alias, _)| alias.clone())
            .collect();
        let blocked_channels: Vec<ChannelKind> = self
            .channel_states
            .iter()
            .filter(|(_, state)| state.blocks())
            .map(|(channel, _)| *channel)
            .collect();
        for instance in &blocked_instances {
            if triggers.is_none() && self.rule_instances.contains(instance) {
                reasons.push(format!("decision rule reads untrusted component output {instance}"));
            }
        }
        for alias in &blocked_aliases {
            if triggers.is_none() && self.rule_aliases.contains(alias) {
                reasons.push(format!("decision rule reads untrusted raw source {alias}"));
            }
        }
        let healthy_trigger = triggers.is_some_and(|events| events.iter().any(|event| {
            self.decision_channels.contains(&event.kind)
                && !self.alias_states.get(&event.binding.alias).is_some_and(|state| state.blocks())
        }));
        for alias in &blocked_aliases {
            let Some(gap) = self.last_gap.get(alias) else {
                continue;
            };
            let binding = &gap.binding;
            if is_book_channel(binding.channel)
                && binding.venue.as_str() == self.execution_market.0
                && binding.product == self.execution_market.1
                && binding.instrument.as_str() == self.execution_market.2
            {
                reasons.push(format!("execution book source {alias} is not trusted"));
            } else if !healthy_trigger && self.decision_channels.contains(&binding.channel)
                && triggers.is_none_or(|events| events.iter().any(|event| event.binding.alias == *alias))
            {
                reasons.push(format!("decision trigger source {alias} is not trusted"));
            }
        }
        if reasons.is_empty() {
            return None;
        }
        Some(
            Json::object()
                .set("reason", Json::str("QUALITY_DEPENDENCY_NOT_READY"))
                .set("details", Json::array(reasons.into_iter().map(Json::str).collect()))
                .set(
                    "blocked_instances",
                    Json::array(blocked_instances.into_iter().map(Json::str).collect()),
                )
                .set(
                    "blocked_aliases",
                    Json::array(blocked_aliases.into_iter().map(Json::str).collect()),
                )
                .set(
                    "blocked_channels",
                    Json::array(
                        blocked_channels
                            .into_iter()
                            .map(|channel| Json::str(channel.as_str()))
                            .collect(),
                    ),
                )
                .set(
                    "required_action",
                    Json::str(
                        "gap fill / equivalent replay / approved reinitialization before new risk",
                    ),
                ),
        )
    }

    pub(crate) fn apply_to(&self, engine: &mut ComponentPlanEngine) {
        for (id, state) in &self.instance_states { engine.set_input_untrusted(id, state.blocks()); }
        for (alias, state) in &self.alias_states { engine.set_source_untrusted(alias, state.blocks()); }
    }

    fn decision_ready(&self) -> bool {
        self.gate(None).is_none()
    }

    pub(crate) fn report(&self) -> Json {
        let states = |map: &BTreeMap<String, DependencyState>| {
            Json::Object(
                map.iter()
                    .map(|(key, state)| (key.clone(), Json::str(state.as_str())))
                    .collect(),
            )
        };
        Json::object()
            .set("schema", Json::str("myrmeon-worker-quality/1"))
            .set(
                "declared_component_instances",
                Json::int(self.declared_instances as i64),
            )
            .set("gaps_observed", Json::int(self.gaps_observed as i64))
            .set("invalid_observed", Json::int(self.invalid_observed as i64))
            .set("partial_observed", Json::int(self.partial_observed as i64))
            .set("repair_events", Json::int(self.repair_events as i64))
            .set(
                "gated_decision_steps",
                Json::int(self.gated_steps as i64),
            )
            .set(
                "suppressed_actions",
                Json::int(self.suppressed_actions as i64),
            )
            .set("decision_ready", Json::Bool(self.decision_ready()))
            .set("readiness_scope", Json::str("ALL_DECLARED_DECISION_DEPENDENCIES"))
            .set(
                "gate",
                match self.gate(None) {
                    Some(gate) => gate,
                    None => Json::Null,
                },
            )
            .set("instance_states", states(&self.instance_states))
            .set("alias_states", states(&self.alias_states))
            .set(
                "channel_states",
                Json::Object(
                    self.channel_states
                        .iter()
                        .map(|(channel, state)| {
                            (channel.as_str().to_string(), Json::str(state.as_str()))
                        })
                        .collect(),
                ),
            )
            .set(
                "recent_evidence",
                Json::array(self.evidence.iter().cloned().collect()),
            )
            .set(
                "recovery_contract",
                Json::object()
                    .set("current_book", Json::str("COMPLETE_SNAPSHOT_BRIDGE"))
                    .set(
                        "trade_history_long_window",
                        Json::str("GAP_FILL_OR_EQUIVALENT_REPLAY_OR_APPROVED_REINITIALIZATION"),
                    )
                    .set(
                        "note",
                        Json::str(
                            "a GAP/INVALID fact is never applied as a normal input; only a proven repair clears a NOT_READY dependency and UNRECOVERABLE is never auto-cleared",
                        ),
                    ),
            )
    }
}

fn rule_references(rule: &myrmeon_core::strategy::Rule) -> (BTreeSet<String>, BTreeSet<String>) {
    fn walk_operand(
        operand: &Operand,
        instances: &mut BTreeSet<String>,
        aliases: &mut BTreeSet<String>,
    ) {
        match operand {
            Operand::Select{when,yes,no} => {
                walk_expr(when,instances,aliases);
                for branch in yes.iter().chain(no.iter()) { walk_operand(branch,instances,aliases); }
            }
            Operand::RustCall(call) => {
                for input in call.inputs() {walk_operand(input,instances,aliases);}
            }
            Operand::AdaptiveEma {input,period,..} => {
                walk_operand(input,instances,aliases);
                walk_operand(period,instances,aliases);
            }
            Operand::Calc { left, right, .. } => {
                walk_operand(left, instances, aliases);
                walk_operand(right, instances, aliases);
            }
            Operand::Component { instance_id } => {
                instances.insert(instance_id.clone());
            }
            Operand::RawField { alias, .. } => {
                aliases.insert(alias.clone());
            }
            _ => {}
        }
    }

    fn walk_expr(
        expr: &Expr,
        instances: &mut BTreeSet<String>,
        aliases: &mut BTreeSet<String>,
    ) {
        match expr {
            Expr::Always => {}
            Expr::Compare { left, right, .. } => {
                walk_operand(left, instances, aliases);
                walk_operand(right, instances, aliases);
            }
            Expr::And(items) | Expr::Or(items) => {
                for item in items {
                    walk_expr(item, instances, aliases);
                }
            }
            Expr::Not(inner) => walk_expr(inner, instances, aliases),
        }
    }

    let mut instances = BTreeSet::new();
    let mut aliases = BTreeSet::new();
    {
        walk_expr(&rule.when, &mut instances, &mut aliases);
        use myrmeon_core::strategy::RuleAction;
        let mut add = |v:&Operand|walk_operand(v,&mut instances,&mut aliases);
        match &rule.action {
            RuleAction::Custom(spec) => spec.inputs.values().for_each(&mut add),
            RuleAction::SetState { value, .. } | RuleAction::TargetPosition {quantity:value, ..} => add(value),
            RuleAction::Protect {stop,take,..} => {add(stop);add(take);}
            RuleAction::BuyFakBudget {total_pusd,..} => add(total_pusd),
            RuleAction::PlaceNative {price,quantity,total_pusd,dynamic,..} => {
                for v in [price,quantity,total_pusd].into_iter().flatten(){add(v);}
                if let Some(term)=dynamic {add(&term.value);}
            }
            _=>{}
        }
    }
    (instances, aliases)
}

fn parse_account_view(account: Option<&Json>) -> Result<AccountView> {
    let Some(account) = account else {
        return Ok(AccountView::default());
    };
    Ok(AccountView {
        economic: account.get("economic").and_then(myrmeon_core::strategy::EconomicInputs::decode),
        cash_free: account
            .get("cash_free")
            .and_then(Json::as_str)
            .map(Cash::parse)
            .transpose()?
            .unwrap_or(Cash::ZERO)
            .raw(),
        base_free: account
            .get("base_free")
            .and_then(Json::as_str)
            .map(Cash::parse)
            .transpose()?
            .unwrap_or(Cash::ZERO)
            .raw(),
        position: account.get("position").and_then(Json::as_str)
            .map(Cash::parse).transpose()?.unwrap_or(Cash::ZERO).raw(),
        projected_position: account.get("projected_position").and_then(Json::as_str)
            .and_then(|v| Cash::parse(v).ok()).map(Cash::raw),
        economic_revision: account
            .get("economic_revision")
            .and_then(Json::as_i64)
            .unwrap_or(0) as u64,
    })
}

fn checkpoint_account(account: AccountView) -> Json {
    Json::object()
        .set("cash_free", Json::str(Cash::from_raw(account.cash_free).to_canonical()))
        .set("base_free", Json::str(Cash::from_raw(account.base_free).to_canonical()))
        .set("position", Json::str(Cash::from_raw(account.position).to_canonical()))
        .set("projected_position", account.projected_position.map(|p| Json::str(Cash::from_raw(p).to_canonical())).unwrap_or(Json::Null))
        .set("economic_revision", Json::int(account.economic_revision as i64))
}

/// A fresh account witness must round-trip exactly. Older market views may omit fields.
pub(crate) fn parse_paused_account(value: &Json) -> Result<AccountView> {
    let account = parse_account_view(Some(value))?;
    if account.projected_position != Some(account.position) || account.position < 0
        || account.base_free != account.position || account.cash_free < 0
        || value.uint_field::<u64>("economic_revision").is_err()
        || checkpoint_account(account) != *value {
        return Err(EconError::Conflict { what: "invalid paused PAPER account" });
    }
    Ok(account)
}

pub(crate) fn typed_trigger_origin(
    events: &[NormalizedMarketEvent],
    channels: &BTreeSet<ChannelKind>,
    carrier_occurrence: &str,
) -> (&'static str, String) {
    let mut origins = BTreeMap::new();
    for event in events
        .iter()
        .filter(|event| channels.contains(&event.kind))
    {
        origins.insert(event.logical_occurrence(), event.kind.as_str());
    }
    match origins.len() {
        0 => ("BOOK", carrier_occurrence.to_owned()),
        1 => {
            let (id, channel) = origins.pop_first().unwrap();
            (channel, id)
        }
        _ => (
            "MARKET_BATCH",
            Json::array(origins.into_keys().map(Json::str).collect()).canonical_string(),
        ),
    }
}

/// Build an exact-cut carrier for a typed-event step when no live cut has arrived yet.
/// The carrier is the real exact boundary (the last pinned cut when the service relayed
/// one, otherwise the event's own exact identity); it never fabricates book levels.
pub(crate) fn carrier_from_events(
    events: &[NormalizedMarketEvent],
    boundary: Option<&ExactCutRef>,
    cut_deadline_ns: i64,
) -> Result<MarketCut> {
    let first = events
        .first()
        .ok_or_else(|| EconError::InvalidInput("typed frame carries no events".into()))?;
    if events.iter().any(|event| event.logical_time.timeline_id != first.logical_time.timeline_id) {
        return Err(EconError::InvalidInput("typed frame carries multiple timelines".into()));
    }
    let multiple_markets = events.iter().any(|event| {
        event.binding.venue != first.binding.venue || event.binding.product != first.binding.product
            || event.binding.instrument != first.binding.instrument
    });
    if boundary.is_some() && multiple_markets {
        return Err(EconError::InvalidInput("typed frame mixes market origins under one exact cut".into()));
    }
    // An explicit multi-source frame can share a decision boundary without
    // inheriting a source-specific execution price. A carrier has no ladder.
    if multiple_markets && events.iter().any(|event| event.available_at_ns != first.available_at_ns) {
        return Err(EconError::InvalidInput("cross-market batch requires one availability boundary".into()));
    }
    if let Some(reference) = boundary {
        if reference.scope.as_str()
            != format!(
                "{}-{}",
                first.binding.venue.as_str(),
                first.binding.instrument.as_str()
            )
            || reference.logical_time.timeline_id != first.logical_time.timeline_id
            || events.iter().any(|e| {
                reference.available_at_ns > e.available_at_ns
                    || reference.source_generation != e.source_generation
            })
        {
            return Err(EconError::InvalidInput(
                "typed frame exact boundary belongs to another source, time or generation".into(),
            ));
        }
    }
    let cut_ref = match boundary {
        Some(reference) => reference.clone(),
        None => ExactCutRef {
            scope: ScopeId::new(format!(
                "{}-{}",
                first.binding.venue.as_str(),
                first.binding.instrument.as_str()
            ))?,
            source_generation: first.source_generation,
            apply_sequence: first.source_sequence,
            source_identity: first.native_occurrence_id.clone(),
            schedule_digest: Digest::of(b"myrmeon-worker-typed-boundary/1"),
            rules_version: first.rules_version.clone(),
            occurred_at_ns: first.occurred_at_ns,
            received_at_ns: first.received_at_ns,
            available_at_ns: first.available_at_ns,
            logical_time: first.logical_time.clone(),
            // Market-workspace configured schedule boundary (legacy configs default to the
            // historical 5s so frozen experiment identities stay byte-identical). This is
            // the frozen cut identity, never a per-order deadline.
            original_deadline_ns: first.available_at_ns.saturating_add(cut_deadline_ns),
        },
    };
    Ok(MarketCut {
        venue: first.binding.venue.clone(),
        instrument: first.binding.instrument.clone(),
        cut_ref,
        bids: Vec::new(),
        asks: Vec::new(),
        last_price: None,
    })
}

// ---------------------------------------------------------------------------------------
// Worker runtime: independent consumer of the bounded FIFO
// ---------------------------------------------------------------------------------------

/// A failed frame write leaves the peer's frame position unknown. Even if the socket later
/// becomes writable, it must not carry another proposal or catch-up proof. This state belongs
/// to one connection and is never reset on a recoverable component-step error.
#[derive(Default)]
struct WorkerFrameSender {
    failed: bool,
}

impl WorkerFrameSender {
    fn send(&mut self, stream: &mut impl std::io::Write, frame: &Json) -> myrmeon_platform::ipc::IpcResult<()> {
        if self.failed {
            return Err(myrmeon_platform::ipc::IpcError::Closed);
        }
        let result = write_frame_to(stream, frame);
        if result.is_err() {
            self.failed = true;
        }
        result
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CleanRestore {
    None,
    Inspection,
    PausedPaper,
}

fn clean_restore_kind(installed: &Json, config: &WorkerConfig, policy: &str, resume: Option<&Json>) -> Result<CleanRestore> {
    let clean = installed.get("clean_restore_only") == Some(&Json::Bool(true));
    if installed.get("paused_paper_resume") != Some(&Json::Bool(true)) {
        return Ok(if clean { CleanRestore::Inspection } else { CleanRestore::None });
    }
    let refused = || EconError::Conflict { what: "paused PAPER requires an idle deterministic clean restore" };
    let saved = resume.ok_or_else(refused)?;
    let recovery = installed.get("worker_recovery").ok_or_else(refused)?;
    #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    let reviewed = paused_fills::authorized(installed, config) || reviewed_events::authorized(config);
    #[cfg(not(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures")))]
    let reviewed = reviewed_events::authorized(config);
    if !clean || !installed.bool_field("managed_recovery_required")?
        || config.mode != Mode::Paper || config.program.requires_external_strategy() && !reviewed
        || policy != "DETERMINISTIC_COMPONENTS" || saved.str_field("paper_recovery_policy")? != policy
        || installed.get("model_adoption_protocol").is_some()
        || !recovery.bool_field("clean_cross_service_restore")? || recovery.bool_field("same_epoch")?
        || recovery.int_field("replay_frames")? != 0
        || !recovery.get("original_receipts").and_then(Json::as_array).is_some_and(|rows| rows.is_empty())
        || saved.get("pending_decisions") != Some(&Json::object())
        || ["model_adoption_protocol", "model_adoptions", "adoption_confirmations", "model_candidates"]
            .iter().any(|key| saved.get(key).is_some())
    {
        return Err(refused());
    }
    Ok(CleanRestore::PausedPaper)
}

struct WorkerRuntime {
    config: WorkerConfig,
    engine: WorkerEngine,
    state: WorkerState,
    clock: CutClock,
    bindings: Vec<SourceBinding>,
    required_depth: BTreeMap<String, u32>,
    source_cuts: BTreeMap<(String, String, String), MarketCut>,
    last_account: AccountView,
    #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    observer: Option<managed_observer::Observer>,
    dedup: OccurrenceDedup,
    /// I02: quality-fact classification and decision gate over declared dependencies.
    quality: WorkerQuality,
    background: BackgroundWriter,
    trace: Option<TraceWriter>,
    lag_sample: Option<crate::lag_sample::Sampler>,
    trace_enabled: bool,
    /// Retained write half of the service connection (proposals only; market reads live on
    /// the independent consumer thread).
    stream: TcpStream,
    frame_sender: WorkerFrameSender,
    auth_generation: u64,
    capital_dispatch_generation: bool,
    /// Digest of the installed manifest/artifact this process actually runs; the persisted
    /// private-state envelope is bound to it.
    installed_manifest_digest: Digest,
    /// Core accepted decision cursor announced with WORKER_INSTALLED (the restore anchor).
    core_accepted_cursor: u64,
    recovery_scope: String,
    paper_recovery_policy: &'static str,
    adoption_protocol: ManagedAdoptionProtocol,
    checkpoint_watermark_enabled: bool,
    // Available only after durable managed recovery negotiated a live reader.
    catch_up_queue: Option<Arc<MessageQueue>>,
    service_epoch: u64,
    input_cursor: u64,
    /// Identity of the exact managed Worker installation (never supplied by an ACK itself).
    checkpoint_program_digest: Option<Digest>,
    checkpoint_owner_session: u64,
    checkpoint_auth_generation: u64,
    /// The latest committed generation awaiting Service verification; retransmitted on a
    /// bounded interval, replaced in place, never queued.
    checkpoint_pending_ack: Option<PendingCommitAck>,
    checkpoint_verified_generation: u64,
    publication_dirty: bool,
    last_local_generation: u64,
    replay_checkpoint_owner: Option<u64>,
    model_admissions: crate::worker_adoption::Admissions,
    /// R9 03: normal-STOP final boundary negotiated by the Service. The Service only
    /// sends it after the STOP fence is durable and no further ordered input will follow.
    final_boundary: Option<Json>,
    final_generation: Option<u64>,
    final_boundary_started: Option<Instant>,
    last_decision_key: Option<String>,
    pending_decisions: BTreeMap<String, Digest>,
    original_receipts: BTreeMap<String, (Digest, DecisionReceipt)>,
    clean_restore: CleanRestore,
    replaying: bool,
    proposals: u64,
    skipped_no_decision: u64,
    skipped_no_events: u64,
    receipts: u64,
    receipt_dispositions: BTreeMap<String, u64>,
    cut_ordinal: u64,
    typed_ordinal: u64,
    /// Diagnostic cut-arrival timing for the optional per-event trace. This never affects
    /// decision, quality or financial behavior.
    last_cut_published_utc_ns: Option<i64>,
    last_cut_handled_wall_ns: Option<i64>,
    events_applied: u64,
    gap_events: u64,
    partial_events: u64,
    undeclared_events: u64,
    depth_shortfall_events: u64,
    engine_errors: u64,
    carrier_from_boundary: u64,
}

impl WorkerRuntime {
    fn observe_model_publication(&mut self) -> Result<bool> {
        if self.paper_recovery_policy != "CANDLE_CPU_ASYNC_ADOPTION" { return Ok(false); }
        let WorkerEngine::Component(engine) = &mut self.engine else { return Err(crate::worker_adoption::conflict()); };
        let candidate = engine.take_candidate_checkpoint_request();
        if !engine.adoption_publication_needed() { return Ok(candidate); }
        if self.replaying || self.input_cursor == 0 { return Err(crate::worker_adoption::conflict()); }
        let adoptions = engine.take_adoptions();
        for fact in adoptions.as_array().ok_or_else(crate::worker_adoption::conflict)? {
            let instance = fact.str_field("instance")?.to_owned();
            let fact = fact.clone().set("scope", Json::str(&self.recovery_scope))
                .set("manifest_digest", Json::str(self.installed_manifest_digest.hex()))
                .set("adoption_cursor", Json::int(self.input_cursor as i64));
            let id = crate::worker_adoption::fact_id(&fact)?;
            let fact = fact.set("adoption_id", Json::str(id));
            engine.bind_adoption(&instance, &fact)?;
            self.model_admissions.confirmations.remove(&instance);
            self.model_admissions.facts.insert(instance, fact);
        }
        Ok(true)
    }

    fn observe_candidate_commit(&mut self, watermark: &Json, generation: u64) -> Result<()> {
        let Some(rows) = watermark.get("model_candidates").and_then(Json::as_array) else { return Ok(()); };
        let WorkerEngine::Component(engine) = &mut self.engine else { return Err(crate::worker_adoption::conflict()); };
        for row in rows {
            engine.on_candidate_durable(row.str_field("instance")?, generation, row.str_field("candidate_id")?);
        }
        Ok(())
    }

    fn accept_adoption_confirmation(&mut self, message: &Json, generation: u64) -> Result<()> {
        let Some(rows) = message.get("model_adoptions") else { return Ok(()); };
        let conflict = crate::worker_adoption::conflict;
        if message.str_field("schema")? != "myrmeon-worker-checkpoint-verified/2"
            || message.str_field("verified_by")? != "SERVICE_TRUSTED_ROOT_REAL_FILE_READBACK"
            || message.uint_field::<u64>("worker_input_cursor")? != self.input_cursor {
            return Err(conflict());
        }
        let owner = message.uint_field::<u64>("owner_session")?;
        if message.str_field("scope")? != self.recovery_scope
            || message.str_field("manifest_digest")? != self.installed_manifest_digest.hex()
            || message.str_field("strategy")? != self.config.strategy_id
            || message.get("program_digest").and_then(Json::as_str).map(Digest::parse_hex).transpose()? != self.checkpoint_program_digest
            || message.uint_field::<u64>("service_epoch")? != self.service_epoch
            || message.uint_field::<u64>("auth_generation")? != self.checkpoint_auth_generation
            || !(owner == self.checkpoint_owner_session || self.replaying && Some(owner) == self.replay_checkpoint_owner) {
            self.background.note_ack_ignored();
            return Ok(());
        }
        let file = Digest::parse_hex(message.str_field("file_digest")?)?;
        let head: u64 = message.uint_field("input_cursor")?;
        if head >= self.input_cursor || generation == 0
            || (!self.replaying && generation > self.last_local_generation) { return Err(conflict()); }
        let WorkerEngine::Component(engine) = &mut self.engine else { return Err(conflict()); };
        let rows = rows.as_array().filter(|r| !r.is_empty()).ok_or_else(conflict)?;
        // Validate the entire message before opening any instance's gate.
        for row in rows {
            let instance = row.str_field("instance")?;
            let Some(fact) = self.model_admissions.facts.get(instance) else { continue; };
            if fact.str_field("adoption_id")? != row.str_field("adoption_id")? { continue; }
            if row != fact || head < row.uint_field::<u64>("adoption_cursor")?
                || generation <= row.uint_field::<u64>("payload_generation")? { return Err(conflict()); }
        }
        for row in rows {
            let instance = row.str_field("instance")?;
            if self.model_admissions.facts.get(instance) != Some(row) { continue; }
            let id = row.str_field("adoption_id")?;
            engine.confirm_adoption(instance, id, self.input_cursor, generation)?;
            let prior = self.model_admissions.confirmations.get(instance);
            if prior.is_some_and(|p| p.uint_field::<u64>("checkpoint_generation").is_ok_and(|g| g >= generation)) { continue; }
            let d = prior.map(|p| p.int_field("confirmed_input_cursor")).transpose()?.unwrap_or(self.input_cursor as i64);
            self.model_admissions.confirmations.insert(instance.to_owned(), Json::object()
                .set("instance", Json::str(instance)).set("adoption_id", Json::str(id))
                .set("confirmed_input_cursor", Json::int(d)).set("checkpoint_generation", Json::int(generation as i64))
                .set("file_digest", Json::str(file.hex())));
        }
        Ok(())
    }

    fn restore_model_admissions(&mut self, resume: &Json, generation: u64) -> Result<()> {
        if self.paper_recovery_policy != "CANDLE_CPU_ASYNC_ADOPTION" { return Ok(()); }
        let conflict = crate::worker_adoption::conflict;
        crate::worker_adoption::verified_facts(resume, &self.installed_manifest_digest.hex(), generation)?;
        let WorkerEngine::Component(engine) = &self.engine else { return Err(conflict()); };
        let state = engine.adoption_state();
        for fact in resume.get("model_adoptions").and_then(Json::as_array).into_iter().flatten() {
            let instance = fact.str_field("instance")?;
            self.model_admissions.facts.insert(instance.to_owned(), fact.clone());
        }
        for c in resume.get("adoption_confirmations").and_then(Json::as_array).into_iter().flatten() {
            self.model_admissions.confirmations.insert(c.str_field("instance")?.to_owned(), c.clone());
        }
        let mut count = 0;
        for (instance, component) in state.as_object().ok_or_else(conflict)? {
            let Some(record) = component.get("adoption").filter(|r| *r != &Json::Null) else { continue; };
            let fact = self.model_admissions.facts.get(instance).ok_or_else(conflict)?;
            let confirmation = self.model_admissions.confirmations.get(instance);
            if record.get("scoped_fact") != Some(fact) || record.bool_field("confirmed")? != confirmation.is_some()
                || record.get("confirmed_input_cursor").and_then(Json::as_i64) != confirmation.and_then(|c| c.get("confirmed_input_cursor")).and_then(Json::as_i64)
                || record.get("confirmed_generation").and_then(Json::as_i64) != confirmation.and_then(|c| c.get("checkpoint_generation")).and_then(Json::as_i64) {
                return Err(conflict());
            }
            count += 1;
        }
        if count != self.model_admissions.facts.len() { return Err(conflict()); }
        Ok(())
    }


    fn coalesced_checkpoint_policy(&self) -> bool {
        // The async-at-disconnect policy cannot replay arbitrary model publication
        // timing. Retain its old receipt checkpoint contract until B2 is implemented.
        self.checkpoint_watermark_enabled && matches!(self.paper_recovery_policy,
            "DETERMINISTIC_COMPONENTS" | "CANDLE_CPU_ONLINE" | "CANDLE_CPU_EVENT_BOUNDARY" | "CANDLE_CPU_ASYNC_ADOPTION")
    }

    fn send_committed_state(&mut self, watermark: Json) -> Result<()> {
        let generation = watermark.get("checkpoint_generation").and_then(Json::as_i64)
            .unwrap_or(0).max(0) as u64;
        self.last_local_generation = generation;
        self.observe_candidate_commit(&watermark, generation)?;
        self.send_runtime_frame(&watermark, "worker checkpoint watermark")?;
        self.background.note_ack_sent();
        self.checkpoint_pending_ack = Some(PendingCommitAck {
            ack: watermark, generation, sent_at: Instant::now(), attempts: 0,
        });
        Ok(())
    }

    // Replay suppresses intermediate saves. Pin the first post-replay image until
    // the Service has read that exact file, even if new inputs are already queued.
    fn wait_for_catch_up_checkpoint(&mut self, queue: &MessageQueue, deadline: Instant) -> Result<()> {
        let mut sent = None;
        while Instant::now() < deadline {
            if sent.is_none() {
                if let Some(commit) = self.background.take_committed_state() {
                    if commit.uint_field::<u64>("checkpoint_generation")? <= self.last_local_generation
                        || commit.uint_field::<u64>("input_cursor")? != self.input_cursor
                        || commit.uint_field::<u64>("accepted_cursor")? != self.state.accepted_cursor
                        || commit.bool_field("clean_close")?
                    {
                        return Err(EconError::Conflict { what: "managed Worker catch-up checkpoint mismatch" });
                    }
                    sent = Some(Instant::now());
                    self.send_committed_state(commit)?;
                }
            } else {
                self.retry_checkpoint_ack()?;
            }
            let timeout = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(50));
            let Some(next) = queue.poll_matching(timeout, Some(sent.unwrap_or_else(Instant::now))) else {
                return Err(EconError::Conflict { what: "managed Worker disconnected during catch-up verification" });
            };
            let Some((reply, _)) = next else { continue; };
            let Some(pending) = self.checkpoint_pending_ack.as_ref() else { continue; };
            if reply.str_field("type") == Ok("WORKER_CHECKPOINT_REJECTED") {
                if reply.str_field("reason") == Ok("CHECKPOINT_VERIFICATION_PENDING")
                    || ["scope", "manifest_digest", "service_epoch", "checkpoint_generation"].iter()
                        .any(|key| reply.get(key) != pending.ack.get(key)) {
                    self.background.note_ack_ignored();
                    continue;
                }
                self.background.note_ack_rejected();
                return Err(EconError::Conflict { what: "managed Worker catch-up checkpoint rejected" });
            }
            if reply != crate::service::checkpoint_reply_verified(&pending.ack) {
                self.background.note_ack_rejected();
                continue;
            }
            if Instant::now() >= deadline { break; }
            let generation = pending.generation;
            self.handle_checkpoint_control(&reply)?;
            if self.checkpoint_pending_ack.is_none() && self.checkpoint_verified_generation == generation {
                return Ok(());
            }
        }
        Err(EconError::Conflict { what: "managed Worker catch-up checkpoint verification timed out" })
    }

    /// The bounded Service round-trip for the latest same-generation acknowledgement. One
    /// slot, one interval, a small attempt cap: a lost ACK cannot grow an unbounded queue and
    /// a duplicate is idempotent at the Service.
    fn retry_checkpoint_ack(&mut self) -> Result<()> {
        let Some(pending) = self.checkpoint_pending_ack.as_mut() else { return Ok(()) };
        if pending.attempts >= CHECKPOINT_ACK_MAX_ATTEMPTS
            || pending.sent_at.elapsed() < CHECKPOINT_ACK_RETRY_INTERVAL
        { return Ok(()); }
        let ack = pending.ack.clone();
        pending.attempts += 1;
        pending.sent_at = Instant::now();
        self.background.note_ack_retried();
        self.send_runtime_frame(&ack, "worker checkpoint watermark retry")
    }

    /// Service verification result for the commit extension. A verified message is only
    /// allowed to clear its own generation; a stale duplicate is observable and harmless.
    fn handle_checkpoint_control(&mut self, message: &Json) -> Result<()> {
        let kind = message.str_field("type")?;
        let generation = message
            .get("checkpoint_generation")
            .and_then(Json::as_i64)
            .and_then(|value| u64::try_from(value).ok());
        let matches_scope = message.str_field("scope").ok() == Some(self.recovery_scope.as_str())
            && message.int_field("service_epoch").ok() == Some(self.service_epoch as i64);
        if kind == "WORKER_CHECKPOINT_REJECTED" {
            // A rejection only applies to the one outstanding commit of this exact
            // installation. Unknown/stale/foreign rejections are observable but must not
            // consume the pending slot nor be counted as a rejection of it.
            let applies = matches_scope && message.str_field("reason") != Ok("CHECKPOINT_VERIFICATION_PENDING")
                && self.checkpoint_pending_ack.as_ref().is_some_and(|pending| generation == Some(pending.generation));
            if applies {
                self.background.note_ack_rejected();
                self.checkpoint_pending_ack = None;
            } else {
                self.background.note_ack_ignored();
            }
            let reason = message.str_field("reason").unwrap_or("CHECKPOINT_COMMIT_REJECTED");
            self.background.log(&Json::object()
                .set("kind", Json::str(if applies { "CHECKPOINT_COMMIT_REJECTED" } else { "CHECKPOINT_COMMIT_REJECTION_IGNORED" }))
                .set("reason", Json::str(reason))
                .set("checkpoint_generation", generation.map_or(Json::Null, |g| Json::int(g as i64))));
            return Ok(());
        }
        let Some(generation) = generation else { self.background.note_ack_ignored(); return Ok(()); };
        self.accept_adoption_confirmation(message, generation)?;
        let verified = matches_scope
            && message.str_field("manifest_digest").ok()
                == Some(self.installed_manifest_digest.hex().as_str())
            && self.checkpoint_pending_ack.as_ref().is_some_and(|pending| pending.generation == generation);
        if !verified {
            // A stale/other-generation verification cannot clear a newer pending commit.
            // It is still observable: duplicates/old generations are rejected traffic.
            self.background.note_ack_rejected();
            return Ok(());
        }
        self.checkpoint_pending_ack = None;
        self.checkpoint_verified_generation = self.checkpoint_verified_generation.max(generation);
        self.background.note_ack_verified();
        Ok(())
    }

    /// R9 03: accept the Service-sourced FINAL_INPUT_BOUNDARY only after every earlier
    /// ordered input on this socket has been consumed. A boundary that arrives "early"
    /// (inputs still in flight) is explicitly rejected; the Service retransmits it, it is
    /// never allowed to overtake or drop older frames.
    fn handle_final_boundary(&mut self, message: &Json) -> Result<()> {
        let identity_ok = message.str_field("scope").ok() == Some(self.recovery_scope.as_str())
            && message.int_field("service_epoch").ok() == Some(self.service_epoch as i64)
            && message.str_field("manifest_digest").ok()
                == Some(self.installed_manifest_digest.hex().as_str())
            && message.int_field("owner_session").ok() == Some(self.checkpoint_owner_session as i64)
            && message.int_field("auth_generation").ok() == Some(self.checkpoint_auth_generation as i64);
        let cursor = message.get("input_cursor").and_then(Json::as_i64)
            .and_then(|value| u64::try_from(value).ok());
        let accepted = message.get("accepted_cursor").and_then(Json::as_i64)
            .and_then(|value| u64::try_from(value).ok());
        if !identity_ok {
            return self.send_final_boundary_rejected("FINAL_BOUNDARY_IDENTITY_MISMATCH");
        }
        let (Some(cursor), Some(accepted)) = (cursor, accepted) else {
            return self.send_final_boundary_rejected("FINAL_BOUNDARY_CURSOR_INVALID");
        };
        if cursor != self.input_cursor || accepted != self.state.accepted_cursor {
            // The boundary exists but inputs/receipts are still being drained. Rejecting
            // is safe: no further input is admitted after the Service STOP fence and the
            // same boundary is retransmitted until the drain reaches it.
            return self.send_final_boundary_rejected("FINAL_BOUNDARY_PENDING_INPUTS");
        }
        if self.final_boundary.is_some() {
            return Ok(());
        }
        self.final_boundary = Some(message.clone());
        self.final_boundary_started = Some(Instant::now());
        // A candidate that never became the active model cannot survive a clean boundary.
        // Seal the same state the replacement will load while leaving every actual adoption intact.
        if self.paper_recovery_policy == "CANDLE_CPU_ASYNC_ADOPTION" {
            if let WorkerEngine::Component(engine) = &mut self.engine {
                engine.discard_unadopted_candidates();
            }
        }
        self.background.save_final(self.private_state_envelope(true));
        self.send_runtime_frame(
            &protocol::message("FINAL_INPUT_BOUNDARY_ACK")
                .set("scope", Json::str(self.recovery_scope.clone()))
                .set("strategy", Json::str(self.config.strategy_id.clone()))
                .set("manifest_digest", Json::str(self.installed_manifest_digest.hex()))
                .set("program_digest", self.checkpoint_program_digest
                    .map(|digest| Json::str(digest.hex())).unwrap_or(Json::Null))
                .set("service_epoch", Json::int(self.service_epoch as i64))
                .set("owner_session", Json::int(self.checkpoint_owner_session as i64))
                .set("auth_generation", Json::int(self.checkpoint_auth_generation as i64))
                .set("input_cursor", Json::int(self.input_cursor.min(i64::MAX as u64) as i64))
                .set("accepted_cursor", Json::int(self.state.accepted_cursor.min(i64::MAX as u64) as i64))
                .set("pending_digest", Json::str(self.pending_identity_digest().hex()))
                .set("receipt_digest", Json::str(self.receipt_identity_digest().hex())),
            "final boundary ack",
        )
    }

    fn send_final_boundary_rejected(&mut self, reason: &'static str) -> Result<()> {
        self.send_runtime_frame(
            &protocol::message("FINAL_INPUT_BOUNDARY_REJECTED")
                .set("scope", Json::str(self.recovery_scope.clone()))
                .set("service_epoch", Json::int(self.service_epoch as i64))
                .set("owner_session", Json::int(self.checkpoint_owner_session as i64))
                .set("input_cursor", Json::int(self.input_cursor.min(i64::MAX as u64) as i64))
                .set("reason", Json::str(reason)),
            "final boundary rejected",
        )
    }

    fn final_stop_exit(&self) -> Result<bool> {
        if self.final_boundary.is_none() {
            return Ok(false);
        }
        if self.final_generation.is_some_and(|generation| {
            self.checkpoint_pending_ack.is_none()
                && self.checkpoint_verified_generation >= generation
        }) {
            return Ok(true);
        }
        Err(EconError::Conflict {
            what: "managed Worker disconnected before final STOP checkpoint verification",
        })
    }

    /// Identity of the accepted receipt set/order at this boundary. Sealed into the commit
    /// extension, so a recovered checkpoint cannot silently swap the receipt facts.
    fn receipt_identity_digest(&self) -> Digest {
        let receipts = Json::array(self.original_receipts.iter().map(|(key, (payload, receipt))|
            Json::object()
                .set("decision", Json::str(key.clone()))
                .set("payload_digest", Json::str(payload.hex()))
                .set("receipt", receipt.to_json())
                .set("accepted_cursor", Json::int(receipt.accepted_cursor as i64))
        ).collect());
        Digest::of_json(&Json::object()
            .set("schema", Json::str("myrmeon-worker-receipt-identity/1"))
            .set("last_decision_key", self.last_decision_key.as_ref().map(Json::str).unwrap_or(Json::Null))
            .set("accepted_cursor", Json::int(self.state.accepted_cursor as i64))
            .set("receipts", receipts))
    }

    fn pending_identity_digest(&self) -> Digest {
        receipts::pending_digest(&self.pending_decisions)
    }

    fn send_runtime_frame(&mut self, frame: &Json, context: &'static str) -> Result<()> {
        self.frame_sender.send(&mut self.stream, frame).map_err(|error| {
            // Also wake the independent reader. The main loop exits before consuming any
            // more queued input; accepted receipts are reconciled by the existing restore
            // protocol, never by blindly retrying a possibly delivered proposal here.
            let _ = self.stream.shutdown(std::net::Shutdown::Both);
            EconError::InvalidInput(format!("{context}: {error}; worker transport retired"))
        })
    }

    fn process_frame(&mut self, message: &Json) -> Result<()> {
        // An inspection cannot be promoted by a barrier. A paused candidate
        // refreshes the sealed head without consuming any stream input.
        let catch_up = message.str_field("type") == Ok("MANAGED_WORKER_CATCH_UP");
        if self.clean_restore == CleanRestore::Inspection
            || self.clean_restore == CleanRestore::PausedPaper && (!catch_up || message.get("worker_input_cursor").is_some())
            || catch_up && self.clean_restore != CleanRestore::PausedPaper && message.get("paused_account").is_some()
        {
            return Err(EconError::Conflict { what: "unexpected input during clean Worker restore" });
        }
        let prior_input = self.input_cursor;
        if let Some(cursor) = message.get("worker_input_cursor").and_then(Json::as_i64) {
            if self.final_boundary.is_some() {
                return Err(EconError::Conflict { what: "numbered Worker input after final STOP boundary" });
            }
            let next = self.input_cursor.checked_add(1).ok_or(EconError::Overflow("worker input cursor"))?;
            if u64::try_from(cursor) != Ok(next) {
                return Err(EconError::Conflict { what: "worker input prefix gap" });
            }
            self.input_cursor = next;
        }
        if let Ok(kind) = message.str_field("type") {
            if kind == "WORKER_CHECKPOINT_VERIFIED" || kind == "WORKER_CHECKPOINT_REJECTED" {
                return self.handle_checkpoint_control(message);
            }
            if kind == "FINAL_INPUT_BOUNDARY" {
                return self.handle_final_boundary(message);
            }
        }
        if catch_up {
            if !self.replaying || message.int_field("input_head")? != self.input_cursor as i64
                || message.int_field("accepted_cursor")? != self.state.accepted_cursor as i64
                || !self.pending_decisions.is_empty() || !self.original_receipts.is_empty()
            {
                return Err(EconError::Conflict { what: "managed Worker catch-up boundary mismatch" });
            }
            let gate = match message.get("require_verified_checkpoint") {
                None | Some(Json::Bool(false)) => None,
                Some(Json::Bool(true)) => Some(self.catch_up_queue.clone().ok_or(EconError::Conflict {
                    what: "managed Worker catch-up requires a negotiated durable watermark",
                })?),
                _ => return Err(EconError::Conflict { what: "invalid managed Worker catch-up checkpoint flag" }),
            };
            if self.clean_restore == CleanRestore::PausedPaper {
                let account = message.get("paused_account").filter(|_| gate.is_some())
                    .ok_or(EconError::Conflict { what: "paused PAPER requires a verified account checkpoint" })?;
                let refreshed = parse_paused_account(account)?;
                let batch = message.get("reviewed_events");
                #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
                let controlled = self.observer.is_some() && message.get("paused_observations")
                    .and_then(|b| b.get("contract")).and_then(|c| c.get("callback")).is_some();
                #[cfg(not(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures")))]
                let controlled = false;
                if (batch.is_some() && message.get("paused_observations").is_some())
                    || self.config.program.requires_external_strategy() != (batch.is_some() || controlled)
                {
                    return Err(EconError::Conflict { what: "PAPER_CALLBACK_BATCH_MISMATCH" });
                }
                #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
                {
                    let mut observer = self.observer.clone();
                    managed_observer::consume(observer.as_mut(), message, account, self.input_cursor, self.state.accepted_cursor)?;
                    paused_fills::deliver(&mut self.engine, message)?;
                    self.observer = observer;
                }
                if let Some(batch) = batch {
                    reviewed_events::deliver(&self.config, &mut self.engine, batch)?;
                }
                self.last_account = refreshed;
            }
            let raw = self.engine.snapshot(&self.state);
            let state_digest = Digest::of(&raw);
            self.send_runtime_frame(&protocol::message("MANAGED_WORKER_CAUGHT_UP")
                .set("manifest_digest", Json::str(self.installed_manifest_digest.hex()))
                .set("generation", Json::int(self.auth_generation as i64))
                .set("input_cursor", Json::int(self.input_cursor as i64))
                .set("accepted_cursor", Json::int(self.state.accepted_cursor as i64))
                .set("state_digest", Json::str(state_digest.hex())), "worker catch-up proof")?;
            self.background.save_state(self.private_state_envelope_from_raw(false, raw));
            if let Some(queue) = gate {
                self.wait_for_catch_up_checkpoint(&queue, Instant::now() + Duration::from_secs(8))?;
            }
            self.clean_restore = CleanRestore::None;
            self.replaying = false;
            return Ok(());
        }
        let checkpoint_before = self.background.requested_state.load(Ordering::Relaxed);
        let quality_before = self.quality.gaps_observed + self.quality.invalid_observed +
            self.quality.partial_observed + self.quality.repair_events;
        let result = match message.str_field("type")? {
            protocol::MARKET_CUT => self.handle_cut(message),
            protocol::MARKET_EVENT => self.handle_typed(message),
            protocol::DECISION_RECEIPT => {
                // Failed matching must not let the disconnect checkpoint
                // skip the disputed frame. Matching precedes all mutations.
                let outcome = self.handle_receipt(message);
                if outcome.is_err() { self.input_cursor = prior_input; }
                outcome
            }
            "STRATEGY_EVENT" => {
                let err = || EconError::Unsupported("invalid strategy event binding");
                let WorkerEngine::Component(engine) = &mut self.engine else { return Err(err()); };
                let spec = engine.event_spec().ok_or_else(err)?.clone();
                let memory = engine.callback_memory.as_mut().ok_or_else(err)?;
                let event = message.get("event").ok_or_else(err)?;
                crate::python_worker::observe(&spec,self.config.mode == Mode::Paper,memory,event)?;
                self.publication_dirty = true;
                if let Some(trace) = self.trace.as_ref() {
                    // Diagnostics only: the callback has returned and its new state is
                    // committed to the Worker's in-memory callback memory. This wall
                    // timestamp lets an isolated probe bracket callback completion
                    // against the next cut, without adding a per-fill durable wait.
                    trace.record(Json::object().set("kind", Json::str("STRATEGY_EVENT"))
                        .set("observed_wall_ns", Json::int(jsonutil::now_ns()))
                        .set("event",event.clone()));
                }
                Ok(())
            }
            protocol::ERROR => {
                self.background.log(message);
                Ok(())
            }
            _ => Ok(()),
        };
        let publication = std::mem::take(&mut self.publication_dirty);
        let quality_changed = quality_before != self.quality.gaps_observed + self.quality.invalid_observed +
            self.quality.partial_observed + self.quality.repair_events;
        // A failed write may already have delivered this proposal. Do not checkpoint
        // the advanced input cursor without its receipt/pending identity: recovery must
        // replay from the previous proven envelope and reconcile original receipts.
        if !self.frame_sender.failed && !self.replaying && result.is_ok()
            && (publication || quality_changed || (!self.coalesced_checkpoint_policy()
                && self.input_cursor > 0 && self.input_cursor % 128 == 0))
        {
            if quality_changed {
                self.background.save_quality(self.quality.gap_checkpoint(self.installed_manifest_digest)
                    .set("input_cursor", Json::int(self.input_cursor as i64)));
            }
            if self.background.requested_state.load(Ordering::Relaxed) == checkpoint_before {
                self.background.save_state(self.private_state_envelope(false));
            }
        }
        result
    }

    fn handle_cut(&mut self, message: &Json) -> Result<()> {
        if let Some(sampler) = &mut self.lag_sample { sampler.observe(message); }
        if self.trace.is_some() {
            self.last_cut_published_utc_ns = message.int_field("published_utc_ns").ok();
            self.last_cut_handled_wall_ns = Some(jsonutil::now_ns());
        }
        let cut = MarketCut::from_json(
            message
                .get("cut")
                .ok_or_else(|| EconError::InvalidJson("missing cut".into()))?,
        )?;
        self.clock.set(&cut.cut_ref.logical_time);
        let account = parse_account_view(message.get("account"))?;
        self.last_account = account;
        self.cut_ordinal += 1;
        // `Some(events)` = the service relayed the exact typed events for this cut;
        // `None` = fall back to the frozen cut-derived boundary helper (legacy readers).
        let events = match message.get("events").and_then(Json::as_array) {
            Some(items) => Some(
                items
                    .iter()
                    .map(NormalizedMarketEvent::from_json)
                    .collect::<Result<Vec<_>>>()?,
            ),
            None => None,
        };
        let products: BTreeSet<_> = if let Ok(name) = message.str_field("source_product") {
            BTreeSet::from([Product::parse(name)?.as_str()])
        } else {
            match &events {
                Some(events) => events
                    .iter()
                    .filter(|e| {
                        e.binding.venue == cut.venue && e.binding.instrument == cut.instrument
                    })
                    .map(|e| e.binding.product.as_str())
                    .collect(),
                None => self
                    .bindings
                    .iter()
                    .filter(|b| b.venue == cut.venue && b.instrument == cut.instrument)
                    .map(|b| b.product.as_str())
                    .collect(),
            }
        };
        if let Some(product) = products.first().filter(|_| products.len() == 1) {
            self.source_cuts.insert(
                (
                    cut.venue.as_str().into(),
                    product.to_string(),
                    cut.instrument.as_str().into(),
                ),
                cut.clone(),
            );
        }
        let events = match (events, message.str_field("source_product")) {
            (None, Ok(product)) if !self.bindings.is_empty() => {
                let bindings: Vec<_> = self
                    .bindings
                    .iter()
                    .filter(|b| b.product.as_str() == product)
                    .cloned()
                    .collect();
                Some(cut_events(&cut, &bindings)?)
            }
            (events, _) => events,
        };
        let declared_product = message
            .str_field("source_product")
            .ok()
            .map(Product::parse)
            .transpose()?;
        let local = declared_product.is_none_or(|p| p == self.config.product)
            && cut.venue.as_str() == self.config.venue
            && cut.instrument.as_str() == self.config.instrument;
        let execution = self.execution_book(message)?;
        let mut events = match events {
            Some(events) => events,
            None => cut_events(&cut, &self.bindings)?,
        };
        // Only a book occurrence delivered WITH its pinned cut can receive this
        // image. Typed relay boundaries and cached execution cuts can be older.
        if let Some(product) = products.first().filter(|_| products.len() == 1) {
            for event in &mut events {
                if event.binding.product.as_str() == *product && event.source_sequence == cut.cut_ref.apply_sequence {
                    event.attach_book_image(&cut);
                }
            }
        }
        self.step_inner(&cut, events, account, false, execution.as_ref().or(local.then_some(&cut)), Some(message))
    }

    fn execution_book(&self, message: &Json) -> Result<Option<MarketCut>> {
        let Some(raw) = message.get("execution_book") else {
            return Ok(None);
        };
        let book = MarketCut::from_json(raw)?;
        let official_binance_source = self.config.mode.uses_native_venue()
            && crate::binance::public_execution_source(self.config.product, &self.config.venue) == Some(book.venue.as_str());
        if (book.venue.as_str() != self.config.venue && !official_binance_source)
            || book.instrument.as_str() != self.config.instrument
            || Product::parse(message.str_field("execution_product")?)? != self.config.product
        {
            return Err(EconError::InvalidInput(
                "execution book outside worker scope".into(),
            ));
        }
        Ok(Some(book))
    }

    fn handle_typed(&mut self, message: &Json) -> Result<()> {
        if let Some(sampler) = &mut self.lag_sample { sampler.observe(message); }
        if self.trace.is_some() {
            self.last_cut_published_utc_ns = message.int_field("published_utc_ns").ok();
            self.last_cut_handled_wall_ns = Some(jsonutil::now_ns());
        }
        let (events, boundary, account) = protocol::market_event_from(message)?;
        if let Some(account) = account.as_ref() {
            self.last_account = parse_account_view(Some(account))?;
        } else {
            self.last_account.projected_position = None;
            self.last_account.economic = None;
        }
        self.typed_ordinal += 1;
        if events.is_empty() {
            return Ok(());
        }
        let first = &events[0].binding;
        let key = (
            first.venue.as_str().into(),
            first.product.as_str().into(),
            first.instrument.as_str().into(),
        );
        let carrier = carrier_from_events(&events, boundary.as_ref(), self.config.cut_deadline_ns)?;
        let cut = match self
            .source_cuts
            .get(&key)
            .filter(|cut| boundary.as_ref() == Some(&cut.cut_ref))
        {
            Some(cut) => cut.clone(),
            None => {
                self.carrier_from_boundary += 1;
                carrier
            }
        };
        // A source cut is useful as the trigger carrier, not execution authority.
        // Service omission means no valid dispatch-pinned execution book. In particular
        // an old exact boundary must not resurrect its cached ladder after expiry.
        let execution = self.execution_book(message)?;
        self.step_inner(&cut, events, self.last_account, true, execution.as_ref(), Some(message))
    }

    /// Shared consumption step. Independent component calculation happens for every
    /// declared, non-duplicate, non-gap market fact *before* any decision/send handling.
    fn step_inner(
        &mut self,
        cut: &MarketCut,
        raw_events: Vec<NormalizedMarketEvent>,
        account: AccountView,
        typed_step: bool,
        execution: Option<&MarketCut>,
        input: Option<&Json>,
    ) -> Result<()> {
        let typed_time = if typed_step {
            Some(protocol::typed_observation_time(&raw_events).ok_or_else(||
                EconError::InvalidInput("typed frame has no common observation timeline".into()))?)
        } else { None };
        let had_events = !raw_events.is_empty();
        let mut applied: Vec<NormalizedMarketEvent> = Vec::new();
        let discard_pending = |pending: &mut Vec<NormalizedMarketEvent>, alias: &str| {
            let before = pending.len();
            pending.retain(|prior| prior.binding.alias != alias);
            (before - pending.len()) as u64
        };
        let required_depth = &self.required_depth;
        let mut depth_shortfall = false;
        for event in raw_events {
            let declared = self.bindings.is_empty()
                || self.bindings.iter().any(|binding| binding.matches_event_identity(&event));
            if let Err(error) = event.validate() {
                self.engine_errors += 1;
                if declared {
                    // INVALID is a quality fact about a declared source, not a normal sample.
                    if let WorkerEngine::Component(engine) = &mut self.engine { engine.observe_missing_trigger(&event); }
                    self.quality.observe_quality_fact("INVALID", &event);
                    self.events_applied -= discard_pending(&mut applied, &event.binding.alias);
                    if let WorkerEngine::Component(engine) = &mut self.engine {
                        self.quality.apply_to(engine);
                    }
                }
                self.background.log(
                    &Json::object()
                        .set("kind", Json::str("INVALID_MARKET_EVENT"))
                        .set("alias", Json::str(event.binding.alias.clone()))
                        .set("error", Json::str(error.to_string())),
                );
                continue;
            }
            if !declared {
                // A sibling snapshot is evidence about the current image only.
                if self.bindings.iter().any(|binding| book_repair_image(binding, &event))
                    && event.logical_time.timeline_id == cut.cut_ref.logical_time.timeline_id
                    && event.available_at_ns <= cut.cut_ref.available_at_ns
                    && event.logical_time.ticks_ns <= cut.cut_ref.logical_time.ticks_ns
                {
                    if self.engine.observe_source_generation(&event)? {
                        self.quality.observe_complete_event(&event);
                    }
                } else {
                    self.undeclared_events += 1;
                }
                continue;
            }
            // Observe even GAP/PARTIAL/shortfall and repair-only facts before filtering.
            // A source-local generation is never compared with independent Reader counters.
            if !self.engine.observe_source_generation(&event)? {
                continue;
            }
            if event.continuity.status == QualityStatus::Gap {
                // A gap is never patched into component state: it is classified against the
                // declared dependencies, and anything that cannot be repaired stays untrusted.
                self.gap_events += 1;
                if let WorkerEngine::Component(engine) = &mut self.engine { engine.observe_missing_trigger(&event); }
                self.quality.observe_quality_fact("GAP", &event);
                self.events_applied -= discard_pending(&mut applied, &event.binding.alias);
                if let WorkerEngine::Component(engine) = &mut self.engine {
                    self.quality.apply_to(engine);
                }
                continue;
            }
            if event.continuity.status == QualityStatus::Partial {
                // Incomplete data is never fed to components as if it were complete.
                self.partial_events += 1;
                if let WorkerEngine::Component(engine) = &mut self.engine { engine.observe_missing_trigger(&event); }
                self.quality.observe_quality_fact("PARTIAL", &event);
                self.events_applied -= discard_pending(&mut applied, &event.binding.alias);
                if let WorkerEngine::Component(engine) = &mut self.engine {
                    self.quality.apply_to(engine);
                }
                continue;
            }
            if required_depth.get(&event.binding.alias).is_some_and(|required|
                self.quality.observe_depth_shortfall(&event, *required)) {
                self.depth_shortfall_events += 1;
                depth_shortfall = true;
                self.events_applied -= discard_pending(&mut applied, &event.binding.alias);
                if let WorkerEngine::Component(engine) = &mut self.engine { engine.observe_missing_trigger(&event); }
                // Apply a real quality boundary now, not only after the batch. A later
                // repair in this batch must not erase the invalidation of old RAW_FIELDs.
                if let WorkerEngine::Component(engine) = &mut self.engine {
                    self.quality.apply_to(engine);
                }
                continue;
            }
            if !self.dedup.accept(&event) {
                if is_book_channel(event.kind) { self.quality.observe_complete_event(&event); }
                continue;
            }
            self.quality.observe_complete_event(&event);
            self.events_applied += 1;
            applied.push(event);
        }
        let logical_time = applied
            .iter()
            .map(|event| event.logical_time.ticks_ns.max(event.available_at_ns))
            .max()
            .unwrap_or(cut.cut_ref.logical_time.ticks_ns.max(cut.cut_ref.available_at_ns));
        let timeline = applied
            .first()
            .map(|event| event.logical_time.timeline_id.clone())
            .unwrap_or_else(|| cut.cut_ref.logical_time.timeline_id.clone());
        let logical = LogicalTime::new(timeline, logical_time);
        let execution_observed = typed_time.as_ref().unwrap_or(&logical);
        self.clock.set(&logical);

        // Trigger identity is derived from the declared facts that drove this step, never
        // from fabricated values.
        let trigger = self.build_trigger(cut, &applied, typed_step)?;
        if let WorkerEngine::Component(engine) = &mut self.engine {
            self.quality.apply_to(engine);
        }
        // Equality of trigger and execution cut identities does not exempt the book
        // from its own time contract. Component updates still run without a price.
        let execution = execution.filter(|book| {
            protocol::execution_cut_visible_at(&book.cut_ref, &logical)
                && protocol::execution_cut_visible_at(&book.cut_ref, execution_observed)
        });
        let mut trace_values = if self.trace.is_some() { self.engine.trace_values(&self.state) } else { Vec::new() };
        let mut trace_intent: Option<Vec<Json>> = None;
        let mut draft_actions: Vec<myrmeon_core::event::Action> = Vec::new();
        let mut state_before = Digest::ZERO;
        let mut state_after = Digest::ZERO;
        let mut position_guard = None;
        let mut engine_error: Option<String> = None;
        let is_component = matches!(self.engine, WorkerEngine::Component(_));
        let should_run = (!is_component && !had_events) || !applied.is_empty();
        if should_run {
            // The engine emits actions in the authenticated execution venue. Keep the
            // original public book below for its provenance and proposal dependency.
            let routed_book = execution.filter(|book| book.venue.as_str() != self.config.venue)
                .map(|book| {
                    let mut routed = book.clone();
                    routed.venue = myrmeon_core::ids::VenueId::new(&self.config.venue)?;
                    Ok::<_, EconError>(routed)
                }).transpose()?;
            let features = myrmeon_core::strategy::compute_features(cut, &self.state);
            let input = StrategyInput {
                cut: cut.clone(),
                trigger: trigger.clone(),
                logical_time: logical.clone(),
                features,
                account,
                events: applied.clone(),
            };
            match self
                .engine
                .on_event(&mut self.state, &input, &self.clock, routed_book.as_ref().or(execution))
            {
                Ok(draft) => {
                    if self.trace.is_some() { trace_values = self.engine.trace_values(&self.state); }
                    draft_actions = draft.actions.clone();
                    state_before = draft.state_before;
                    state_after = draft.state_after;
                    position_guard = draft.position_guard;
                    if self.trace.is_some() && !draft.actions.is_empty() {
                        // Every action intent is traced, including an explicit NO_ORDER.
                        trace_intent = Some(
                            draft
                                .actions
                                .iter()
                                .map(myrmeon_core::event::Action::to_json)
                                .collect(),
                        );
                    }
                }
                Err(error) => {
                    self.engine_errors += 1;
                    engine_error = Some(error.to_string());
                    self.background.log(
                        &Json::object()
                            .set("kind", Json::str("ENGINE_STEP_ERROR"))
                            .set("detail", Json::str(error.to_string()))
                            .set(
                                "cut_sequence",
                                Json::int(cut.cut_ref.apply_sequence as i64),
                            ),
                    );
                    // Callback failure is terminal. Never advance the checkpoint
                    // past an input whose result could not be established.
                    if crate::python_worker::session_failed() {
                        return Err(error);
                    }
                }
            }
        } else {
            self.skipped_no_events += 1;
        }
        if should_run && self.observe_model_publication()? && !self.replaying {
            self.publication_dirty = true;
        }
        let ordinal = if typed_step {
            self.typed_ordinal
        } else {
            self.cut_ordinal
        };
        self.trace_step(
            ordinal,
            typed_step,
            cut,
            &applied,
            &trace_values,
            engine_error.as_deref(),
            account,
            depth_shortfall,
            &logical,
            execution_observed,
            execution,
        );

        if engine_error.is_some() || draft_actions.is_empty() {
            self.skipped_no_decision += 1;
            return Ok(());
        }
        // Component and raw operands already contributed UNKNOWN to individual rules.
        // This final check covers dependencies common to the generated actions.
        if let Some(gate) = self.quality.gate(Some(&applied)) {
            self.quality.gated_steps += 1;
            self.quality.suppressed_actions += draft_actions.len() as u64;
            let suppressed = Json::array(
                draft_actions
                    .iter()
                    .map(myrmeon_core::event::Action::to_json)
                    .collect(),
            );
            self.background.log(
                &Json::object()
                    .set("kind", Json::str("QUALITY_DECISION_GATED"))
                    .set("gate", gate.clone())
                    .set("suppressed_actions", suppressed.clone())
                    .set(
                        "cut_sequence",
                        Json::int(cut.cut_ref.apply_sequence as i64),
                    ),
            );
            if let Some(trace) = self.trace.as_ref() {
                trace.record(
                    Json::object()
                        .set("kind", Json::str("DECISION_GATED"))
                        .set("ordinal", Json::int(ordinal as i64))
                        .set("typed", Json::Bool(typed_step))
                        .set("gate", gate)
                        .set("suppressed_actions", suppressed),
                );
            }
            return Ok(());
        }
        if self.paper_recovery_policy == "CANDLE_CPU_ASYNC_ADOPTION" && matches!(&self.engine,
            WorkerEngine::Component(engine) if engine.adoption_blocks(self.input_cursor)) {
            let admission = &mut self.model_admissions;
            admission.gated_decisions += 1;
            admission.gated_actions += draft_actions.len() as u64;
            admission.last_gated_cursor = Some(self.input_cursor);
            let evidence = Json::object().set("kind", Json::str("ADOPTION_GATED"))
                .set("outcome", Json::str("NO_ORDER")).set("input_cursor", Json::int(self.input_cursor as i64))
                .set("adoption_ids", Json::array(admission.facts.values()
                    .filter_map(|fact| fact.get("adoption_id").cloned()).collect()))
                .set("suppressed_actions", Json::int(draft_actions.len() as i64))
                .set("state_after", Json::str(state_after.hex()));
            self.background.log(&evidence);
            if let Some(trace) = &self.trace { trace.record(evidence); }
            return Ok(());
        }
        if let Some(actions) = trace_intent {
            if let Some(trace) = self.trace.as_ref() {
                trace.record(
                    Json::object()
                        .set("kind", Json::str("INTENT"))
                        .set("ordinal", Json::int(ordinal as i64))
                        .set("typed", Json::Bool(typed_step))
                        .set("actions", Json::array(actions)),
                );
            }
        }
        self.send_proposal(cut, trigger, &draft_actions, account, state_before, state_after, position_guard, execution, input)
    }

    fn build_trigger(
        &self,
        cut: &MarketCut,
        events: &[NormalizedMarketEvent],
        typed_step: bool,
    ) -> Result<TriggerKey> {
        let scope = cut.cut_ref.scope.clone();
        let (channel, occurrence) = typed_trigger_origin(
            events, &self.quality.decision_channels, &cut.cut_ref.source_identity,
        );
        Ok(TriggerKey {
            mode: self.config.mode,
            logical_run: LogicalRunId::new(self.config.logical_run.clone())?,
            scope,
            schedule_digest: if typed_step {
                Digest::of(b"myrmeon-typed-source-schedule/1")
            } else {
                cut.cut_ref.schedule_digest
            },
            channel: ChannelId::new(channel)?,
            canonical_occurrence_key: occurrence,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn trace_step(
        &self,
        ordinal: u64,
        typed_step: bool,
        cut: &MarketCut,
        applied: &[NormalizedMarketEvent],
        values: &[Json],
        engine_error: Option<&str>,
        account: AccountView,
        depth_shortfall: bool,
        decision_time: &LogicalTime,
        execution_observed: &LogicalTime,
        execution: Option<&MarketCut>,
    ) {
        let Some(trace) = self.trace.as_ref() else {
            return;
        };
        let record = Json::object()
            .set(
                "kind",
                Json::str(if typed_step { "TYPED_EVENT" } else { "EVENT" }),
            )
            .set("ordinal", Json::int(ordinal as i64))
            .set("typed", Json::Bool(typed_step))
            .set(
                "logical_ns",
                Json::int(cut.cut_ref.logical_time.ticks_ns),
            )
            .set(
                "cut_source_identity",
                Json::str(cut.cut_ref.source_identity.clone()),
            )
            .set(
                "cut_apply_sequence",
                Json::int(cut.cut_ref.apply_sequence as i64),
            )
            .set("cut_digest", Json::str(cut.cut_ref.digest().hex()))
            .set("decision_logical_ns", Json::int(decision_time.ticks_ns))
            .set("execution_observed_ns", Json::int(execution_observed.ticks_ns))
            .set("execution_price_ref", execution.map_or(Json::Null, |book|
                Json::str(protocol::execution_price_ref(book, self.config.product).hex())))
            .set("execution_available_at_ns", execution.map_or(Json::Null, |book| Json::int(book.cut_ref.available_at_ns)))
            .set("execution_original_deadline_ns", execution.map_or(Json::Null, |book| Json::int(book.cut_ref.original_deadline_ns)))
            .set(
                "cut_published_utc_ns",
                self.last_cut_published_utc_ns.map_or(Json::Null, |value| Json::int(value)),
            )
            .set(
                "cut_handled_wall_ns",
                self.last_cut_handled_wall_ns.map_or(Json::Null, |value| Json::int(value)),
            )
            .set(
                "reader_to_worker_ns",
                self.last_cut_published_utc_ns.zip(self.last_cut_handled_wall_ns)
                    .map_or(Json::Null, |(published, handled)| Json::int(handled.saturating_sub(published))),
            )
            .set(
                "events_applied",
                Json::int(applied.len() as i64),
            )
            .set(
                "event_occurrences",
                Json::array(
                    applied
                        .iter()
                        .map(|event| {
                            Json::object()
                                .set("alias", Json::str(event.binding.alias.clone()))
                                .set("channel", Json::str(event.kind.as_str()))
                                .set("occurrence", Json::str(event.native_occurrence_id.clone()))
                                .set("generation", Json::int(event.source_generation as i64))
                                .set("sequence", Json::int(event.source_sequence as i64))
                        })
                        .collect(),
                ),
            )
            .set("values", Json::array(values.to_vec()))
            .set(
                "economic_cursor",
                Json::int(account.economic_revision as i64),
            )
            .set("economic_revision", Json::int(account.economic_revision as i64))
            .set(
                "accepted_cursor",
                Json::int(self.state.accepted_cursor as i64),
            )
            .set("depth_shortfall", Json::Bool(depth_shortfall))
            .set(
                "engine_error",
                match engine_error {
                    Some(error) => Json::str(error.to_string()),
                    None => Json::Null,
                },
            );
        let record = match &self.engine {
            WorkerEngine::Component(engine) => {
                let record = match engine.adaptive_state() {
                    Some(state) => record.set("adaptive_state", state),
                    None => record,
                };
                if engine.has_managed_learning() {
                    record.set("component_diagnostics", engine.component_diagnostics())
                } else {
                    record
                }
            }
            _ => record,
        };
        trace.record(record);
    }

    fn send_proposal(
        &mut self,
        cut: &MarketCut,
        trigger: TriggerKey,
        actions: &[myrmeon_core::event::Action],
        account: AccountView,
        state_before: Digest,
        state_after: Digest,
        position_guard: Option<(myrmeon_core::ids::InstrumentId,Cash)>,
        execution: Option<&MarketCut>,
        input: Option<&Json>,
    ) -> Result<()> {
        let decision_key = DecisionKey {
            strategy_id: StrategyId::new(self.config.strategy_id.clone())?,
            strategy_version: self.config.manifest.strategy_version.clone(),
            trigger_digest: trigger.digest(),
            predecessor_revision: account.economic_revision,
            decision_slot: DecisionSlot(1),
        };
        let dependencies = execution
            .filter(|_| {
                actions
                    .iter()
                    .any(myrmeon_core::event::Action::is_placement)
            })
            .map(|book| protocol::execution_price_ref(book, self.config.product))
            .into_iter()
            .collect();
        // Use the generation stamped when this exact input was dispatched, including
        // during ordered replay. The independent checkpoint owner remains unchanged.
        let generation = if self.capital_dispatch_generation {
            input.and_then(|frame| frame.get("account"))
                .and_then(|view| view.uint_field("auth_generation").ok())
                .unwrap_or(self.auth_generation)
        } else {
            self.auth_generation
        };
        let proposal = DecisionProposal {
            position_guard,
            perp_options: Vec::new(),
            decision_key,
            trigger_key: trigger,
            cut_ref: cut.cut_ref.clone(),
            predecessor_revision: account.economic_revision,
            state_before_ref: state_before,
            proposed_state_after_ref: state_after,
            dependencies,
            actions: actions.to_vec(),
            strategy_instance: StrategyId::new(self.config.strategy_id.clone())?,
            logical_run: LogicalRunId::new(self.config.logical_run.clone())?,
            auth_generation: generation,
        };
        // The proposal carries the exact actions the engine computed from the declared
        // facts. No per-proposal receipt wait: the economic cursor arrives with the
        // DECISION_RECEIPT message and remains the only duplicate guard.
        let mut frame=protocol::proposal_message(&proposal);
        if let WorkerEngine::Component(engine) = &self.engine {
            if let Some(leg) = engine.protection_leg().filter(|_| matches!(actions,[myrmeon_core::event::Action::PlaceIoc { .. }])) {
                frame = frame.set("protection_leg", Json::str(leg));
            }
        }
        if self.paper_recovery_policy == "CANDLE_CPU_ASYNC_ADOPTION" {
            frame = frame.set("model_input_cursor", Json::int(self.input_cursor as i64))
                .set("model_adoptions", self.model_admissions.proposal_facts()?);
        }
        let key = proposal.decision_key.as_string();
        let digest = proposal.payload_digest();
        if self.replaying {
            return receipts::replay_proposal(
                &mut self.pending_decisions, &self.original_receipts, key, digest,
            );
        }
        if let Some(validity) = input.and_then(|frame| frame.get("order_validity")) {
            frame = frame.set("order_validity", validity.clone());
        }
        self.send_runtime_frame(&frame, "proposal send")?;
        self.pending_decisions.insert(key, digest);
        self.proposals += 1;
        Ok(())
    }

    fn handle_receipt(&mut self, message: &Json) -> Result<()> {
        let receipt = protocol::receipt_from(message)?;
        if receipts::pending_release(&receipt)
            && (self.config.mode != Mode::Paper || !self.checkpoint_watermark_enabled
                || self.input_cursor == 0
                || message.uint_field::<u64>("worker_input_cursor") != Ok(self.input_cursor))
        {
            return Err(EconError::Conflict { what: receipts::UNNUMBERED_RELEASE });
        }
        receipts::resolve(&mut self.pending_decisions, &mut self.original_receipts,
            self.replaying, self.state.accepted_cursor, &receipt)?;
        if receipt.disposition == Disposition::Accepted && receipt.accepted_cursor > self.state.accepted_cursor {
            self.engine.on_decision_receipt(&mut self.state, &receipt);
            self.last_decision_key = Some(receipt.decision_key.clone());
        }
        self.receipts += 1;
        *self
            .receipt_dispositions
            .entry(receipt.disposition.as_str().to_string())
            .or_insert(0) += 1;
        if let Some(trace) = self.trace.as_ref() {
            trace.record(
                Json::object()
                    .set("kind", Json::str("RECEIPT"))
                    .set("decision", Json::str(receipt.decision_key.clone()))
                    .set("disposition", receipt.disposition.to_json())
                    .set("orders", Json::int(receipt.order_refs.len() as i64))
                    .set(
                        "economic_revision",
                        Json::int(receipt.economic_revision as i64),
                    )
                    .set(
                        "accepted_cursor",
                        Json::int(receipt.accepted_cursor as i64),
                    ),
            );
        }
        let record = Json::object()
            .set("decision", Json::str(receipt.decision_key.clone()))
            .set("disposition", receipt.disposition.to_json())
            .set("orders", Json::int(receipt.order_refs.len() as i64))
            .set(
                "economic_revision",
                Json::int(receipt.economic_revision as i64),
            );
        self.background.log(&record);
        // Persist the recovery envelope, not a raw snapshot: strategy/manifest identity,
        // state schema, warm-up samples, accepted cursor and state digest chain. This is the
        // durable form `classify_strategy_state` verifies at the next start.
        if !self.replaying && !self.coalesced_checkpoint_policy() {
            self.background.save_state(self.private_state_envelope(false));
        }
        Ok(())
    }

    /// Durable private-state envelope exactly as `recovery::classify_strategy_state` reads it.
    fn private_state_envelope(&self, clean_close: bool) -> crate::worker_checkpoint::PreparedCheckpoint {
        self.background.note_freeze();
        let metadata = self.private_state_metadata(clean_close);
        match &self.engine {
            WorkerEngine::Component(engine) => crate::worker_checkpoint::PreparedCheckpoint::from_frozen(
                metadata, engine.freeze_checkpoint(&self.state)),
            WorkerEngine::Legacy(engine) => crate::worker_checkpoint::PreparedCheckpoint::new(
                metadata, StrategyEngine::snapshot(engine, &self.state)),
        }
    }

    fn private_state_envelope_from_raw(&self, clean_close: bool, raw: Vec<u8>) -> crate::worker_checkpoint::PreparedCheckpoint {
        self.background.note_freeze();
        crate::worker_checkpoint::PreparedCheckpoint::new(self.private_state_metadata(clean_close), raw)
    }

    fn private_state_metadata(&self, clean_close: bool) -> Json {
        let account = self.last_account;
        let mut resume = Json::object().set("scope", Json::str(&self.recovery_scope))
            .set("paper_recovery_policy", Json::str(self.paper_recovery_policy))
            .set("service_epoch", Json::int(self.service_epoch as i64))
            .set("input_cursor", Json::int(self.input_cursor as i64))
            .set("accepted_cursor", Json::int(self.state.accepted_cursor as i64))
            .set("clean_close", Json::Bool(clean_close))
            .set("owner_session", Json::int(self.checkpoint_owner_session as i64))
            .set("auth_generation", Json::int(self.checkpoint_auth_generation as i64))
            .set("program_digest", self.checkpoint_program_digest
                .map(|digest| Json::str(digest.hex())).unwrap_or(Json::Null))
            .set("pending_digest", Json::str(self.pending_identity_digest().hex()))
            .set("receipt_digest", Json::str(self.receipt_identity_digest().hex()))
            .set("last_decision_key", self.last_decision_key.as_ref().map(Json::str).unwrap_or(Json::Null))
            .set("pending_decisions", Json::Object(self.pending_decisions.iter().map(|(key,digest)| (key.clone(), Json::str(digest.hex()))).collect()));
        if let Some(name) = self.adoption_protocol.wire_name() {
            resume = resume.set("model_adoption_protocol", Json::str(name));
        }
        if self.paper_recovery_policy == "CANDLE_CPU_ASYNC_ADOPTION" {
            if let WorkerEngine::Component(engine) = &self.engine {
                let candidates = engine.candidate_identities();
                if candidates.as_array().is_some_and(|items| !items.is_empty()) {
                    resume = resume.set("model_candidates", candidates);
                }
            }
        }
        resume = self.model_admissions.metadata(resume);
        let private = recovery::StrategyPrivateState {
            strategy_instance: self.config.strategy_id.clone(),
            manifest_digest: Some(self.installed_manifest_digest),
            state_schema: self.state.schema.clone(),
            // The background writer seals the immutable raw snapshot after coalescing.
            state_digest: Digest::ZERO,
            warmup_samples: self.state.samples,
            accepted_cursor: self.state.accepted_cursor,
            raw_state: Vec::new(),
        };
        let metadata = private.to_metadata_json();
        #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
        let metadata = match &self.observer {
            Some(observer) => metadata.set("paused_observer", observer.state.clone()),
            None => metadata,
        };
        metadata.set("resume", resume)
        .set("dedup", self.dedup.checkpoint())
        .set("source_cuts", Json::array(self.source_cuts.iter().map(|((_, product, _),cut)|
            Json::object().set("product", Json::str(product)).set("cut", cut.to_json())).collect()))
        .set("account", checkpoint_account(account))
        .set(
            "quality",
            self.quality.gap_checkpoint(self.installed_manifest_digest),
        )
    }

    fn report(&self) -> Json {
        let engine = self.engine.report(&self.state);
        engine
            .set("adoption_gated_decisions", Json::int(self.model_admissions.gated_decisions as i64))
            .set("adoption_gated_actions", Json::int(self.model_admissions.gated_actions as i64))
            .set("last_adoption_gated_cursor", self.model_admissions.last_gated_cursor.map_or(Json::Null, |n| Json::int(n as i64)))
            .set("unconfirmed_adoptions", Json::int((self.model_admissions.facts.len() - self.model_admissions.confirmations.len()) as i64))
            .set("strategy", Json::str(self.config.strategy_id.clone()))
            .set("logical_run", Json::str(self.config.logical_run.clone()))
            .set("venue", Json::str(self.config.venue.clone()))
            .set("instrument", Json::str(self.config.instrument.clone()))
            .set("product", Json::str(self.config.product.as_str()))
            .set(
                "installed_manifest_digest",
                Json::str(self.installed_manifest_digest.hex()),
            )
            .set(
                "core_accepted_cursor",
                Json::int(self.core_accepted_cursor as i64),
            )
            .set("proposals", Json::int(self.proposals as i64))
            .set("receipts", Json::int(self.receipts as i64))
            .set(
                "skipped_no_decision",
                Json::int(self.skipped_no_decision as i64),
            )
            .set("skipped_no_events", Json::int(self.skipped_no_events as i64))
            .set("events_applied", Json::int(self.events_applied as i64))
            .set("cut_steps", Json::int(self.cut_ordinal as i64))
            .set("typed_steps", Json::int(self.typed_ordinal as i64))
            .set("gap_events_skipped", Json::int(self.gap_events as i64))
            .set(
                "partial_events_skipped",
                Json::int(self.partial_events as i64),
            )
            .set("quality", self.quality.report())
            .set(
                "decision_ready",
                Json::Bool(self.quality.decision_ready()),
            )
            .set(
                "status",
                Json::str(if self.quality.decision_ready() {
                    "READY"
                } else {
                    "NOT_READY"
                }),
            )
            .set("undeclared_events_skipped", Json::int(self.undeclared_events as i64))
            .set(
                "depth_shortfall_events",
                Json::int(self.depth_shortfall_events as i64),
            )
            .set("engine_errors", Json::int(self.engine_errors as i64))
            .set("dedup", self.dedup.to_json())
            .set(
                "receipt_dispositions",
                Json::Object(
                    self.receipt_dispositions
                        .iter()
                        .map(|(kind, count)| (kind.clone(), Json::int(*count as i64)))
                        .collect(),
                ),
            )
            .set("checkpoint", self.background.metrics_json())
            .set("checkpoint_verified_generation", Json::int(self.checkpoint_verified_generation as i64))
            .set("trace_enabled", Json::Bool(self.trace_enabled))
    }
}

fn authoritative_depth(event: &NormalizedMarketEvent) -> Option<usize> {
    matches!(event.payload, myrmeon_core::market::MarketPayload::Book { .. }).then(||
        event.payload.absolute_book().map_or(0, |(bids, asks)| bids.len().min(asks.len())))
}

// ---------------------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------------------

pub(crate) fn paper_recovery_policy(manifest: &StrategyManifest) -> &'static str {
    let instances = manifest.calculation_plan.iter().flat_map(|plan| &plan.instances)
        .filter(|node| node.component_id == "online.candle");
    let mut candle = false;
    let mut event_boundary = false;
    let mut adoption = false;
    for node in instances {
        candle = true;
        adoption |= node.semantic_version == "2";
        let backend = node.parameters.get("backend").and_then(Json::as_str).unwrap_or("cpu");
        let training = node.parameters.get("training").and_then(Json::as_str).unwrap_or("online");
        if backend != "cpu" {
            return "ASYNC_CHECKPOINT_AT_DISCONNECT_ONLY";
        }
        if training == "window" && node.semantic_version != "2" {
            if node.parameters.get("deterministic_worker_recovery").and_then(Json::as_bool) != Some(true) {
                return "ASYNC_CHECKPOINT_AT_DISCONNECT_ONLY";
            }
            event_boundary = true;
        }
    }
    if adoption { "CANDLE_CPU_ASYNC_ADOPTION" }
    else if event_boundary { "CANDLE_CPU_EVENT_BOUNDARY" }
    else if candle { "CANDLE_CPU_ONLINE" }
    else { "DETERMINISTIC_COMPONENTS" }
}

fn negotiated_adoption_protocol(installed: &Json, resume: Option<&Json>) -> Result<ManagedAdoptionProtocol> {
    use ManagedAdoptionProtocol::{Legacy, OrderedV2, OrderedV3};
    let offered = match installed.get("model_adoption_protocol").map(Json::as_str) {
        None => Legacy,
        Some(Some("ORDERED_AD_V2")) => OrderedV2,
        Some(Some("ORDERED_AD_V3")) => OrderedV3,
        _ => return Err(EconError::Unsupported("unknown managed model adoption protocol")),
    };
    if let Some(saved) = resume.and_then(|r| r.get("model_adoption_protocol")) {
        return match (saved.as_str(), offered) {
            (Some("ORDERED_AD_V2"), OrderedV2 | OrderedV3) => Ok(OrderedV2),
            (Some("ORDERED_AD_V3"), OrderedV3) => Ok(OrderedV3),
            _ => Err(EconError::Conflict { what: "persisted managed model adoption protocol unavailable" }),
        };
    }
    let clean = installed.get("worker_recovery").is_some_and(|r|
        r.get("clean_cross_service_restore").and_then(Json::as_bool) == Some(true) && r.int_field("replay_frames") == Ok(0));
    Ok(if resume.is_none() || clean { offered } else { Legacy })
}

pub fn run(config_path: &Path) -> Result<()> {
    use crate::product_env::{setting, TRACE_RUN_ID, WORKER_TICKET};
    let trace_dir = setting(TRACE_ENV)?;
    let trace_run_id = setting(TRACE_RUN_ID)?;
    let managed_ticket = setting(WORKER_TICKET)?;
    let mut config = WorkerConfig::load(config_path)?;
    let managed_ordered_candle = config.mode.uses_native_venue() && managed_ticket.is_some()
        && config.manifest.requires_managed_ordered_candle()
        && paper_recovery_policy(&config.manifest) == "CANDLE_CPU_ASYNC_ADOPTION";
    let (mut engine, bindings, _) = build_engine(&config, &[], managed_ordered_candle)?;
    if let WorkerEngine::Component(component) = &engine {
        config.manifest = component.manifest().ok_or(EconError::Unsupported("missing installed plan manifest"))?.clone();
    }
    let async_adoption = config.manifest.calculation_plan.iter().flat_map(|plan| &plan.instances)
        .any(|node| node.component_id == "online.candle" && node.semantic_version == "2");
    let managed_paper = config.mode == Mode::Paper && managed_ticket.is_some();
    if async_adoption && !(managed_paper || managed_ordered_candle) {
        return Err(EconError::Unsupported("online.candle@2 Worker requires a managed ordered input owner"));
    }
    let recovery_policy = if managed_paper || managed_ordered_candle {
        paper_recovery_policy(&config.manifest)
    } else {
        "UNMANAGED"
    };
    if recovery_policy == "CANDLE_CPU_EVENT_BOUNDARY" {
        if let WorkerEngine::Component(engine) = &mut engine {
            engine.enable_deterministic_replay_training();
        }
    }
    if async_adoption {
        if recovery_policy != "CANDLE_CPU_ASYNC_ADOPTION" {
            return Err(EconError::Unsupported("mixed plan lacks an exact managed model recovery policy"));
        }
    }
    let run_id = trace_run_id
        // Managed PAPER pages verify the run against the installation timeline.
        .filter(|value| !managed_paper && !value.trim().is_empty())
        .unwrap_or_else(|| config.logical_run.clone());
    let boot = boot_namespace(&config.boot_file)
        .map_err(|e| EconError::InvalidInput(format!("boot: {e}")))?;
    let mut stream = TcpStream::connect(&config.service_addr)
        .map_err(|e| EconError::InvalidInput(format!("connect service: {e}")))?;
    set_timeouts(&stream, 60_000, 60_000)
        .map_err(|e| EconError::InvalidInput(format!("worker socket: {e}")))?;
    handshake_client(
        &mut stream,
        PeerRole::Worker,
        &config.token,
        &boot,
        &config.strategy_id,
    )
    .map_err(|e| EconError::InvalidInput(format!("worker handshake: {e}")))?;
    let (saved_envelope, mut persisted) = crate::worker_checkpoint::read(&config.state_path, &config.strategy_id);
    let resume = saved_envelope.as_ref().and_then(|v| v.get("resume"));
    let install = protocol::message(protocol::WORKER_INSTALL)
        .set("resume_checkpoint", resume.cloned().unwrap_or(Json::Null))
        .set("strategy", Json::str(config.strategy_id.clone()))
        .set("execution_instrument", Json::str(&config.instrument))
        .set(
            "source_bindings",
            Json::array(
                config
                    .source_bindings
                    .iter()
                    .map(SourceBinding::to_json)
                    .collect(),
            ),
        )
        .set("manifest", config.manifest.to_json())
        .set("program", config.program.to_json())
        .set("paper_recovery_policy", Json::str(recovery_policy))
        .set("checkpoint_watermark", Json::Bool(matches!(recovery_policy,
            "DETERMINISTIC_COMPONENTS" | "CANDLE_CPU_ONLINE" | "CANDLE_CPU_EVENT_BOUNDARY" | "CANDLE_CPU_ASYNC_ADOPTION")))
        .set("mode", Json::str(config.mode.as_str()))
        .set("logical_run", Json::str(config.logical_run.clone()))
        .set("engine", Json::str(config.engine_mode.clone()));
    let install = if async_adoption {
        install.set("preferred_model_adoption_protocol", Json::str("ORDERED_AD_V3"))
    } else { install };
    let install = match managed_ticket {
        Some(ticket) => install.set("management_ticket", Json::str(ticket)),
        None => install,
    };
    write_frame(&mut stream, &install)
        .map_err(|e| EconError::InvalidInput(format!("install: {e}")))?;
    let installed = read_frame(&mut stream)
        .map_err(|e| EconError::InvalidInput(format!("install reply: {e}")))?;
    if installed.str_field("type").unwrap_or("") != protocol::WORKER_INSTALLED {
        return Err(EconError::InvalidInput(format!(
            "worker not installed: {}",
            installed.canonical_string()
        )));
    }
    let auth_generation = installed.int_field("auth_generation").unwrap_or(1) as u64;
    let capital_dispatch_generation = installed.get("capital_dispatch_generation").and_then(Json::as_bool) == Some(true);
    let checkpoint_auth_generation = installed.uint_field("checkpoint_auth_generation").unwrap_or(auth_generation);
    // The Service owns the Worker session identity and program digest; they are echoed into
    // every commit extension so an old-owner or stale-install ACK can never advance a newer
    // Service durable watermark.
    let checkpoint_owner_session = installed.get("session").and_then(Json::as_i64).unwrap_or(0).max(0) as u64;
    let checkpoint_program_digest = installed.get("program_digest").and_then(Json::as_str)
        .and_then(|hex| Digest::parse_hex(hex).ok());
    let managed_recovery = installed.get("managed_recovery_required").and_then(Json::as_bool) == Some(true);
    if config.manifest.order_deadline_ns.is_some() {
        let grant=installed.get("execution_authorization").ok_or_else(||EconError::InvalidInput("missing execution authorization".into()))?;
        let grant=myrmeon_core::strategy::ExecutionAuthorization::from_json(grant)?;
        grant.validate(&config.manifest)?;
        if grant.auth_generation!=auth_generation { return Err(EconError::InvalidInput("stale execution authorization".into())); }
    }
    // Announced feed capabilities let the worker reject an unsupported declared channel or
    // depth explicitly instead of silently never receiving it.
    let mut capabilities: Vec<protocol::MarketCapability> = Vec::new();
    if let Some(items) = installed.get("market_capability").and_then(Json::as_array) {
        for item in items {
            match protocol::reader_capability_from(item) {
                Ok(capability) => capabilities.push(capability),
                Err(error) => {
                    let _ = jsonutil::save(
                        &config.ready_file,
                        &Json::object()
                            .set("status", Json::str("BLOCKED"))
                            .set("reason", Json::str("BAD_MARKET_CAPABILITY"))
                            .set("error", Json::str(error.to_string())),
                    );
                    return Err(error);
                }
            }
        }
    }
    if async_adoption && !(installed.get("checkpoint_watermark").and_then(Json::as_bool) == Some(true)
        && installed.get("durable_watermark_required").and_then(Json::as_bool) == Some(true) && checkpoint_owner_session > 0) {
        return Err(EconError::Unsupported("managed model adoption requires a verified ordered Worker stream"));
    }
    let adoption_protocol = if async_adoption {
        let protocol = negotiated_adoption_protocol(&installed, resume)?;
        if managed_ordered_candle && protocol != ManagedAdoptionProtocol::OrderedV3 {
            return Err(EconError::Unsupported("managed Candle contracts require ordered A/D v3"));
        }
        if let WorkerEngine::Component(engine) = &mut engine { engine.set_managed_adoption_protocol(protocol); }
        protocol
    } else { ManagedAdoptionProtocol::Legacy };
    let capability_status = validate_bindings(&bindings, &capabilities)?;
    let installed_manifest_digest = engine.installed_manifest_digest(&config.manifest);
    // The Core accepted decision cursor is announced by the service with WORKER_INSTALLED;
    // a worker may not silently assume cursor 0 if the announcement is missing.
    let core_accepted_cursor = match installed.int_field("accepted_cursor") {
        Ok(value) => value.max(0) as u64,
        Err(_) => {
            let blocked = Json::object()
                .set("status", Json::str("BLOCKED"))
                .set("strategy", Json::str(config.strategy_id.clone()))
                .set(
                    "reason",
                    Json::str("CORE_ACCEPTED_CURSOR_NOT_ANNOUNCED"),
                )
                .set("pid", Json::int(std::process::id() as i64));
            let _ = jsonutil::save(&config.ready_file, &blocked);
            let report_path = config
                .report_path
                .clone()
                .unwrap_or_else(|| config.log_path.with_extension("report.json"));
            let _ = jsonutil::save(
                &report_path,
                &Json::object()
                    .set("schema", Json::str("myrmeon-worker-report/1"))
                    .set("strategy", Json::str(config.strategy_id.clone()))
                    .set("status", Json::str("BLOCKED"))
                    .set(
                        "reason",
                        Json::str("CORE_ACCEPTED_CURSOR_NOT_ANNOUNCED"),
                    )
                    .set(
                        "restore",
                        Json::object()
                            .set("outcome", Json::str("UNRECOVERABLE"))
                            .set(
                                "reason",
                                Json::str("CORE_ACCEPTED_CURSOR_NOT_ANNOUNCED"),
                            )
                            .set("required_approval_ref", Json::str("worker-reinstall")),
                    ),
            );
            return Err(EconError::InvalidInput(
                "WORKER_INSTALLED did not announce the Core accepted decision cursor".into(),
            ));
        }
    };
    // Private-state restore is explicit: EQUIVALENT_RESTORE / APPROVED_REINITIALIZATION /
    // UNRECOVERABLE, classified against the installed manifest identity and the Core cursor.
    // A silent cursor-0 fallback is never used.
    let negotiation = installed.get("worker_recovery");
    let clean_restore = clean_restore_kind(&installed, &config, recovery_policy, resume)?;
    let field = |name: &str| negotiation.and_then(|n| n.get(name));
    let flag = |name: &str| field(name).and_then(Json::as_bool) == Some(true);
    let scope = field("scope").and_then(Json::as_str).unwrap_or_default();
    let epoch = field("service_epoch").and_then(Json::as_i64).unwrap_or_default() as u64;
    let same_epoch = flag("same_epoch");
    let track_capital = flag("capital_checkpoint_required") && config.mode.uses_native_venue()
        && capital_dispatch_generation && paper_recovery_policy(&config.manifest) == "DETERMINISTIC_COMPONENTS"
        && config.program.custom().is_none();
    let resumed_capital = flag("capital_cross_service_restore") && track_capital && !same_epoch
        && epoch > 1 && flag("input_coverage")
        && field("replay_frames").and_then(Json::as_i64) == Some(0)
        && resume.is_some_and(|r| r.uint_field::<u64>("service_epoch") == Ok(epoch - 1)
            && r.get("input_cursor") == field("input_head")
            && r.uint_field::<u64>("accepted_cursor") == Ok(core_accepted_cursor))
        && saved_envelope.as_ref().is_some_and(|h|
            crate::worker_checkpoint::verified_pending(h).is_ok_and(|p| p.is_empty()));
    let can_replay = flag("anchor_valid") && flag("receipts_complete")
        && resume.and_then(|r| r.get("scope")).and_then(Json::as_str) == Some(scope)
        && (resumed_capital || same_epoch && flag("input_coverage") || !same_epoch && flag("clean_cross_service_restore")
            && flag("input_coverage") && resume.and_then(|r| r.get("clean_close")).and_then(Json::as_bool) == Some(true));
    let ambiguous_adoption = async_adoption && resume.is_some_and(|resume| {
        resume.get("clean_close").and_then(Json::as_bool) != Some(true)
            && resume.get("model_candidates").and_then(Json::as_array)
                .is_some_and(|candidates| !candidates.is_empty())
    });
    if ambiguous_adoption {
        // A candidate-only checkpoint may precede a model switch that never reached
        // a publication checkpoint. It cannot establish which model the suffix used.
        persisted = recovery::PersistedStrategyState::Unreadable {
            reason: "MODEL_ADOPTION_UNRECORDED".into(),
        };
    } else if negotiation.is_some() && !can_replay && matches!(persisted, recovery::PersistedStrategyState::Present(_)) {
        persisted = recovery::PersistedStrategyState::Unreadable {
            reason: "original strategy input prefix or receipt anchor is unproven".into()
        };
    }
    let base_cursor = if can_replay { resume.unwrap().int_field("accepted_cursor")? as u64 } else { core_accepted_cursor };
    let restore = restore_private(&mut engine, &config, installed_manifest_digest, base_cursor, persisted,
        flag("first_start") || (negotiation.is_none() && installed.get("first_start_proven").and_then(Json::as_bool) == Some(true)))?;
    let mut restore_status = restore_json(&restore);
    let mut state = restore.state;
    let trace = TraceWriter::open(trace_dir, run_id, &config.strategy_id);
    let trace_enabled = trace.is_some();
    let worker_scope = format!("{}-{}", config.venue, config.instrument);
    let initial_generation = if can_replay && restore.kind == RestoreKind::EquivalentRestore {
        saved_envelope.as_ref().and_then(|v| v.get("checkpoint_generation")).and_then(Json::as_i64)
            .map(u64::try_from).transpose().map_err(|_| crate::worker_adoption::conflict())?.unwrap_or(0)
    } else { 0 };
    let background = BackgroundWriter::spawn_from_generation(
        initial_generation, config.log_path.clone(),
        config.state_path.clone(),
        64,
        crate::faults::Context::beside(&config.log_path, Some(config.mode.as_str()),
            Some(&worker_scope), Some(&config.logical_run)),
    );
    let required_depth: BTreeMap<String, u32> = bindings
        .iter()
        .filter(|binding| {
            matches!(
                binding.channel,
                ChannelKind::BookSnapshot | ChannelKind::BookDelta
            )
        })
        .map(|binding| (binding.alias.clone(), binding.required_depth))
        .collect();
    if restore.kind == RestoreKind::Unrecoverable
        || flag("capital_cross_service_restore") && !(resumed_capital && can_replay && restore.kind == RestoreKind::EquivalentRestore)
        || managed_recovery && !(can_replay && (same_epoch || flag("clean_cross_service_restore")) && restore.kind == RestoreKind::EquivalentRestore) {
        // Fail-closed: publish the named outcome and do not start the strategy at all.
        let blocked = Json::object()
            .set("status", Json::str("BLOCKED"))
            .set("strategy", Json::str(config.strategy_id.clone()))
            .set("engine", Json::str(engine.mode_name()))
            .set("restore", restore_status.clone())
            .set("pid", Json::int(std::process::id() as i64));
        let _ = jsonutil::save(&config.ready_file, &blocked);
        let report = Json::object()
            .set("schema", Json::str("myrmeon-worker-report/1"))
            .set("strategy", Json::str(config.strategy_id.clone()))
            .set("status", Json::str("BLOCKED"))
            .set("restore", restore_status)
            .set("reason", Json::str(restore.reason.clone()));
        let report_path = config
            .report_path
            .clone()
            .unwrap_or_else(|| config.log_path.with_extension("report.json"));
        let _ = jsonutil::save(&report_path, &report);
        return Err(EconError::InvalidInput(format!(
            "worker private state is UNRECOVERABLE: {}",
            restore.reason
        )));
    }
    let mut quality = WorkerQuality::classify(
        &bindings,
        config.component_plan.as_ref(),
        &config.program,
        &config.decision_triggers,
        (
            config.venue.clone(),
            config.product,
            config.instrument.clone(),
        ),
    );
    let gap_path = config.state_path.with_added_extension("gaps.json");
    if can_replay && restore.kind == RestoreKind::EquivalentRestore {
        let saved = saved_envelope.as_ref().and_then(|v| v.get("quality"))
            .ok_or_else(|| EconError::InvalidInput("checkpoint lacks quality coverage".into()))?;
        quality.restore_gaps(saved, installed_manifest_digest)?;
    } else if restore.approval_ref.is_some()
        || (!gap_path
            .try_exists()
            .map_err(|e| EconError::InvalidInput(e.to_string()))?
            && restore.reason == "FIRST_START_NO_PRIVATE_STATE"
            && core_accepted_cursor == 0)
    {
        let initial = quality.gap_checkpoint(installed_manifest_digest);
        if jsonutil::save_durable(&gap_path, &initial).is_err() { background.save_quality(initial); }
    } else {
        quality.restore_gaps(&jsonutil::load(&gap_path)?, installed_manifest_digest)?;
        if let WorkerEngine::Component(component) = &mut engine {
            for gap in quality.last_gap.values() { component.observe_missing_trigger(gap); }
        }
    }
    // Restored quality facts are applied before the first market step so a checkpoint cannot
    // expose a pre-gap cached value in the window between restore and the first cut.
    if let WorkerEngine::Component(component) = &mut engine {
        quality.apply_to(component);
    }
    #[cfg(not(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures")))]
    if saved_envelope.as_ref().is_some_and(|file| file.get("paused_observer").is_some())
        || installed.get("paused_observer").is_some() || installed.get("observer_batch_digest").is_some()
    {
        return Err(EconError::Unsupported("controlled observation checkpoint"));
    }
    let mut runtime = WorkerRuntime {
        #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
        observer: managed_observer::enroll(&installed, saved_envelope.as_ref(), &config, managed_paper, clean_restore)?,
        config: config.clone(),
        engine,
        state: std::mem::take(&mut state),
        clock: CutClock::new(),
        bindings,
        required_depth,
        source_cuts: BTreeMap::new(),
        last_account: AccountView::default(),
        dedup: OccurrenceDedup::new(8192),
        quality,
        background,
        trace,
        lag_sample: crate::lag_sample::Sampler::open(),
        trace_enabled,
        stream,
        frame_sender: WorkerFrameSender::default(),
        auth_generation,
        capital_dispatch_generation,
        installed_manifest_digest,
        core_accepted_cursor,
        recovery_scope: scope.to_owned(),
        paper_recovery_policy: recovery_policy,
        adoption_protocol,
        checkpoint_watermark_enabled: installed.get("checkpoint_watermark").and_then(Json::as_bool) == Some(true),
        catch_up_queue: None,
        service_epoch: epoch,
        input_cursor: if can_replay { resume.unwrap().int_field("input_cursor")? as u64 }
            else { field("input_head").and_then(Json::as_i64).unwrap_or(0) as u64 },
        checkpoint_program_digest,
        checkpoint_owner_session,
        checkpoint_auth_generation,
        checkpoint_pending_ack: None,
        checkpoint_verified_generation: 0,
        publication_dirty: false,
        last_local_generation: initial_generation,
        replay_checkpoint_owner: resume.and_then(|r| r.uint_field("owner_session").ok()),
        model_admissions: Default::default(),
        final_boundary: None,
        final_generation: None,
        final_boundary_started: None,
        last_decision_key: if restore.approval_ref.is_some() {
            field("latest_decision_key").and_then(Json::as_str).map(str::to_owned)
        } else { None },
        pending_decisions: BTreeMap::new(),
        clean_restore,
        original_receipts: BTreeMap::new(),
        replaying: false,
        proposals: 0,
        skipped_no_decision: 0,
        skipped_no_events: 0,
        receipts: 0,
        receipt_dispositions: BTreeMap::new(),
        cut_ordinal: 0,
        typed_ordinal: 0,
        last_cut_published_utc_ns: None,
        last_cut_handled_wall_ns: None,
        events_applied: 0,
        gap_events: 0,
        partial_events: 0,
        undeclared_events: 0,
        depth_shortfall_events: 0,
        engine_errors: 0,
        carrier_from_boundary: 0,
    };
    runtime.state.accepted_cursor = restore.cursor;
    if config.mode == Mode::Paper && !can_replay && restore.kind == RestoreKind::EquivalentRestore {
        // Unmanaged Paper can restore the same verified local occurrence history
        // even when the Service does not offer a retained frame prefix.
        if let (Some(saved), Some(resume)) = (saved_envelope.as_ref(), resume) {
            if resume.str_field("scope") == Ok(runtime.recovery_scope.as_str())
                && resume.uint_field("accepted_cursor") == Ok(restore.cursor)
            {
                if let Some(dedup) = saved.get("dedup") {
                    runtime.dedup.restore(dedup)?;
                }
            }
        }
    }
    let clean_restore_only = clean_restore != CleanRestore::None;
    if can_replay && restore.kind == RestoreKind::EquivalentRestore {
        let resumed = (|| -> Result<()> {
            let saved = saved_envelope.as_ref().unwrap();
            let resume = resume.unwrap();
            runtime.restore_model_admissions(resume, initial_generation)?;
            runtime.last_decision_key = resume.get("last_decision_key").and_then(Json::as_str).map(str::to_owned);
            runtime.dedup.restore(saved.get("dedup").ok_or(EconError::Unsupported("missing checkpoint source cursors"))?)?;
            runtime.last_account = parse_account_view(saved.get("account"))?;
            for row in saved.get("source_cuts").and_then(Json::as_array).into_iter().flatten() {
                let cut = MarketCut::from_json(row.get("cut").ok_or(EconError::Unsupported("missing saved book"))?)?;
                runtime.source_cuts.insert((cut.venue.as_str().into(), row.str_field("product")?.into(), cut.instrument.as_str().into()), cut);
            }
            if managed_recovery {
                runtime.pending_decisions = crate::worker_checkpoint::verified_pending(saved)?;
            } else {
                for (key, value) in resume.get("pending_decisions").and_then(Json::as_object).into_iter().flatten() {
                    runtime.pending_decisions.insert(key.clone(), Digest::parse_hex(value.as_str().unwrap_or(""))?);
                }
            }
            for row in field("original_receipts").and_then(Json::as_array).into_iter().flatten() {
                let receipt = DecisionReceipt::from_json(row.get("receipt").ok_or(EconError::Unsupported("missing original receipt"))?)?;
                let original = (Digest::parse_hex(row.str_field("payload_digest")?)?, receipt);
                if runtime.original_receipts.insert(original.1.decision_key.clone(), original).is_some() {
                    return Err(EconError::Conflict { what: "duplicate original receipt identity" });
                }
            }
            runtime.replaying = true;
            let count = field("replay_frames").and_then(Json::as_i64).unwrap_or_default();
            for _ in 0..count {
                let frame = read_frame(&mut runtime.stream).map_err(|e| EconError::InvalidInput(format!("worker input replay: {e}")))?;
                runtime.process_frame(&frame)?;
            }
            let mut remaining: Vec<_> = runtime.original_receipts.values().map(|(_, receipt)| receipt.clone()).collect();
            remaining.sort_by_key(|receipt| receipt.accepted_cursor);
            for receipt in remaining { runtime.handle_receipt(&protocol::receipt_message(&receipt))?; }
            // On a proven clean STOP, an unadmitted proposal can be present at the
            // sealed boundary. Keep its exact identity in the read-only restored image.
            if (!clean_restore_only && !runtime.pending_decisions.is_empty())
                || runtime.state.accepted_cursor != core_accepted_cursor {
                return Err(EconError::Conflict { what: "private transitions do not cover every original decision" });
            }
            runtime.replaying = managed_recovery;
            restore_status = restore_status.clone().set("cursor", Json::int(core_accepted_cursor as i64))
                .set("replayed_inputs", Json::int(count)).set("original_receipts_applied", Json::int(runtime.receipts as i64))
                .set("checkpoint_input_cursor", resume.get("input_cursor").cloned().unwrap_or(Json::Null))
                .set("replayed_input_cursor", Json::int(runtime.input_cursor as i64))
                .set("paper_recovery_policy", Json::str(recovery_policy))
                .set("last_decision_key", runtime.last_decision_key.as_ref().map(Json::str).unwrap_or(Json::Null));
            if !managed_recovery && !track_capital { runtime.background.save_state(runtime.private_state_envelope(false)); }
            Ok(())
        })();
        if let Err(err) = resumed {
            let blocked = Json::object().set("status", Json::str("BLOCKED")).set("strategy", Json::str(&config.strategy_id))
                .set("restore", Json::object().set("outcome", Json::str("UNRECOVERABLE")).set("reason", Json::str(err.to_string())));
            jsonutil::save(&config.ready_file, &blocked)?;
            return Err(err);
        }
    }
    if let Some(spec) = config.program.custom().filter(|spec| spec.external()) {
        let require_history = clean_restore == CleanRestore::PausedPaper && spec.rust_process && spec.paper_replay.is_none();
        #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
        let require_history = require_history && !paused_fills::authorized(&installed, &config);
        if require_history {
            crate::python_worker::prepare_bound(spec, config.mode == Mode::Paper, true)?;
        } else {
            crate::python_worker::prepare(spec, config.mode == Mode::Paper)?;
        }
    }
    let ready = Json::object()
        .set("status", Json::str("READY"))
        .set("strategy", Json::str(config.strategy_id.clone()))
        .set("engine", Json::str(runtime.engine.mode_name()))
        .set("paper_recovery_policy", Json::str(recovery_policy))
        .set("restore", restore_status.clone())
        .set("capability", capability_status.clone())
        .set(
            "core_accepted_cursor",
            Json::int(runtime.core_accepted_cursor as i64),
        )
        .set("trace_enabled", Json::Bool(trace_enabled))
        .set(
            "input_queue",
            Json::str("bounded-independent-consumer"),
        )
        .set("pid", Json::int(std::process::id() as i64));
    // Bind the separate launch file to this particular PAPER session. At an
    // idle handoff, both Workers may have the same input and decision cursors.
    let ready = if config.mode == Mode::Paper && checkpoint_owner_session > 0 {
        ready.set("owner_session", Json::int(checkpoint_owner_session as i64))
            .set("service_epoch", Json::int(runtime.service_epoch as i64))
            .set("initial_checkpoint_generation", Json::int(initial_generation as i64))
            .set("manifest_digest", Json::str(installed_manifest_digest.hex()))
    } else { ready };
    if track_capital {
        // Anchor even a wholly idle predecessor. Later snapshots use the
        // existing background writer and must cover the exact last input.
        runtime.private_state_envelope(false).encode_generation(initial_generation)?.commit(&runtime.config.state_path)?;
    }
    if installed.get("managed_ready_required").and_then(Json::as_bool)==Some(true){
        let ready_frame=protocol::message("MANAGED_WORKER_READY").set("generation",Json::int(auth_generation as i64))
            .set("manifest_digest",Json::str(installed_manifest_digest.hex()))
            .set("outcome", Json::str(restore_status.str_field("outcome")?))
            .set("input_cursor", Json::int(runtime.input_cursor as i64))
            .set("accepted_cursor", Json::int(runtime.state.accepted_cursor as i64));
        let ready_frame = if clean_restore_only {
            let facts = runtime.model_admissions.metadata(Json::object());
            ready_frame.set("clean_restore", Json::object()
                .set("input_cursor", Json::int(runtime.input_cursor as i64))
                .set("accepted_cursor", Json::int(runtime.state.accepted_cursor as i64))
                .set("pending_digest", Json::str(runtime.pending_identity_digest().hex()))
                .set("receipt_digest", Json::str(runtime.receipt_identity_digest().hex()))
                .set("state_digest", Json::str(Digest::of(&runtime.engine.snapshot(&runtime.state)).hex()))
                .set("model_adoptions_digest", Json::str(Digest::of_json(facts.get("model_adoptions").unwrap_or(&Json::Null)).hex()))
                .set("adoption_confirmations_digest", Json::str(Digest::of_json(facts.get("adoption_confirmations").unwrap_or(&Json::Null)).hex())))
        } else {
            ready_frame
        };
        write_frame(&mut runtime.stream,&ready_frame).map_err(|e|EconError::InvalidInput(format!("worker ready: {e}")))?;
    }
    if negotiation.is_some() && ["ordinary_paper_restart","live_recovery_witness"].iter().any(|flag| installed.get(flag).and_then(Json::as_bool) == Some(true)) {
        write_frame(&mut runtime.stream, &protocol::message("WORKER_RECOVERY_READY")
            .set("manifest_digest", Json::str(installed_manifest_digest.hex()))
            .set("auth_generation", Json::int(auth_generation as i64))
            .set("outcome", Json::str(restore_status.str_field("outcome")?)))
            .map_err(|err| EconError::InvalidInput(format!("worker recovery ready: {err}")))?;
    }
    let _ = jsonutil::save(&config.ready_file, &ready);
    // The socket reader admits into this Worker’s bounded FIFO. Saturation applies
    // transport backpressure only to this Worker session.
    let queue = Arc::new(MessageQueue::new());
    if managed_recovery && runtime.checkpoint_watermark_enabled && checkpoint_owner_session > 0
        && installed.get("durable_watermark_required").and_then(Json::as_bool) == Some(true)
    {
        runtime.catch_up_queue = Some(queue.clone());
    }
    let _close_input_queue = CloseInputQueue(Arc::clone(&queue));
    let read_stream = runtime
        .stream
        .try_clone()
        .map_err(|e| EconError::InvalidInput(format!("worker read clone: {e}")))?;
    spawn_message_reader(read_stream, queue.clone());
    let background_checkpoint = runtime.engine.uses_background_checkpoint();
    let mut last_checkpoint = (runtime.events_applied, Instant::now());
    let mut last_requested_cursor = runtime.input_cursor;
    let mut last_requested_at = Instant::now();
    let mut history_pressure = false;
    loop {
        // Coalesced, low-frequency durable acknowledgements use the existing sole
        // Worker socket writer. No new per-event hop or wait for disk completion.
        if runtime.checkpoint_watermark_enabled && !runtime.replaying {
            if let Some(watermark) = runtime.background.take_committed_state() {
                runtime.send_committed_state(watermark)?;
                history_pressure = false;
            }
            // R9 03: the final boundary checkpoint uses the same single-slot ACK path so a
            // lost final ACK is retransmitted exactly like an ordinary watermark.
            if let Some(final_ack) = runtime.background.take_committed_final() {
                let generation = final_ack.get("checkpoint_generation").and_then(Json::as_i64)
                    .unwrap_or(0).max(0) as u64;
                runtime.last_local_generation = generation;
                runtime.send_runtime_frame(&final_ack, "worker final checkpoint")?;
                runtime.background.note_ack_sent();
                runtime.checkpoint_pending_ack = Some(PendingCommitAck {
                    ack: final_ack, generation, sent_at: Instant::now(), attempts: 0,
                });
                runtime.final_generation = Some(generation);
            }
            runtime.retry_checkpoint_ack()?;
        }
        let next = if runtime.checkpoint_watermark_enabled {
            queue.poll(Duration::from_millis(50))
        } else {
            queue.pop().map(Some)
        };
        let Some(next) = next else { break; };
        if let Some((message, _waited)) = next {
            let before_checkpoint = runtime.background.requested_state.load(Ordering::Relaxed);
            let outcome = runtime.process_frame(&message);
            let requested = runtime.background.requested_state.load(Ordering::Relaxed) != before_checkpoint;
            if requested {
                last_requested_cursor = runtime.input_cursor;
                last_requested_at = Instant::now();
            }
            if outcome.is_ok() && (message.str_field("type") == Ok(protocol::DECISION_RECEIPT) || requested) {
                last_checkpoint = (runtime.events_applied, Instant::now());
            }
            if let Err(error) = outcome {
                if track_capital || runtime.frame_sender.failed || runtime.replaying || crate::python_worker::session_failed()
                    || (runtime.checkpoint_watermark_enabled && message.get("worker_input_cursor").is_some())
                    || matches!(&error, EconError::Conflict { what: "worker input prefix gap" | receipts::UNNUMBERED_RELEASE })
                {
                    // Do not acknowledge a cursor for a partially applied tagged input.
                    return Err(error);
                }
                runtime.background.log(&Json::object()
                    .set("kind", Json::str("STEP_ERROR"))
                    .set("detail", Json::str(error.to_string())));
            }
            history_pressure |= message.get("worker_checkpoint_pressure").and_then(Json::as_bool) == Some(true);
        }
        if runtime.final_boundary.is_none() && runtime.coalesced_checkpoint_policy() && !runtime.replaying
            && runtime.input_cursor != last_requested_cursor
            && (runtime.input_cursor.saturating_sub(last_requested_cursor) >= 32
                || last_requested_at.elapsed() >= Duration::from_secs(2)
                || (history_pressure && (runtime.input_cursor.saturating_sub(last_requested_cursor) >= 8
                    || last_requested_at.elapsed() >= Duration::from_millis(200))))
        {
            runtime.background.save_state(runtime.private_state_envelope(false));
            last_requested_cursor = runtime.input_cursor;
            last_requested_at = Instant::now();
            last_checkpoint = (runtime.events_applied, Instant::now());
        } else if runtime.final_boundary.is_none() && !runtime.coalesced_checkpoint_policy() && !runtime.replaying
            && background_checkpoint && runtime.events_applied != last_checkpoint.0
            && (runtime.events_applied.saturating_sub(last_checkpoint.0) >= 32
                || last_checkpoint.1.elapsed() >= Duration::from_secs(2))
        {
            runtime.background.save_state(runtime.private_state_envelope(false));
            last_checkpoint = (runtime.events_applied, Instant::now());
        }
        // R9 03: a normal-STOP Worker exits only after its final checkpoint was really
        // verified by the Service (real-file read-back). The bounded wait prevents a lost
        // or rejected final ACK from holding the process open indefinitely.
        if runtime.final_boundary.is_some() {
            let started = *runtime.final_boundary_started.get_or_insert_with(Instant::now);
            if matches!(runtime.final_stop_exit(), Ok(true)) {
                break;
            }
            if started.elapsed() >= Duration::from_secs(8) {
                return Err(EconError::InvalidInput(
                    "final STOP checkpoint was not verified before the deadline".into(),
                ));
            }
        }
    }
    if runtime.replaying {
        return Err(EconError::Conflict { what: "managed Worker disconnected before catch-up boundary" });
    }
    // Capture the report before consuming the background/trace writers.
    // A negotiated bounded-recovery socket can be closed for capacity exhaustion
    // or a network failure. EOF is not proof of a clean cross-Service boundary.
    // Same-Service replay still uses the exact retained suffix. A separately proven
    // clean shutdown barrier is required before granting cross-Service clean restore.
    let final_exit = runtime.final_stop_exit();
    let final_clean = matches!(final_exit, Ok(true));
    let input_failure = queue.exit_cause(final_clean);
    // A verified final normal-STOP image IS the last durable file; never overwrite it
    // with an additional non-clean checkpoint after the boundary.
    if !final_clean {
        runtime.background.save_state(runtime.private_state_envelope(false));
    }
    let queue_backlog = queue.backlog();
    let mut report = runtime.report();
    let trace_report = match runtime.trace.take() {
        Some(trace) => {
            let base = trace.to_json(0, 0);
            let (written, dropped) = trace.finish();
            base.set("written", Json::int(written as i64))
                .set("dropped", Json::int(dropped as i64))
        }
        None => Json::object().set("enabled", Json::Bool(false)),
    };
    let state_requests = runtime.background.requested_state.load(Ordering::Relaxed);
    let (state_writes, dropped, state_failures, quality_failures) = runtime.background.finish();
    report = report
        .set("restore", restore_status)
        .set("capability", capability_status)
        .set("trace", trace_report)
        .set("state_requests", Json::int(state_requests as i64))
        .set("state_writes", Json::int(state_writes as i64))
        .set("state_checkpoint_failures", Json::int(state_failures as i64))
        .set("quality_checkpoint_failures", Json::int(quality_failures as i64))
        .set("dropped_background_logs", Json::int(dropped as i64))
        .set("input_queue", queue_backlog)
        .set("input_failure", input_failure.map_or(Json::Null, Json::str))
        .set("final_clean_completion", Json::Bool(final_clean))
        .set("final_checkpoint_generation", runtime.final_generation
            .map_or(Json::Null, |generation| Json::int(generation.min(i64::MAX as u64) as i64)))
        .set("final_boundary_cursor", runtime.final_boundary.as_ref()
            .and_then(|boundary| boundary.get("input_cursor").cloned()).unwrap_or(Json::Null))
        .set("pid", Json::int(std::process::id() as i64));
    let report_path = config
        .report_path
        .clone()
        .unwrap_or_else(|| config.log_path.with_extension("report.json"));
    let _ = jsonutil::save(&report_path, &report);
    final_exit?;
    match input_failure {
        Some(what) => Err(EconError::Conflict { what }),
        None => Ok(()),
    }
}

/// Rule truth evaluation helper exposed for worker-side diagnostics/fixtures.
pub fn truth_name(truth: TruthValue) -> &'static str {
    truth.as_str()
}

#[cfg(test)]
mod tests {
    struct FaultingFrameSink {
        bytes: Vec<u8>,
        fail_at: usize,
        fail_flush: bool,
        writes: usize,
    }

    impl std::io::Write for FaultingFrameSink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.writes += 1;
            if self.bytes.len() >= self.fail_at {
                return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "injected frame write failure"));
            }
            let count = bytes.len().min(self.fail_at - self.bytes.len());
            self.bytes.extend_from_slice(&bytes[..count]);
            Ok(count)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            if self.fail_flush {
                Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "injected completion failure"))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn worker_frame_sender_retires_after_partial_header_or_body() {
        use myrmeon_core::json::Json;
        use myrmeon_platform::ipc::IpcError;
        let first = Json::object().set("type", Json::str("PROPOSAL")).set("decision", Json::int(1));
        let second = Json::object().set("type", Json::str("PROPOSAL")).set("decision", Json::int(2));
        for fail_at in [0, 2, 9] {
            let mut sender = super::WorkerFrameSender::default();
            let mut sink = FaultingFrameSink { bytes: Vec::new(), fail_at, fail_flush: false, writes: 0 };
            assert!(sender.send(&mut sink, &first).is_err());
            assert!(sender.failed, "a transport failure is terminal to the Worker loop");
            assert_eq!(sink.bytes.len(), fail_at);
            let prefix = sink.bytes.clone();
            let writes = sink.writes;
            // Simulate a socket becoming writable again. No next frame may enter this
            // stream, including when the first failure happened before the first byte.
            sink.fail_at = usize::MAX;
            assert!(matches!(sender.send(&mut sink, &second), Err(IpcError::Closed)));
            assert_eq!(sink.writes, writes);
            assert_eq!(sink.bytes, prefix);
        }
    }

    #[test]
    fn worker_frame_sender_does_not_retry_delivered_frame_after_flush_error() {
        use myrmeon_core::json::Json;
        use myrmeon_platform::ipc::{read_frame_from, IpcError};
        let first = Json::object().set("type", Json::str("PROPOSAL")).set("decision", Json::int(1));
        let mut sender = super::WorkerFrameSender::default();
        let mut sink = FaultingFrameSink { bytes: Vec::new(), fail_at: usize::MAX, fail_flush: true, writes: 0 };
        assert!(sender.send(&mut sink, &first).is_err());
        assert_eq!(read_frame_from(&mut std::io::Cursor::new(&sink.bytes)).unwrap(), first);
        let delivered = sink.bytes.clone();
        sink.fail_flush = false;
        assert!(matches!(sender.send(&mut sink, &first), Err(IpcError::Closed)));
        assert_eq!(sink.bytes, delivered, "possibly delivered proposals are reconciled, not blindly resent");
    }

    #[test]
    fn worker_frame_sender_success_preserves_frozen_frames() {
        use myrmeon_core::json::Json;
        use myrmeon_platform::ipc::read_frame_from;
        let mut sender = super::WorkerFrameSender::default();
        let mut bytes = Vec::new();
        let first = Json::object().set("seq", Json::int(1));
        let second = Json::object().set("seq", Json::int(2));
        sender.send(&mut bytes, &first).unwrap();
        sender.send(&mut bytes, &second).unwrap();
        assert!(!sender.failed);
        let mut input = std::io::Cursor::new(bytes);
        assert_eq!(read_frame_from(&mut input).unwrap(), first);
        assert_eq!(read_frame_from(&mut input).unwrap(), second);
        assert_eq!(input.position() as usize, input.get_ref().len());
    }

    #[test]
    fn projected_position_requires_current_attested_account_field() {
        let old=myrmeon_core::json::Json::object().set("cash_free",myrmeon_core::json::Json::str("50"))
            .set("position",myrmeon_core::json::Json::str("-2.5"));
        let old_view=super::parse_account_view(Some(&old)).unwrap();
        assert_eq!(old_view.position,-250_000_000);
        assert_eq!(old_view.cash_free,5_000_000_000);
        assert_eq!(old_view.projected_position,None);
        let current=old.set("projected_position",myrmeon_core::json::Json::str("0"));
        assert_eq!(super::parse_account_view(Some(&current)).unwrap().projected_position,Some(0));
        assert_eq!(super::parse_account_view(None).unwrap().projected_position,None);
    }

    use super::*;
    use myrmeon_core::ids::{InstrumentId, Product, VenueId};

    fn test_program() -> Program {
        Program::from_json(
            &Json::object()
                .set("schema", Json::str("myrmeon-strategy-ir/1"))
                .set("rules", Json::array(Vec::new())),
        )
        .unwrap()
    }

    #[test]
    fn custom_callback_requires_component_worker_before_launch() {
        let mut config = test_config(Path::new("."));
        for language in ["PYTHON", "RUST_PROCESS"] {
            let program = serde_json::json!({
                "schema": "myrmeon-strategy-ir/1",
                "rules": [{"id":"custom","when":{"kind":"ALWAYS"},"action":{
                    "kind":"CUSTOM_STRATEGY","language":language,"name":"inventory_target",
                    "version":1,"source_sha256":Digest::of(b"fixture").hex(),
                    "inputs":{"position":{"kind":"POSITION"}},"outputs":["target"]
                }}]
            });
            config.program = Program::from_json(&Json::parse(&program.to_string()).unwrap()).unwrap();
            assert!(matches!(build_engine(&config, &[], false),
                Err(EconError::Unsupported("External strategies require the component-plan Worker"))));
        }
    }

    fn test_config(dir: &Path) -> WorkerConfig {
        WorkerConfig {
            service_addr: "127.0.0.1:1".into(),
            token: "test".into(),
            boot_file: PathBuf::new(),
            strategy_id: "unit-worker".into(),
            venue: "sim".into(),
            instrument: "BTCUSDT".into(),
            manifest: StrategyManifest::with_defaults("unit-worker").unwrap(),
            program: test_program(),
            fast_period: Some(3),
            slow_period: Some(8),
            logical_run: "unit-run".into(),
            mode: Mode::Paper,
            state_path: dir.join("worker-state.bin"),
            log_path: dir.join("worker.log"),
            ready_file: dir.join("ready.json"),
            report_path: None,
            component_plan: None,
            source_bindings: Vec::new(),
            decision_triggers: Vec::new(),
            product: Product::Spot,
            authorized_capabilities: vec!["READ_MARKET".into()],
            engine_mode: "legacy".into(),
            require_restore: false,
            reinitialize_approval: None,
            reinitialize_reason: String::new(),
            cut_deadline_ns: 5_000_000_000,
        }
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("worker-unit-tests")
            .join(format!(
                "{}-{}-{}",
                std::process::id(),
                name,
                jsonutil::now_ns()
            ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn legacy_engine() -> WorkerEngine {
        let mut engine = NativeProgramEngine::new(test_program(), 3, 8).unwrap();
        engine.set_scope(
            VenueId::new("sim").unwrap(),
            InstrumentId::new("BTCUSDT").unwrap(),
        );
        WorkerEngine::Legacy(engine)
    }

    fn runtime_fixture(config: WorkerConfig, engine: WorkerEngine) -> (WorkerRuntime, TcpStream) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (peer, _) = listener.accept().unwrap();
        stream.set_write_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
        let bindings = config.source_bindings.clone();
        let required_depth = bindings.iter().filter(|binding| is_book_channel(binding.channel))
            .map(|binding| (binding.alias.clone(), binding.required_depth)).collect();
        let quality = WorkerQuality::classify(&bindings, config.component_plan.as_ref(), &config.program,
            &config.decision_triggers, (config.venue.clone(), config.product, config.instrument.clone()));
        let background = BackgroundWriter::spawn(config.log_path.clone(), config.state_path.clone(), 16,
            crate::faults::Context::beside(&config.log_path, Some("PAPER"), Some("unit"), Some("unit")));
        let installed_manifest_digest = config.manifest.digest();
        (WorkerRuntime {
            config, engine, state: WorkerState::default(), clock: CutClock::new(), bindings,
            required_depth, source_cuts: BTreeMap::new(), last_account: AccountView::default(),
            #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
            observer: None,
            dedup: OccurrenceDedup::new(64), quality, background, trace: None, lag_sample: None, trace_enabled: false,
            stream, frame_sender: WorkerFrameSender::default(), auth_generation: 1,
            capital_dispatch_generation: false, installed_manifest_digest,
            core_accepted_cursor: 0, recovery_scope: "unit".into(), paper_recovery_policy: "unit", adoption_protocol: ManagedAdoptionProtocol::Legacy,
            checkpoint_watermark_enabled: false, catch_up_queue: None, service_epoch: 1, input_cursor: 0,
            checkpoint_program_digest: None, checkpoint_owner_session: 0, checkpoint_auth_generation: 1,
            checkpoint_pending_ack: None, checkpoint_verified_generation: 0,
            publication_dirty: false, last_local_generation: 0, replay_checkpoint_owner: None, model_admissions: Default::default(),
        final_boundary: None, final_generation: None, final_boundary_started: None,
            last_decision_key: None, pending_decisions: BTreeMap::new(),
            original_receipts: BTreeMap::new(), clean_restore: CleanRestore::None, replaying: false, proposals: 0, skipped_no_decision: 0,
            skipped_no_events: 0, receipts: 0, receipt_dispositions: BTreeMap::new(), cut_ordinal: 0,
            typed_ordinal: 0, last_cut_published_utc_ns: None, last_cut_handled_wall_ns: None,
            events_applied: 0, gap_events: 0, partial_events: 0, undeclared_events: 0,
            depth_shortfall_events: 0, engine_errors: 0, carrier_from_boundary: 0,
        }, peer)
    }

    #[test]
    fn paper_trace_writer_binds_callbacks_admission_gates_and_receipts() {
        let dir = test_dir("paper-trace");
        let writer = TraceWriter::open(Some(dir.display().to_string()), "run-a".into(), "alpha").unwrap();
        let event = Json::object()
            .set("kind", Json::str("ORDER_INSTALLED"))
            .set("epoch", Json::int(1))
            .set("sequence", Json::int(2))
            .set("time_ns", Json::int(3))
            .set("order_id", Json::str(Digest::of(b"order").hex()))
            .set("report", Json::object());
        writer.record(Json::object()
            .set("kind", Json::str("STRATEGY_EVENT"))
            .set("observed_wall_ns", Json::int(4))
            .set("event", event.clone()));
        writer.record(Json::object()
            .set("kind", Json::str("ADOPTION_GATED"))
            .set("outcome", Json::str("NO_ORDER"))
            .set("input_cursor", Json::int(5))
            .set("adoption_ids", Json::array(vec![Json::str(Digest::of(b"candidate").hex())]))
            .set("suppressed_actions", Json::int(1))
            .set("state_after", Json::str(Digest::of(b"state").hex())));
        writer.record(Json::object()
            .set("kind", Json::str("RECEIPT"))
            .set("strategy", Json::str("wrong"))
            .set("run", Json::str("wrong"))
            .set("decision", Json::str("d1"))
            .set("disposition", myrmeon_core::event::Disposition::Accepted.to_json())
            .set("economic_revision", Json::int(8))
            .set("accepted_cursor", Json::int(1))
            .set("orders", Json::int(1)));
        assert_eq!(writer.finish(), (3, 0));
        let text = std::fs::read_to_string(dir.join(TRACE_FILE)).unwrap();
        let rows: Vec<_> = text.lines().map(|line| Json::parse(line).unwrap()).collect();
        assert_eq!(rows.len(), 3);
        for (row, kind) in rows.iter().zip(["STRATEGY_EVENT", "ADOPTION_GATED", "RECEIPT"]) {
            assert_eq!(row.str_field("schema").unwrap(), "myrmeon-worker-trace/1");
            assert_eq!(row.str_field("kind").unwrap(), kind);
            assert_eq!(row.str_field("strategy").unwrap(), "alpha");
            assert_eq!(row.str_field("run").unwrap(), "run-a");
            assert_eq!(row.int_field("pid").unwrap(), std::process::id() as i64);
        }
        assert_eq!(rows[0].get("event"), Some(&event));
        assert_eq!(rows[1].int_field("suppressed_actions").unwrap(), 1);
        assert_eq!(rows[2].int_field("orders").unwrap(), 1);
        if let Some(python) = std::env::var_os("MYRMEON_TEST_PYTHON") {
            let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/paper_trace_page.py");
            let result = std::process::Command::new(python).args(["-I", "-B", "-X", "utf8"])
                .arg(script).arg(dir.join(TRACE_FILE)).output().unwrap();
            assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        } else {
            eprintln!("SKIP cross-language trace check requires MYRMEON_TEST_PYTHON");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn round9_ordinary_receipts_do_not_request_full_state_in_negotiated_policy() {
        let dir = test_dir("receipt-watermark");
        let config = test_config(&dir);
        let mut engine = legacy_engine();
        let WorkerEngine::Legacy(legacy) = &mut engine else { unreachable!() };
        legacy.install(&config.manifest).unwrap();
        let (mut runtime, _peer) = runtime_fixture(config, engine);
        runtime.checkpoint_watermark_enabled = true;
        runtime.paper_recovery_policy = "DETERMINISTIC_COMPONENTS";
        let receipt = DecisionReceipt { decision_key: "unit-no-order".into(), disposition: Disposition::Accepted,
            accepted_cursor: 1, economic_revision: 1, order_refs: Vec::new() };
        runtime.handle_receipt(&protocol::receipt_message(&receipt)).unwrap();
        assert_eq!(runtime.state.accepted_cursor, 1);
        assert_eq!(runtime.background.requested_state.load(Ordering::Relaxed), 0);
        runtime.checkpoint_watermark_enabled = false;
        runtime.handle_receipt(&protocol::receipt_message(&receipt)).unwrap();
        assert_eq!(runtime.background.requested_state.load(Ordering::Relaxed), 1);
        let (writes, _, failures, _) = runtime.background.finish();
        assert_eq!((writes, failures), (1, 0));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn watermark_test_metadata(cursor: i64) -> Json {
        recovery::StrategyPrivateState { strategy_instance: "worker".into(), manifest_digest: Some(Digest::ZERO),
            state_schema: "myrmeon-state/1".into(), state_digest: Digest::ZERO, warmup_samples: 0, accepted_cursor: 0,
            raw_state: Vec::new() }.to_metadata_json().set("resume", Json::object()
                .set("scope", Json::str("unit-scope")).set("service_epoch", Json::int(1))
                .set("input_cursor", Json::int(cursor)).set("paper_recovery_policy", Json::str("DETERMINISTIC_COMPONENTS")))
    }

    #[test]
    fn round9_real_writer_coalesces_before_encode_and_acks_after_write() {
        use myrmeon_core::component::FrozenJson;
        use crate::worker_checkpoint::PreparedCheckpoint;
        let dir = test_dir("writer-watermark");
        let path = dir.join("state.json");
        let log = dir.join("worker.log");
        let writer = BackgroundWriter::spawn(log.clone(), path.clone(), 16,
            crate::faults::Context::beside(&log, Some("PAPER"), Some("unit"), Some("unit")));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let skipped = Arc::new(AtomicU64::new(0));
        writer.save_state(PreparedCheckpoint::from_frozen(watermark_test_metadata(1), FrozenJson::new(move || {
            entered_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            Json::object().set("version", Json::int(1))
        })));
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(writer.take_committed_state().is_none());
        assert!(!path.exists());
        let calls = skipped.clone();
        writer.save_state(PreparedCheckpoint::from_frozen(watermark_test_metadata(2), FrozenJson::new(move || {
            calls.fetch_add(1, Ordering::Relaxed);
            Json::object().set("version", Json::int(2))
        })));
        writer.save_state(PreparedCheckpoint::from_frozen(watermark_test_metadata(3), FrozenJson::new(|| {
            Json::object().set("version", Json::int(3))
        })));
        release_tx.send(()).unwrap();
        let start = Instant::now();
        while writer.written_state.load(Ordering::Relaxed) < 2 {
            assert!(start.elapsed() < Duration::from_secs(10), "writer did not complete two writes");
            std::thread::sleep(Duration::from_millis(10));
        }
        let ack = writer.take_committed_state().unwrap();
        assert_eq!(ack.int_field("input_cursor").unwrap(), 3);
        let saved = jsonutil::load(&path).unwrap();
        assert_eq!(saved.get("resume").unwrap().int_field("input_cursor").unwrap(), 3);
        assert_eq!(saved.str_field("checkpoint_digest"), ack.str_field("checkpoint_digest"));
        assert_eq!(skipped.load(Ordering::Relaxed), 0);
        assert_eq!(writer.requested_state.load(Ordering::Relaxed), 3);
        let (writes, _, failures, _) = writer.finish();
        assert_eq!((writes, failures), (2, 0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn round9_real_writer_failed_destination_never_acks() {
        use crate::worker_checkpoint::PreparedCheckpoint;
        let dir = test_dir("writer-failed-watermark");
        let path = dir.join("state.json");
        std::fs::create_dir(&path).unwrap(); // atomic replacement cannot replace a directory
        let log = dir.join("worker.log");
        let writer = BackgroundWriter::spawn(log.clone(), path.clone(), 16,
            crate::faults::Context::beside(&log, Some("PAPER"), Some("unit"), Some("unit")));
        writer.save_state(PreparedCheckpoint::new(watermark_test_metadata(4), Json::object().canonical_bytes()));
        let start = Instant::now();
        while writer.failures[0].load(Ordering::Relaxed) == 0 {
            assert!(start.elapsed() < Duration::from_secs(10), "expected a real destination failure");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(writer.take_committed_state().is_none());
        assert_eq!(writer.written_state.load(Ordering::Relaxed), 0);
        let (writes, _, failures, _) = writer.finish();
        assert_eq!(writes, 0);
        assert!(failures > 0);
        assert!(path.is_dir());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn consolidated_oversized_checkpoint_does_not_replace_readable_file() {
        let dir = test_dir("checkpoint-limit");
        let path = dir.join("checkpoint.json");
        let old = Json::object().set("cursor", Json::int(7));
        save_readable_checkpoint(&path, &old).unwrap();
        let huge = Json::object().set("data", Json::str("x".repeat(myrmeon_core::json::MAX_DOCUMENT_BYTES)));
        assert!(save_readable_checkpoint(&path, &huge).is_err());
        assert_eq!(jsonutil::load(&path).unwrap(), old);
    }

    #[test]
    fn failed_worker_send_keeps_last_checkpoint_at_input_cursor_boundary() {
        use std::io::Read;
        use myrmeon_core::fixed::Price;
        let dir = test_dir("failed-send-checkpoint");
        let config = test_config(&dir);
        let mut engine = legacy_engine();
        let WorkerEngine::Legacy(legacy) = &mut engine else { unreachable!() };
        legacy.install(&config.manifest).unwrap();
        let state_path = config.state_path.clone();
        let (mut runtime, mut peer) = runtime_fixture(config, engine);
        runtime.input_cursor = 127;
        let proven = runtime.private_state_envelope(false);
        proven.save(&state_path).unwrap();
        let proven_bytes = std::fs::read(&state_path).unwrap();

        let mut binding = source_binding("cut", ChannelKind::Quote);
        binding.venue = VenueId::new("sim").unwrap();
        binding.product = Product::Spot;
        binding.required_fields = vec!["best_bid".into()];
        let mut event = market_event(&binding, 1, 1, "cut:1");
        event.payload = myrmeon_core::market::MarketPayload::Quote {
            bid: Some(Price::parse("100").unwrap()), ask: Some(Price::parse("101").unwrap()),
        };
        event.validate().unwrap();
        let mut image = carrier_from_events(&[event], None, 1_000_000).unwrap();
        image.last_price = Some(Price::parse("100").unwrap());
        let frame = protocol::market_cut(&image, None).set("worker_input_cursor", Json::int(128));

        // Encoder tests inject short writes at each byte boundary. Here the real runtime
        // begins with that resulting poisoned sender, without relying on TCP timing to
        // reproduce a partial write. The input cursor will cross its checkpoint cadence.
        runtime.frame_sender.failed = true;
        let error = runtime.process_frame(&frame).unwrap_err().to_string();
        assert!(error.contains("proposal send"), "{error}");
        assert_eq!(runtime.input_cursor, 128);
        assert_eq!(runtime.state.samples, 1, "the decision advanced memory before the send failure");
        assert_eq!(runtime.proposals, 0);
        assert!(runtime.pending_decisions.is_empty());
        assert!(runtime.send_runtime_frame(&protocol::message("SECOND_FRAME"), "second write").is_err());
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut received = Vec::new();
        let _ = peer.read_to_end(&mut received);
        assert!(received.is_empty(), "a poisoned stream must not emit a later frame");

        let (writes, _, failures, _) = runtime.background.finish();
        assert_eq!(failures, 0);
        assert_eq!(writes, 0, "the failed step must not enqueue an advanced private checkpoint");
        assert_eq!(std::fs::read(&state_path).unwrap(), proven_bytes,
            "recovery must retain the last replayable input 127 envelope");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn same_batch_quality_boundary_discards_pending_alias_before_repair_unblocks() {
        use myrmeon_core::event::Level;
        use myrmeon_core::fixed::{Price, Qty};
        use myrmeon_core::market::MarketPayload;
        let rule = |id: &str, alias: &str, field: &str, threshold: &str| Json::object()
            .set("id", Json::str(id)).set("when", Json::object().set("kind", Json::str("COMPARE"))
                .set("left", Json::object().set("kind", Json::str("RAW_FIELD"))
                    .set("alias", Json::str(alias)).set("field", Json::str(field)))
                .set("op", Json::str("GT"))
                .set("right", Json::object().set("kind", Json::str("CONST")).set("value", Json::str(threshold))))
            .set("action", Json::object().set("kind", Json::str("NO_ORDER")));
        for gap in [false, true] {
            let dir = test_dir(if gap { "batch-gap" } else { "batch-shortfall" });
            let mut config = test_config(&dir);
            let mut depth = source_binding("spot-delta", ChannelKind::BookDelta);
            depth.venue = VenueId::new("binance-spot").unwrap();
            depth.product = Product::Spot;
            depth.required_fields = vec!["best_bid_qty".into()];
            depth.required_depth = 2;
            depth.freshness_ns = 60_000_000_000;
            let mut funding = source_binding("perp-funding", ChannelKind::PerpFunding);
            funding.freshness_ns = 60_000_000_000;
            let mut trade = depth.clone();
            trade.alias = "spot-trade".into();
            trade.channel = ChannelKind::Trade;
            trade.required_fields = vec!["last_trade_price".into()];
            trade.required_depth = 0;
            let bindings = vec![depth.clone(), funding.clone(), trade];
            let program = Program::from_json(&Json::object().set("schema", Json::str("myrmeon-strategy-ir/1"))
                .set("rules", Json::array(vec![rule("depth", "spot-delta", "best_bid_qty", "1"),
                    rule("funding", "perp-funding", "funding_rate", "0")]))).unwrap();
            let plan = CalculationPlan::empty();
            let registry = myrmeon_core::strategy::builtins::registry().unwrap();
            let manifest = StrategyManifest::component_plan_manifest("unit-worker", "1.0.0", plan.clone(),
                bindings.clone(), vec![ChannelKind::Trade], Product::Spot, vec!["READ_MARKET".into()], &registry).unwrap();
            let mut engine = ComponentPlanEngine::new(program.clone()).unwrap();
            engine.set_execution_scope(ExecutionScope { venue: depth.venue.clone(), instrument: depth.instrument.clone(),
                product: Product::Spot }).unwrap();
            engine.install_component_plan(&manifest, &plan, &registry, ComponentLimits::default()).unwrap();
            config.venue = depth.venue.as_str().into();
            config.engine_mode = "component-plan".into();
            config.manifest = manifest;
            config.program = program;
            config.component_plan = Some(plan);
            config.source_bindings = bindings;
            config.decision_triggers = vec![ChannelKind::Trade];
            let book = |binding: &SourceBinding, sequence: u64, count: usize, snapshot: bool| {
                let mut event = market_event(binding, sequence, 1, &format!("book:{sequence}"));
                let bids: Vec<_> = (0..count).map(|i| Level { price: Price::parse(if i == 0 { "100" } else { "99" }).unwrap(),
                    qty: Qty::parse("42").unwrap() }).collect();
                let asks: Vec<_> = (0..count).map(|i| Level { price: Price::parse(if i == 0 { "101" } else { "102" }).unwrap(),
                    qty: Qty::parse("1").unwrap() }).collect();
                event.payload = MarketPayload::Book { image: None, is_snapshot: snapshot,
                    bids: bids.clone(), asks: asks.clone(), update_id: Some(sequence) };
                let mut image = carrier_from_events(std::slice::from_ref(&event), None, 1_000_000).unwrap();
                image.bids = bids;
                image.asks = asks;
                event.attach_book_image(&image);
                (event, image)
            };
            // One old value is already in the engine; a second is pending in this batch.
            engine.apply_market_event(&book(&depth, 1, 2, false).0).unwrap();
            let (mut runtime, _peer) = runtime_fixture(config, WorkerEngine::Component(engine));
            let early = book(&depth, 2, 2, false).0;
            let independent = market_event(&funding, 1, 1, "funding:1");
            let mut fault = book(&depth, 3, if gap { 2 } else { 1 }, false).0;
            if gap {
                fault.continuity.status = QualityStatus::Gap;
                fault.continuity.reason = "controlled gap".into();
            }
            let mut sibling = depth.clone();
            sibling.alias = "repair-only-snapshot".into();
            sibling.channel = ChannelKind::BookSnapshot;
            let (repair, image) = book(&sibling, 4, 2, true);
            let mut wrong_schema = repair.clone();
            wrong_schema.binding.schema_version = "other/1".into();
            runtime.step_inner(&image, vec![early, independent, fault, wrong_schema, repair],
                AccountView::default(), true, None, None).unwrap();
            assert_eq!(runtime.undeclared_events, 1, "only the consistent sibling may repair the delta");
            assert_eq!(runtime.quality.alias_states.get("spot-delta"), Some(&DependencyState::Recovered));
            assert_eq!(runtime.events_applied, 1, "only the independent pending source reaches the engine");
            assert_eq!(runtime.engine_errors, 0);
            let input = StrategyInput { trigger: runtime.build_trigger(&image, &[], true).unwrap(),
                logical_time: image.cut_ref.logical_time.clone(), cut: image, features: Default::default(),
                account: AccountView::default(), events: Vec::new() };
            let WorkerEngine::Component(engine) = &runtime.engine else { unreachable!() };
            assert_eq!(engine.evaluate_rule_truths(&input, 4).unwrap(), vec![TruthValue::Unknown, TruthValue::True],
                "same-generation repair cannot revive either the cached or the pending old delta");
            assert_eq!(engine.updates(), 2, "warm-up delta and independent funding; no re-fed pre-boundary event");
            let _ = runtime.background.finish();
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn worker_input_failure_is_retained_after_drain_and_cleanup() {
        use std::io::Write;
        use std::net::{Shutdown, TcpListener};
        for (fault, expected) in [
            ("eof", "WORKER_INPUT_EOF"),
            ("timeout", "WORKER_INPUT_TIMEOUT"),
            ("bad_length", "WORKER_INPUT_PROTOCOL"),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let mut peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
            let frame = Json::object().set("seq", Json::int(1));
            write_frame(&mut peer, &frame).unwrap();
            match fault {
                "eof" => peer.shutdown(Shutdown::Write).unwrap(),
                "bad_length" => peer.write_all(&[0; 4]).unwrap(),
                _ => {}
            }
            let queue = Arc::new(MessageQueue::new());
            spawn_message_reader(stream, queue.clone());
            assert_eq!(queue.pop().unwrap().0, frame);
            let end = Instant::now() + Duration::from_secs(4);
            while let Some(tick) = queue.poll(Duration::from_millis(50)) {
                assert!(tick.is_none() && Instant::now() < end);
            }
            assert!(queue.pop().is_none());
            queue.close();
            assert_eq!(queue.exit_cause(false), Some(expected));
            assert_eq!(queue.exit_cause(true), None);
        }
        let reset = myrmeon_platform::ipc::IpcError::Io(std::io::ErrorKind::ConnectionReset.into());
        assert_eq!(read_failure_code(&reset), "WORKER_INPUT_RESET");
        let queue = MessageQueue::new();
        queue.close();
        assert_eq!(queue.exit_cause(false), Some("WORKER_INPUT_ABORTED"));
    }

    #[test]
    fn bounded_input_queue_preserves_every_frame_across_backpressure() {
        let queue = Arc::new(MessageQueue::new());
        for sequence in 0..WORKER_IPC_QUEUE_FRAMES {
            assert!(queue.push(Json::object().set("seq", Json::int(sequence as i64)), 32));
        }
        let full = queue.backlog();
        assert_eq!(full.int_field("queued").unwrap(), WORKER_IPC_QUEUE_FRAMES as i64);
        let producer = {
            let queue = Arc::clone(&queue);
            std::thread::spawn(move || {
                for sequence in WORKER_IPC_QUEUE_FRAMES..5000 {
                    assert!(queue.push(Json::object().set("seq", Json::int(sequence as i64)), 32));
                }
                queue.close();
            })
        };
        for sequence in 0..5000 {
            let (value, _waited) = queue.pop().expect("retained");
            assert_eq!(value.int_field("seq").unwrap(), sequence as i64);
        }
        producer.join().unwrap();
        let backlog = queue.backlog();
        assert_eq!(backlog.int_field("peak").unwrap(), WORKER_IPC_QUEUE_FRAMES as i64);
        assert_eq!(backlog.int_field("peak_wire_bytes").unwrap(), (32 * WORKER_IPC_QUEUE_FRAMES) as i64);
        assert_eq!(backlog.int_field("received_total").unwrap(), 5000);
        assert!(queue.pop().is_none(), "closed + drained queue ends the consumer");
    }

    fn source_binding(alias: &str, channel: ChannelKind) -> SourceBinding {
        SourceBinding {
            alias: alias.into(),
            venue: VenueId::new("binance-usdm").unwrap(),
            product: Product::Perpetual,
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            channel,
            schema_version: "test/1".into(),
            required_fields: vec!["funding_rate".into()],
            required_depth: 0,
            freshness_ns: 0,
            authorized_scope: "data:controlled:read".into(),
        }
    }

    fn market_event(
        binding: &SourceBinding,
        sequence: u64,
        generation: u64,
        occurrence: &str,
    ) -> NormalizedMarketEvent {
        NormalizedMarketEvent {
            binding: binding.clone(),
            kind: binding.channel,
            schema_version: binding.schema_version.clone(),
            native_occurrence_id: occurrence.into(),
            source_sequence: sequence,
            source_generation: generation,
            occurred_at_ns: Some(sequence as i64),
            received_at_ns: sequence as i64,
            available_at_ns: sequence as i64,
            logical_time: LogicalTime::new(TimelineId::new("tl").unwrap(), sequence as i64),
            provenance: "test".into(),
            rules_version: "rules/1".into(),
            continuity: myrmeon_core::market::Continuity::complete(),
            payload: myrmeon_core::market::MarketPayload::PerpFunding {
                rate: Cash::parse("0.0001").unwrap(),
                next_funding_ns: None,
            },
        }
    }

    #[test]
    fn worker_rejects_conflicting_nested_channel_and_schema_before_application() {
        let dir = test_dir("nested-source-identity");
        let binding = source_binding("funding", ChannelKind::PerpFunding);
        let mut config = test_config(&dir);
        config.source_bindings = vec![binding.clone()];
        let (mut runtime, _peer) = runtime_fixture(config, legacy_engine());
        let mut wrong_channel = market_event(&binding, 1, 1, "funding:1");
        wrong_channel.binding.channel = ChannelKind::Trade;
        let mut wrong_schema = market_event(&binding, 2, 1, "funding:2");
        wrong_schema.binding.schema_version = "foreign/1".into();
        let events = vec![wrong_channel, wrong_schema];
        let image = carrier_from_events(&events, None, 1_000_000).unwrap();
        runtime.step_inner(&image, events, AccountView::default(), true, None, None).unwrap();
        assert_eq!(runtime.undeclared_events, 2);
        assert_eq!(runtime.events_applied, 0);
        assert_eq!(runtime.proposals, 0);
        let _ = runtime.background.finish();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cross_generation_occurrence_is_never_counted_twice() {
        let binding = source_binding("perp-funding", ChannelKind::PerpFunding);
        let mut dedup = OccurrenceDedup::new(64);
        assert!(dedup.accept(&market_event(&binding, 1, 1, "funding:1")));
        // Same generation, same occurrence re-delivered: duplicate.
        assert!(!dedup.accept(&market_event(&binding, 1, 1, "funding:1")));
        // New generation but the same underlying occurrence (reconnect replay): the same
        // occurrence must not update a component twice.
        assert!(!dedup.accept(&market_event(&binding, 2, 2, "funding:1")));
        // A genuinely new occurrence under the new generation is a new fact.
        assert!(dedup.accept(&market_event(&binding, 2, 2, "funding:2")));
        // Generation regression never re-applies an older fact.
        assert!(!dedup.accept(&market_event(&binding, 3, 1, "funding:3")));
        let report = dedup.to_json();
        assert!(report.int_field("duplicate_events").unwrap() >= 2);
        assert!(report.int_field("stale_generation_events").unwrap() >= 1);
        let saved = dedup.checkpoint();
        let mut next = OccurrenceDedup::new(64);
        next.restore(&saved).unwrap();
        assert_eq!(next.checkpoint(), saved);
        assert!(!next.accept(&market_event(&binding, 3, 3, "funding:1")));
        assert_eq!(next.duplicates, dedup.duplicates + 1);
        assert!(OccurrenceDedup::new(64).restore(&saved.clone().set("duplicate_events", Json::int(-1))).is_err());
        let pair = saved.get("recent").unwrap().as_array().unwrap()[0].clone();
        assert!(OccurrenceDedup::new(64).restore(&saved.set("recent", Json::array(vec![pair.clone(), pair]))).is_err());
    }

    #[test]
    fn book_snapshot_repair_survives_a_generation_bump() {
        let binding = source_binding("perp-book-snapshot", ChannelKind::BookSnapshot);
        let mut dedup = OccurrenceDedup::new(64);
        let mut snapshot = market_event(&binding, 1, 1, "snapshot:1");
        snapshot.payload = myrmeon_core::market::MarketPayload::Book {
            image: None,
            is_snapshot: true,
            bids: Vec::new(),
            asks: Vec::new(),
            update_id: Some(1),
        };
        assert!(dedup.accept(&snapshot));
        // A controlled re-snapshot after a reconnect is a book repair, not a double count
        // of a financial occurrence.
        let mut repair = snapshot.clone();
        repair.source_generation = 2;
        repair.source_sequence = 2;
        assert!(!dedup.accept(&repair));
    }

    #[test]
    fn snapshot_repair_uses_strategy_declared_depth_not_feed_request_depth() {
        use myrmeon_core::event::Level;
        use myrmeon_core::fixed::{Price, Qty};
        use myrmeon_core::market::{Continuity, MarketPayload, QualityStatus};
        // The recorded/feed binding can request a deeper capability than the strategy
        // actually declared (Reader publish_depth=5 vs strategy required_depth=2). A real
        // 2-level repair snapshot satisfies the strategy contract and must clear NOT_READY;
        // using the feed event's requested depth would block the Worker forever.
        let strategy_delta = {
            let mut binding = source_binding("spot-book", ChannelKind::BookDelta);
            binding.venue = VenueId::new("binance-spot").unwrap();
            binding.product = Product::Spot;
            binding.required_fields = vec!["bids".into(), "asks".into()];
            binding.required_depth = 2;
            binding
        };
        let mut strategy_snapshot = strategy_delta.clone();
        strategy_snapshot.alias = "spot-book-snapshot".into();
        strategy_snapshot.channel = ChannelKind::BookSnapshot;
        strategy_snapshot.required_depth = 2;
        let feed_delta = {
            let mut binding = strategy_delta.clone();
            // Reader capability request, not the strategy contract.
            binding.required_depth = 5;
            binding
        };
        let mut feed_snapshot = feed_delta.clone();
        feed_snapshot.alias = "spot-book-snapshot".into();
        feed_snapshot.channel = ChannelKind::BookSnapshot;
        let bindings = vec![strategy_delta.clone(), strategy_snapshot.clone()];
        let program = test_program();
        let mut quality = WorkerQuality::classify(
            &bindings,
            None,
            &program,
            &[ChannelKind::BookDelta],
            ("binance-spot".into(), Product::Spot, "BTCUSDT".into()),
        );
        let mut gap = market_event(&feed_delta, 1, 1, "gap:1");
        gap.continuity = Continuity {
            status: QualityStatus::Gap,
            reason: "bridge gap".into(),
        };
        gap.payload = MarketPayload::Book {
            image: None,
            is_snapshot: false,
            bids: Vec::new(),
            asks: Vec::new(),
            update_id: Some(10),
        };
        gap.available_at_ns = 10;
        gap.received_at_ns = 10;
        gap.logical_time = LogicalTime::new(TimelineId::new("tl").unwrap(), 10);
        quality.observe_quality_fact("GAP", &gap);
        assert!(quality.alias_states.get("spot-book").is_some_and(|state| state.blocks()));
        let level = |raw| Level { price: Price::from_raw(raw), qty: Qty::from_raw(2) };
        let mut repair = market_event(&feed_snapshot, 2, 1, "snapshot:2");
        repair.payload = MarketPayload::Book {
            image: None,
            is_snapshot: true,
            bids: vec![level(100_000_000_00), level(99_990_000_00)],
            asks: vec![level(100_010_000_00), level(100_020_000_00)],
            update_id: Some(20),
        };
        repair.available_at_ns = 20;
        repair.received_at_ns = 20;
        repair.logical_time = LogicalTime::new(TimelineId::new("tl").unwrap(), 20);
        quality.observe_complete_event(&repair);
        assert_eq!(
            quality.alias_states.get("spot-book").copied(),
            Some(DependencyState::Recovered),
            "repair must use the strategy's declared depth, not feed publish_depth"
        );
        assert_eq!(quality.repair_events, 1);
    }

    #[test]
    fn restore_outcomes_are_classified_and_fail_closed() {
        let dir = test_dir("restore");
        let manifest_digest = test_config(&dir).manifest.digest();
        // Missing private state + require_restore => UNRECOVERABLE (fail-closed).
        let mut config = test_config(&dir);
        config.require_restore = true;
        let mut engine = legacy_engine();
        let outcome =
            restore_worker_state(&mut engine, &config, manifest_digest, 5).unwrap();
        assert_eq!(outcome.kind, RestoreKind::Unrecoverable);
        assert_eq!(outcome.reason, "MISSING_STRATEGY_PRIVATE_STATE");
        assert!(outcome.required_approval_ref.is_some());

        // Missing private state cannot erase a previously accepted scoped decision.
        config.require_restore = false;
        let mut engine = legacy_engine();
        let outcome =
            restore_worker_state(&mut engine, &config, manifest_digest, 5).unwrap();
        assert_eq!(outcome.kind, RestoreKind::Unrecoverable);
        let outcome = restore_worker_state(&mut engine, &config, manifest_digest, 0).unwrap();
        assert_eq!(outcome.reason, "FIRST_START_NO_PRIVATE_STATE");
        assert_eq!(outcome.state.samples, 0);

        // Corrupt private state without an approved reinitialization => UNRECOVERABLE.
        std::fs::write(&config.state_path, b"{not valid state}").unwrap();
        let mut engine = legacy_engine();
        let outcome =
            restore_worker_state(&mut engine, &config, manifest_digest, 5).unwrap();
        assert_eq!(outcome.kind, RestoreKind::Unrecoverable);
        assert!(outcome.reason.contains("UNREADABLE"), "{}", outcome.reason);

        // Corrupt private state with an approved reinitialization => explicit reinit with
        // the approval reference retained in the report.
        config.reinitialize_approval = Some("approval-ref-7".into());
        let mut engine = legacy_engine();
        let outcome =
            restore_worker_state(&mut engine, &config, manifest_digest, 5).unwrap();
        assert_eq!(outcome.kind, RestoreKind::ApprovedReinitialization);
        assert_eq!(outcome.approval_ref.as_deref(), Some("approval-ref-7"));
        assert_eq!(outcome.cursor, 5, "approved reinit targets the Core cursor");

        // A durable envelope restores exactly at its persisted accepted cursor.
        let raw_state = WorkerState {
            schema: "myrmeon-state/1".into(),
            accepted_cursor: 9,
            samples: 4,
            ..WorkerState::default()
        }
        .to_bytes();
        let envelope = recovery::StrategyPrivateState {
            strategy_instance: "unit-worker".into(),
            manifest_digest: Some(manifest_digest),
            state_schema: "myrmeon-state/1".into(),
            state_digest: Digest::of(&raw_state),
            warmup_samples: 4,
            accepted_cursor: 9,
            raw_state,
        }
        .to_envelope_json()
        .canonical_bytes();
        std::fs::write(&config.state_path, &envelope).unwrap();
        config.reinitialize_approval = None;
        let mut engine = legacy_engine();
        let outcome =
            restore_worker_state(&mut engine, &config, manifest_digest, 9).unwrap();
        assert_eq!(outcome.kind, RestoreKind::EquivalentRestore);
        assert_eq!(outcome.cursor, 9);
        assert_eq!(outcome.state.accepted_cursor, 9);
        assert_eq!(outcome.state.samples, 4, "warm-up is preserved");
        assert_eq!(
            restore_json(&outcome).str_field("outcome").unwrap(),
            "EQUIVALENT_RESTORE"
        );

        // A cursor that does not correspond to the Core accepted decision cursor is not
        // silently accepted: UNRECOVERABLE unless an explicit approval exists.
        let mut engine = legacy_engine();
        let outcome =
            restore_worker_state(&mut engine, &config, manifest_digest, 7).unwrap();
        assert_eq!(outcome.kind, RestoreKind::Unrecoverable);
        assert!(outcome.reason.contains("CURSOR"), "{}", outcome.reason);

        // A legacy raw worker snapshot is inspectable but its manifest identity is unproven,
        // so it is not an EQUIVALENT_RESTORE without approval.
        std::fs::write(
            &config.state_path,
            WorkerState {
                schema: "myrmeon-state/1".into(),
                accepted_cursor: 9,
                ..WorkerState::default()
            }
            .to_bytes(),
        )
        .unwrap();
        let mut engine = legacy_engine();
        let outcome =
            restore_worker_state(&mut engine, &config, manifest_digest, 9).unwrap();
        assert_eq!(outcome.kind, RestoreKind::Unrecoverable);
        assert!(
            outcome.reason.contains("MANIFEST"),
            "legacy snapshot without manifest identity: {}",
            outcome.reason
        );
    }

    #[test]
    fn declared_channel_or_depth_not_provided_is_rejected_explicitly() {
        let funding = source_binding("perp-funding", ChannelKind::PerpFunding);
        let capability = protocol::MarketCapability {
            feed: "binance-usdm-perp:fixture".into(),
            capability: myrmeon_core::market::AdapterCapability {
                venue: VenueId::new("binance-usdm").unwrap(),
                product: Product::Perpetual,
                channels: vec![ChannelKind::BookSnapshot, ChannelKind::Trade],
                max_depth: 2,
                supports_history: true,
                schema_version: "test/1".into(),
            },
            bindings: vec![funding.clone()],
            qualification: Json::object(),
        };
        let error = validate_bindings(&[funding.clone()], &[capability.clone()]).unwrap_err();
        assert!(
            error.to_string().contains("CHANNEL_NOT_PROVIDED"),
            "unsupported channel reports a named reason: {error}"
        );
        // A declared depth deeper than the provided feed is explicitly unsupported.
        let mut deep = funding.clone();
        deep.channel = ChannelKind::BookSnapshot;
        deep.required_depth = 10;
        deep.required_fields = vec!["bids".into(), "asks".into()];
        let mut book_capability = capability.clone();
        book_capability.capability.channels = vec![ChannelKind::BookSnapshot];
        let error = validate_bindings(&[deep], &[book_capability]).unwrap_err();
        assert!(
            error.to_string().contains("DECLARED_DEPTH_NOT_PROVIDED"),
            "unsupported declared depth reports a named reason: {error}"
        );
        // Delivery is accepted when the announced feed provides the declared channel.
        assert!(validate_bindings(&[funding.clone()], &[{
            let mut cap = capability.clone();
            cap.capability.channels = vec![ChannelKind::PerpFunding];
            cap
        }])
        .is_ok());
    }

    #[test]
    fn sparse_one_sided_delta_uses_only_its_authoritative_pinned_ladder() {
        use myrmeon_core::strategy::builtins::field_value_with_depth;
        let binding = source_binding("book", ChannelKind::BookDelta);
        let mut event = market_event(&binding, 34, 2, "update:34");
        let level = |price: &str, qty: &str| myrmeon_core::event::Level {
            price: myrmeon_core::fixed::Price::parse(price).unwrap(),
            qty: myrmeon_core::fixed::Qty::parse(qty).unwrap(),
        };
        event.payload = myrmeon_core::market::MarketPayload::Book {
            image: None, is_snapshot: false, bids: vec![level("95", "9")],
            asks: vec![], update_id: Some(34),
        };
        let wire = event.to_json();
        let digest = event.digest();
        let mut cut = carrier_from_events(std::slice::from_ref(&event), None, 50).unwrap();
        cut.bids = vec![level("100", "5"), level("95", "9")];
        cut.asks = vec![level("101", "5")];
        assert_eq!(field_value_with_depth(&event, "best_bid", 1), None);
        assert!(event.attach_book_image(&cut));
        assert_eq!(authoritative_depth(&event), Some(1));
        assert_eq!(field_value_with_depth(&event, "spread", 1), Some(100_000_000));
        assert_eq!(field_value_with_depth(&event, "bid_depth", 2), Some(1_400_000_000));
        assert_eq!(field_value_with_depth(&event, "ask_depth", 2), None);
        assert_eq!(event.to_json(), wire);
        assert_eq!(event.digest(), digest);
        let mut future = cut.clone();
        future.cut_ref.available_at_ns += 1;
        assert!(!event.attach_book_image(&future));
        assert_eq!(authoritative_depth(&event), Some(0));
        cut.cut_ref.source_identity = "update:35".into();
        assert!(!event.attach_book_image(&cut));
        assert_eq!(authoritative_depth(&event), Some(0));
    }

    #[test]
    fn typed_carrier_is_an_exact_boundary_not_a_fabricated_cut() {
        let binding = source_binding("perp-funding", ChannelKind::PerpFunding);
        let event = market_event(&binding, 7, 3, "funding:7");
        let carrier = carrier_from_events(&[event.clone()], None, 5_000_000_000).unwrap();
        assert!(carrier.bids.is_empty() && carrier.asks.is_empty());
        assert_eq!(carrier.last_price, None);
        assert_eq!(carrier.venue.as_str(), "binance-usdm");
        assert_eq!(carrier.cut_ref.source_generation, 3);
        assert_eq!(carrier.cut_ref.apply_sequence, 7);
        assert_eq!(carrier.cut_ref.source_identity, "funding:7");
        // With a relayed exact boundary the carrier references the real pinned cut.
        let boundary = ExactCutRef {
            scope: ScopeId::new("binance-usdm-BTCUSDT").unwrap(),
            source_generation: 3,
            apply_sequence: 6,
            source_identity: "perp-book:6".into(),
            schedule_digest: Digest::of(b"schedule"),
            rules_version: "rules/1".into(),
            occurred_at_ns: Some(6),
            received_at_ns: 6,
            available_at_ns: 6,
            logical_time: LogicalTime::new(TimelineId::new("tl").unwrap(), 6),
            original_deadline_ns: 6,
        };
        let mut foreign = boundary.clone();
        foreign.scope = ScopeId::new("binance-usdm-ETHUSDT").unwrap();
        assert!(
            carrier_from_events(std::slice::from_ref(&event), Some(&foreign), 5_000_000_000)
                .is_err()
        );
        let mut stale = boundary.clone();
        stale.source_generation -= 1;
        assert!(
            carrier_from_events(std::slice::from_ref(&event), Some(&stale), 5_000_000_000).is_err()
        );
        let carrier = carrier_from_events(&[event], Some(&boundary), 5_000_000_000).unwrap();
        assert_eq!(carrier.cut_ref.source_identity, "perp-book:6");
        assert_eq!(carrier.cut_ref.apply_sequence, 6);
    }

    // ---------------------------------------------------------------------------------
    // R9 task 02: separate checkpoint stage counters, ordinary receipts stay cheap,
    // bounded same-generation ACK retry and generation-bound verification control.
    // ---------------------------------------------------------------------------------

    fn negotiated_runtime(name: &str) -> (WorkerRuntime, TcpStream, PathBuf) {
        let dir = test_dir(name);
        let config = test_config(&dir);
        let mut engine = legacy_engine();
        let WorkerEngine::Legacy(legacy) = &mut engine else { unreachable!() };
        legacy.install(&config.manifest).unwrap();
        let (mut runtime, peer) = runtime_fixture(config, engine);
        runtime.checkpoint_watermark_enabled = true;
        runtime.paper_recovery_policy = "DETERMINISTIC_COMPONENTS";
        (runtime, peer, dir)
    }

    fn catch_up_request() -> Json {
        protocol::message("MANAGED_WORKER_CATCH_UP")
            .set("input_head", Json::int(0))
            .set("accepted_cursor", Json::int(0))
    }

    #[test]
    fn paused_paper_requires_an_idle_clean_installation() {
        let mut config = test_config(Path::new("."));
        let policy = "DETERMINISTIC_COMPONENTS";
        let saved = Json::object().set("paper_recovery_policy", Json::str(policy))
            .set("pending_decisions", Json::object());
        let recovery = Json::object().set("clean_cross_service_restore", Json::Bool(true))
            .set("same_epoch", Json::Bool(false)).set("replay_frames", Json::int(0))
            .set("original_receipts", Json::array(vec![]));
        let installed = Json::object().set("managed_recovery_required", Json::Bool(true))
            .set("clean_restore_only", Json::Bool(true)).set("worker_recovery", recovery.clone());
        assert!(matches!(clean_restore_kind(&installed, &config, policy, Some(&saved)), Ok(CleanRestore::Inspection)));
        let installed = installed.set("paused_paper_resume", Json::Bool(true));
        let check = |welcome: &Json, saved: &Json| clean_restore_kind(welcome, &config, policy, Some(saved));
        assert!(matches!(check(&installed, &saved), Ok(CleanRestore::PausedPaper)));
        for key in ["managed_recovery_required", "clean_restore_only"] {
            assert!(check(&installed.clone().set(key, Json::Bool(false)), &saved).is_err());
        }
        for invalid in [recovery.clone().set("replay_frames", Json::int(1)),
            recovery.set("original_receipts", Json::array(vec![Json::object()]))] {
            assert!(check(&installed.clone().set("worker_recovery", invalid), &saved).is_err());
        }
        assert!(check(&installed, &saved.clone().set("pending_decisions",
            Json::object().set("decision", Json::str(Digest::ZERO.hex())))).is_err());
        assert!(clean_restore_kind(&installed, &config, "CANDLE_CPU_ASYNC_ADOPTION", Some(&saved)).is_err());
        config.mode = Mode::Live;
        assert!(clean_restore_kind(&installed, &config, policy, Some(&saved)).is_err());
    }

    #[test]
    fn paused_paper_refresh_binds_exact_account_without_advancing_the_worker() {
        use crate::worker_checkpoint::verify_committed_file;
        let (mut runtime, mut peer, dir) = negotiated_runtime("paused-paper");
        runtime.replaying = true;
        runtime.input_cursor = 17;
        runtime.state.accepted_cursor = 4;
        runtime.last_decision_key = Some("decision-4".into());
        runtime.checkpoint_owner_session = 42;
        runtime.checkpoint_program_digest = Some(runtime.config.program.digest());
        let queue = Arc::new(MessageQueue::new());
        runtime.catch_up_queue = Some(queue.clone());
        let account = Json::object().set("cash_free", Json::str("7.05")).set("base_free", Json::str("2"))
            .set("position", Json::str("2")).set("projected_position", Json::str("2")).set("economic_revision", Json::int(33));
        let barrier = catch_up_request().set("input_head", Json::int(17)).set("accepted_cursor", Json::int(4))
            .set("require_verified_checkpoint", Json::Bool(true));
        let request = barrier.clone().set("paused_account", account.clone());
        assert!(runtime.process_frame(&request).is_err());
        runtime.clean_restore = CleanRestore::Inspection;
        assert!(runtime.process_frame(&catch_up_request().set("input_head", Json::int(17)).set("accepted_cursor", Json::int(4))).is_err());
        runtime.clean_restore = CleanRestore::PausedPaper;
        assert!(runtime.process_frame(&barrier).is_err());
        assert!(runtime.process_frame(&request.clone().set("require_verified_checkpoint", Json::Bool(false))).is_err());
        assert!(runtime.process_frame(&request.clone().set("worker_input_cursor", Json::int(18))).is_err());
        assert!(runtime.process_frame(&protocol::message(protocol::MARKET_CUT).set("worker_input_cursor", Json::int(18))).is_err());
        for (key, value) in [("cash_free", Json::str("7.050")), ("base_free", Json::int(2)),
            ("position", Json::Null), ("projected_position", Json::str("0")),
            ("economic_revision", Json::int(-1)), ("economic_revision", Json::str("33")), ("extra", Json::Null)] {
            assert!(runtime.process_frame(&barrier.clone().set("paused_account", account.clone().set(key, value))).is_err());
        }
        assert_eq!(runtime.last_account.economic_revision, 0);
        assert_eq!(runtime.background.requested_state.load(Ordering::Relaxed), 0);
        let path = runtime.config.state_path.clone();
        let digest = Digest::of(&runtime.engine.snapshot(&runtime.state));
        let service = std::thread::spawn(move || {
            peer.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
            let proof = read_frame(&mut peer).unwrap();
            assert_eq!(proof.str_field("state_digest").unwrap(), digest.hex());
            let commit = read_frame(&mut peer).unwrap();
            let expected = commit.clone().set("catch_up_state_digest", Json::str(digest.hex()))
                .set("catch_up_anchor", Json::str("decision-4")).set("paused_account", account.clone());
            verify_committed_file(&path, &expected).unwrap();
            assert!(verify_committed_file(&path, &expected.set("paused_account",
                account.set("economic_revision", Json::int(32)))).is_err());
            assert!(queue.push(crate::service::checkpoint_reply_verified(&commit), 50));
        });
        runtime.process_frame(&request).unwrap();
        service.join().unwrap();
        assert!(!runtime.replaying);
        assert_eq!((runtime.input_cursor, runtime.state.accepted_cursor, runtime.checkpoint_verified_generation), (17, 4, 1));
        assert_eq!((runtime.proposals, runtime.receipts, runtime.events_applied, runtime.skipped_no_decision, runtime.skipped_no_events), (0, 0, 0, 0, 0));
        assert_eq!(runtime.last_account.economic_revision, 33);
        assert!(runtime.process_frame(&request).is_err());
        assert_eq!(runtime.background.finish().0, 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn catch_up_checkpoint_requires_negotiation_and_preserves_legacy_path() {
        let (mut runtime, _peer, dir) = negotiated_runtime("catch-up-negotiation");
        runtime.replaying = true;
        for flag in [Json::Bool(true), Json::Null, Json::str("true")] {
            assert!(runtime.process_frame(&catch_up_request().set("require_verified_checkpoint", flag)).is_err());
            assert!(runtime.replaying);
            assert_eq!(runtime.background.requested_state.load(Ordering::Relaxed), 0);
        }
        runtime.process_frame(&catch_up_request()).unwrap();
        assert!(!runtime.replaying);
        assert_eq!(runtime.background.finish().0, 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn catch_up_checkpoint_preserves_fifo_until_exact_readback() {
        let (mut runtime, mut peer, dir) = negotiated_runtime("catch-up-verified");
        runtime.replaying = true;
        runtime.checkpoint_owner_session = 42;
        runtime.checkpoint_program_digest = Some(runtime.config.program.digest());
        let queue = Arc::new(MessageQueue::new());
        runtime.catch_up_queue = Some(queue.clone());
        for cursor in 1..=2 {
            assert!(queue.push(protocol::message(protocol::MARKET_CUT)
                .set("worker_input_cursor", Json::int(cursor)), 100));
        }
        let path = runtime.config.state_path.clone();
        let controls = queue.clone();
        let service = std::thread::spawn(move || {
            peer.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
            let proof = read_frame(&mut peer).unwrap();
            assert_eq!(proof.str_field("type"), Ok("MANAGED_WORKER_CAUGHT_UP"));
            let commit = read_frame(&mut peer).unwrap();
            let facts = crate::worker_checkpoint::verify_committed_file(&path, &commit).unwrap();
            assert_eq!(facts.get("state_digest"), proof.get("state_digest"));
            let reply = crate::service::checkpoint_reply_verified(&commit);
            assert!(controls.push(protocol::message("WORKER_CHECKPOINT_REJECTED")
                .set("reason", Json::str("CHECKPOINT_VERIFICATION_PENDING")), 50));
            for key in ["scope", "manifest_digest", "service_epoch", "checkpoint_generation"] {
                assert!(controls.push(reply.clone().set("type", Json::str("WORKER_CHECKPOINT_REJECTED"))
                    .set("reason", Json::str("CHECKPOINT_FILE_UNVERIFIED")).set(key, Json::Null), 50));
            }
            let fields = ["schema", "verified_by", "scope", "strategy", "manifest_digest", "program_digest",
                "service_epoch", "owner_session", "auth_generation", "checkpoint_generation",
                "input_cursor", "accepted_cursor", "payload_seal", "file_name", "file_size", "file_digest",
                "receipt_digest", "pending_digest", "clean_close"];
            for key in fields {
                assert!(controls.push(reply.clone().set(key, Json::Null), 50));
            }
            assert!(controls.push(reply, 50));
            fields.len()
        });
        runtime.process_frame(&catch_up_request().set("require_verified_checkpoint", Json::Bool(true))).unwrap();
        assert_eq!(runtime.background.metrics_json().int_field("ack_rejected"), Ok(service.join().unwrap() as i64));
        assert!(!runtime.replaying);
        assert_eq!((runtime.input_cursor, runtime.proposals, runtime.checkpoint_verified_generation), (0, 0, 1));
        assert!(runtime.checkpoint_pending_ack.is_none());
        assert_eq!(queue.backlog().int_field("queued_wire_bytes"), Ok(200));
        for cursor in 1..=2 {
            assert_eq!(queue.pop().unwrap().0.int_field("worker_input_cursor"), Ok(cursor));
        }
        assert_eq!(runtime.background.finish().0, 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn catch_up_checkpoint_fails_closed_on_rejection_disconnect_and_timeout() {
        let (mut runtime, mut peer, dir) = negotiated_runtime("catch-up-failure");
        runtime.replaying = true;
        runtime.checkpoint_owner_session = 42;
        let queue = Arc::new(MessageQueue::new());
        runtime.catch_up_queue = Some(queue.clone());
        let controls = queue.clone();
        let service = std::thread::spawn(move || {
            peer.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
            assert_eq!(read_frame(&mut peer).unwrap().str_field("type"), Ok("MANAGED_WORKER_CAUGHT_UP"));
            let commit = read_frame(&mut peer).unwrap();
            assert!(controls.push(commit.set("type", Json::str("WORKER_CHECKPOINT_REJECTED"))
                .set("reason", Json::str("CHECKPOINT_FILE_UNVERIFIED")), 50));
        });
        let request = catch_up_request().set("require_verified_checkpoint", Json::Bool(true));
        assert!(runtime.process_frame(&request).unwrap_err().to_string().contains("rejected"));
        service.join().unwrap();
        assert!(runtime.wait_for_catch_up_checkpoint(&queue, Instant::now()).unwrap_err().to_string().contains("timed out"));
        queue.close();
        assert!(runtime.wait_for_catch_up_checkpoint(&queue, Instant::now() + Duration::from_secs(1))
            .unwrap_err().to_string().contains("disconnected"));
        assert!(runtime.replaying);
        assert_eq!(runtime.checkpoint_verified_generation, 0);
        assert_eq!(runtime.background.finish().0, 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn managed_adoption_protocol_preserves_original_suffix_identity() {
        use ManagedAdoptionProtocol::{Legacy, OrderedV2, OrderedV3};
        let offer = |version| Json::object().set("model_adoption_protocol", Json::str(version));
        let current = offer("ORDERED_AD_V3");
        let previous = offer("ORDERED_AD_V2");
        let legacy = Json::object();
        assert_eq!(negotiated_adoption_protocol(&current, None).unwrap(), OrderedV3);
        assert_eq!(negotiated_adoption_protocol(&previous, None).unwrap(), OrderedV2);
        assert_eq!(negotiated_adoption_protocol(&current, Some(&previous)).unwrap(), OrderedV2);
        assert_eq!(negotiated_adoption_protocol(&current, Some(&legacy)).unwrap(), Legacy);
        assert!(negotiated_adoption_protocol(&previous, Some(&current)).is_err());
        assert!(negotiated_adoption_protocol(&current, Some(&offer("unsupported"))).is_err());
        let clean = current.set("worker_recovery", Json::object()
            .set("clean_cross_service_restore", Json::Bool(true)).set("replay_frames", Json::int(0)));
        assert_eq!(negotiated_adoption_protocol(&clean, Some(&legacy)).unwrap(), OrderedV3);
    }

    #[test]
    fn pending_release_refusal_consumes_one_numbered_private_proposal() {
        let (mut rt, _peer, _dir) = negotiated_runtime("ordered-refusal");
        let key = "pending".to_owned();
        let payload = Digest::of(b"original");
        let receipt = DecisionReceipt {
            decision_key: key.clone(),
            disposition: Disposition::Rejected { code: receipts::UNSENT_COMMIT_PENDING.into() },
            accepted_cursor: 30,
            economic_revision: 25,
            order_refs: Vec::new(),
        };
        let frame = |cursor| protocol::receipt_message(&receipt).set("worker_input_cursor", Json::int(cursor));
        rt.state.accepted_cursor = 28;
        rt.input_cursor = 7;
        rt.replaying = true;
        rt.pending_decisions.insert(key.clone(), payload);
        assert!(rt.process_frame(&frame(8)).is_err());
        assert_eq!(rt.input_cursor, 7);
        rt.original_receipts.insert(key.clone(), (Digest::of(b"other"), receipt.clone()));
        assert!(rt.process_frame(&frame(8)).is_err());
        assert_eq!(rt.input_cursor, 7);
        assert_eq!(rt.pending_decisions.get(&key), Some(&payload));
        rt.original_receipts.insert(key.clone(), (payload, receipt.clone()));
        assert!(rt.handle_receipt(&protocol::receipt_message(&receipt)).is_err());
        assert!(rt.process_frame(&frame(9)).is_err());
        assert_eq!(rt.receipts, 0);
        rt.process_frame(&frame(8)).unwrap();
        assert!(rt.pending_decisions.is_empty() && rt.original_receipts.is_empty());
        assert!(rt.process_frame(&frame(8)).is_err());
        assert!(rt.process_frame(&frame(9)).is_err());
        rt.replaying = false;
        assert!(rt.process_frame(&frame(9)).is_err());
        assert_eq!((rt.input_cursor, rt.state.accepted_cursor, rt.receipts), (8, 28, 1));
        rt.pending_decisions.insert(key.clone(), payload);
        rt.config.mode = Mode::Live;
        assert!(rt.process_frame(&frame(9)).is_err());
        assert_eq!(rt.input_cursor, 8);
        rt.config.mode = Mode::Paper;
        rt.process_frame(&frame(9)).unwrap();
        assert_eq!((rt.input_cursor, rt.state.accepted_cursor, rt.receipts), (9, 28, 2));
        assert!(rt.pending_decisions.is_empty());
        let (_, _, failures, _) = rt.background.finish();
        assert_eq!(failures, 0);
    }

    #[test]
    fn task02_ordinary_receipt_and_no_order_do_not_request_full_state_save() {
        let (mut runtime, _peer, dir) = negotiated_runtime("task02-receipt-no-save");
        let no_order = DecisionReceipt {
            decision_key: "unit-no-order".into(), disposition: Disposition::NoOrder,
            accepted_cursor: 1, economic_revision: 1, order_refs: Vec::new(),
        };
        runtime.handle_receipt(&protocol::receipt_message(&no_order)).unwrap();
        let accepted = DecisionReceipt {
            decision_key: "unit-accepted".into(), disposition: Disposition::Accepted,
            accepted_cursor: 2, economic_revision: 2, order_refs: Vec::new(),
        };
        runtime.handle_receipt(&protocol::receipt_message(&accepted)).unwrap();
        assert_eq!(runtime.background.requested_state.load(Ordering::Relaxed), 0,
            "ordinary NO_ORDER/receipts must not request a full state save under the negotiated policy");
        let metrics = runtime.background.metrics_json();
        assert_eq!(metrics.int_field("dirty").unwrap(), 0);
        assert_eq!(metrics.int_field("freeze").unwrap(), 0);
        assert_eq!(runtime.receipts, 2);
        let (writes, _, failures, _) = runtime.background.finish();
        assert_eq!((writes, failures), (0, 0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn task02_freeze_counter_is_separate_from_dirty_and_encoded() {
        let (runtime, _peer, dir) = negotiated_runtime("task02-freeze-counter");
        drop(runtime.private_state_envelope(false));
        drop(runtime.private_state_envelope(false));
        let metrics = runtime.background.metrics_json();
        assert_eq!(metrics.int_field("freeze").unwrap(), 2);
        assert_eq!(metrics.int_field("dirty").unwrap(), 0);
        assert_eq!(metrics.int_field("encoded").unwrap(), 0);
        assert_eq!(metrics.int_field("file_committed").unwrap(), 0);
        let report = runtime.report();
        let checkpoint = report.get("checkpoint").expect("report must expose checkpoint counters");
        for key in ["dirty", "freeze", "selected", "encoded", "file_committed",
            "ack_sent", "ack_verified", "ack_rejected", "ack_retried"] {
            assert!(checkpoint.get(key).is_some(), "missing checkpoint counter {key}");
        }
        let (writes, _, failures, _) = runtime.background.finish();
        assert_eq!((writes, failures), (0, 0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn task02_background_writer_separates_selected_encoded_committed_and_ack() {
        use myrmeon_core::component::FrozenJson;
        use crate::worker_checkpoint::PreparedCheckpoint;
        let dir = test_dir("task02-writer-counters");
        let path = dir.join("state.json");
        let log = dir.join("worker.log");
        let writer = BackgroundWriter::spawn(log.clone(), path.clone(), 16,
            crate::faults::Context::beside(&log, Some("PAPER"), Some("unit"), Some("unit")));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        writer.save_state(PreparedCheckpoint::from_frozen(watermark_test_metadata(1), FrozenJson::new(move || {
            entered_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            Json::object().set("version", Json::int(1))
        })));
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(writer.metrics_json().int_field("selected").unwrap(), 1);
        assert_eq!(writer.metrics_json().int_field("encoded").unwrap(), 0);
        writer.save_state(PreparedCheckpoint::from_frozen(watermark_test_metadata(2), FrozenJson::new(|| {
            Json::object().set("version", Json::int(2))
        })));
        writer.save_state(PreparedCheckpoint::from_frozen(watermark_test_metadata(3), FrozenJson::new(|| {
            Json::object().set("version", Json::int(3))
        })));
        release_tx.send(()).unwrap();
        let start = Instant::now();
        while writer.written_state.load(Ordering::Relaxed) < 2 {
            assert!(start.elapsed() < Duration::from_secs(10), "writer did not complete two commits");
            std::thread::sleep(Duration::from_millis(10));
        }
        let metrics = writer.metrics_json();
        assert_eq!(metrics.int_field("dirty").unwrap(), 3);
        assert_eq!(metrics.int_field("selected").unwrap(), 2, "the coalesced middle candidate is never selected");
        assert_eq!(metrics.int_field("encoded").unwrap(), 2);
        assert_eq!(metrics.int_field("file_committed").unwrap(), 2);
        assert_eq!(metrics.int_field("ack_sent").unwrap(), 0);
        let ack = writer.take_committed_state().unwrap();
        writer.note_ack_sent();
        assert_eq!(ack.str_field("schema").unwrap(), crate::worker_checkpoint::COMMITTED_SCHEMA);
        assert_eq!(ack.int_field("checkpoint_generation").unwrap(), 2);
        let counters = ack.get("worker_counters").expect("commit extension carries stage counters");
        for key in ["dirty", "freeze", "selected", "encoded", "file_committed", "ack_sent", "ack_verified"] {
            assert!(counters.get(key).is_some(), "missing stage counter {key}");
        }
        assert_eq!(writer.metrics_json().int_field("ack_sent").unwrap(), 1);
        let (writes, _, failures, _) = writer.finish();
        assert_eq!((writes, failures), (2, 0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn task02_ack_retry_is_single_slot_bounded_and_same_generation() {
        use myrmeon_platform::ipc::read_frame_from;
        let (mut runtime, mut peer, dir) = negotiated_runtime("task02-ack-retry");
        peer.set_read_timeout(Some(Duration::from_millis(150))).unwrap();
        let ack = protocol::message("WORKER_CHECKPOINT_COMMITTED")
            .set("checkpoint_generation", Json::int(3))
            .set("scope", Json::str("unit")).set("service_epoch", Json::int(1));
        runtime.checkpoint_pending_ack = Some(PendingCommitAck {
            ack: ack.clone(), generation: 3, sent_at: Instant::now(), attempts: 0,
        });
        // No retry before the bounded interval: nothing is written to the peer.
        runtime.retry_checkpoint_ack().unwrap();
        assert!(read_frame_from(&mut peer).is_err(), "no frame before the retry interval");
        runtime.checkpoint_pending_ack.as_mut().unwrap().sent_at = Instant::now() - CHECKPOINT_ACK_RETRY_INTERVAL;
        runtime.retry_checkpoint_ack().unwrap();
        let received = read_frame_from(&mut peer).unwrap();
        assert_eq!(received, ack, "the retry resends exactly the latest same-generation ACK");
        for _ in 0..(CHECKPOINT_ACK_MAX_ATTEMPTS + 2) {
            if let Some(pending) = runtime.checkpoint_pending_ack.as_mut() {
                pending.sent_at = Instant::now() - CHECKPOINT_ACK_RETRY_INTERVAL;
            }
            runtime.retry_checkpoint_ack().unwrap();
            let _ = read_frame_from(&mut peer);
        }
        let pending = runtime.checkpoint_pending_ack.as_ref().expect("one slot is retained, not queued");
        assert_eq!(pending.generation, 3);
        assert_eq!(pending.attempts, CHECKPOINT_ACK_MAX_ATTEMPTS);
        assert_eq!(runtime.background.metrics_json().int_field("ack_retried").unwrap(),
            CHECKPOINT_ACK_MAX_ATTEMPTS as i64);
        assert_eq!(pending.ack, ack);
        let (writes, _, failures, _) = runtime.background.finish();
        assert_eq!((writes, failures), (0, 0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn task02_verified_control_is_generation_bound_and_duplicate_tolerant() {
        let (mut runtime, _peer, dir) = negotiated_runtime("task02-verified-control");
        let manifest = runtime.installed_manifest_digest.hex();
        let control = |generation: i64| protocol::message("WORKER_CHECKPOINT_VERIFIED")
            .set("scope", Json::str("unit")).set("service_epoch", Json::int(1))
            .set("manifest_digest", Json::str(manifest.clone()))
            .set("checkpoint_generation", Json::int(generation))
            .set("input_cursor", Json::int(8));
        runtime.checkpoint_pending_ack = Some(PendingCommitAck {
            ack: protocol::message("WORKER_CHECKPOINT_COMMITTED").set("checkpoint_generation", Json::int(5)),
            generation: 5, sent_at: Instant::now(), attempts: 0,
        });
        runtime.handle_checkpoint_control(&control(4)).unwrap();
        assert!(runtime.checkpoint_pending_ack.is_some(), "a stale verification cannot clear a newer commit");
        assert_eq!(runtime.background.metrics_json().int_field("ack_rejected").unwrap(), 1);
        runtime.handle_checkpoint_control(&control(5)).unwrap();
        assert!(runtime.checkpoint_pending_ack.is_none());
        assert_eq!(runtime.checkpoint_verified_generation, 5);
        assert_eq!(runtime.background.metrics_json().int_field("ack_verified").unwrap(), 1);
        // A duplicate verified message is idempotent and observable, never a failure path.
        runtime.handle_checkpoint_control(&control(5)).unwrap();
        assert_eq!(runtime.background.metrics_json().int_field("ack_verified").unwrap(), 1);
        assert_eq!(runtime.background.metrics_json().int_field("ack_rejected").unwrap(), 2);
        runtime.handle_checkpoint_control(&protocol::message("WORKER_CHECKPOINT_REJECTED")
            .set("scope", Json::str("unit")).set("service_epoch", Json::int(1))
            .set("checkpoint_generation", Json::int(6)).set("reason", Json::str("TAMPERED"))).unwrap();
        // A rejection for a generation this installation never had pending is observable but
        // must not be counted as a rejection of the (already cleared) commit.
        assert_eq!(runtime.background.metrics_json().int_field("ack_rejected").unwrap(), 2);
        assert_eq!(runtime.background.metrics_json().int_field("ack_ignored").unwrap(), 1);
        let (writes, _, failures, _) = runtime.background.finish();
        assert_eq!((writes, failures), (0, 0));
        let _ = std::fs::remove_dir_all(dir);
    }

    // ---------------------------------------------------------------------------------
    // R9 task 03: normal-STOP final boundary + clean-close final checkpoint
    // ---------------------------------------------------------------------------------

    #[test]
    fn task03_worker_background_final_checkpoint_is_clean_close_and_generation_bound() {
        use crate::worker_checkpoint::PreparedCheckpoint;
        let dir = test_dir("task03-final-commit");
        let path = dir.join("state.json");
        let log = dir.join("worker.log");
        let writer = BackgroundWriter::spawn(log.clone(), path.clone(), 16,
            crate::faults::Context::beside(&log, Some("PAPER"), Some("unit"), Some("unit")));
        let metadata = watermark_test_metadata(3);
        let resume = metadata.get("resume").cloned().expect("resume metadata")
            .set("clean_close", Json::Bool(true));
        let metadata = metadata.set("resume", resume);
        writer.save_final(PreparedCheckpoint::new(
            metadata, Json::object().set("samples", Json::int(3)).canonical_bytes()));
        let deadline = Instant::now() + Duration::from_secs(10);
        let ack = loop {
            if let Some(ack) = writer.take_committed_final() {
                break ack;
            }
            assert!(Instant::now() < deadline, "the final checkpoint was not committed");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(ack.str_field("type").unwrap(), "WORKER_CHECKPOINT_COMMITTED");
        assert_eq!(ack.get("final_boundary").and_then(Json::as_bool), Some(true),
            "the final slot is visibly distinct from an ordinary coalesced commit");
        assert_eq!(ack.get("clean_close").and_then(Json::as_bool), Some(true));
        assert_eq!(ack.int_field("input_cursor").unwrap(), 3);
        let generation = ack.int_field("checkpoint_generation").unwrap();
        assert!(generation >= 1, "the final image has an immutable positive generation");
        assert!(writer.take_committed_final().is_none(), "exactly one final ACK is published");
        let final_bytes = std::fs::read(&path).unwrap();
        writer.save_state(PreparedCheckpoint::new(
            watermark_test_metadata(4), Json::object().set("samples", Json::int(4)).canonical_bytes()));
        let (_, _, failures, _) = writer.finish();
        assert_eq!(failures, 0);
        assert_eq!(std::fs::read(&path).unwrap(), final_bytes);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn task03_worker_final_boundary_rejects_early_or_foreign_and_accepts_exact_boundary() {
        let (mut runtime, _peer, dir) = negotiated_runtime("task03-final-boundary");
        assert!(!runtime.final_stop_exit().unwrap());
        runtime.input_cursor = 3;
        runtime.state.accepted_cursor = 17;
        let manifest = runtime.installed_manifest_digest.hex();
        let boundary = protocol::message("FINAL_INPUT_BOUNDARY")
            .set("schema", Json::str("myrmeon-final-input-boundary/1"))
            .set("scope", Json::str(runtime.recovery_scope.clone()))
            .set("strategy", Json::str(runtime.config.strategy_id.clone()))
            .set("manifest_digest", Json::str(manifest.clone()))
            .set("program_digest", runtime.checkpoint_program_digest
                .map(|digest| Json::str(digest.hex())).unwrap_or(Json::Null))
            .set("service_epoch", Json::int(runtime.service_epoch as i64))
            .set("owner_session", Json::int(runtime.checkpoint_owner_session as i64))
            .set("auth_generation", Json::int(runtime.auth_generation as i64))
            .set("input_cursor", Json::int(3))
            .set("accepted_cursor", Json::int(17));
        // An early boundary (inputs still in flight) is rejected, not applied out of order.
        runtime.process_frame(&boundary.clone().set("input_cursor", Json::int(2))).unwrap();
        assert!(runtime.final_boundary.is_none());
        // A foreign owner/session boundary is rejected.
        runtime.process_frame(&boundary.clone().set("owner_session", Json::int(999))).unwrap();
        assert!(runtime.final_boundary.is_none());
        // The exact boundary is accepted once; the clean-close final image is frozen.
        runtime.process_frame(&boundary).unwrap();
        assert!(runtime.final_boundary.is_some());
        assert_eq!(runtime.final_boundary_started.is_some(), true);
        assert!(runtime.final_stop_exit().is_err());
        // A retransmission of the same boundary is idempotent and does not re-freeze.
        let frozen = runtime.final_boundary.clone().unwrap();
        runtime.process_frame(&frozen).unwrap();
        assert!(runtime.final_boundary.is_some());
        assert!(runtime.process_frame(&protocol::message(protocol::MARKET_CUT)
            .set("worker_input_cursor", Json::int(4))).is_err());
        assert_eq!(runtime.input_cursor, 3);
        runtime.final_generation = Some(7);
        runtime.checkpoint_pending_ack = Some(PendingCommitAck {
            ack: protocol::message("WORKER_CHECKPOINT_COMMITTED")
                .set("checkpoint_generation", Json::int(7)),
            generation: 7,
            sent_at: Instant::now(),
            attempts: 0,
        });
        let verification = protocol::message("WORKER_CHECKPOINT_VERIFIED")
            .set("scope", Json::str(runtime.recovery_scope.clone()))
            .set("service_epoch", Json::int(runtime.service_epoch as i64))
            .set("manifest_digest", Json::str(manifest))
            .set("checkpoint_generation", Json::int(7));
        runtime.process_frame(&verification.clone().set("checkpoint_generation", Json::int(6))).unwrap();
        assert!(runtime.final_stop_exit().is_err());
        runtime.process_frame(&verification).unwrap();
        assert!(runtime.final_stop_exit().unwrap());
        let (_, _, failures, _) = runtime.background.finish();
        assert_eq!(failures, 0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
