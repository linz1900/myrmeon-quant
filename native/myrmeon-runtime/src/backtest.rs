//! Deterministic in-process Backtest driver (S6.1).
//!
//! The same `EconomicCore`, `StrategyEngine` and simulated matching module used by
//! Paper/Live drive this run. Virtual time only; no sockets, PostgreSQL or wall sleep.

// Promoted to a top-level module at integration; re-exported here for callers that
// referenced `myrmeon_runtime::backtest::historical_adapter` during construction.
pub use crate::historical_adapter;
#[path = "backtest_report.rs"]
mod reporting;
#[path = "backtest_report_rows.rs"]
mod report_rows;
use report_rows::{Array, Capture, Rows, Spills};
#[path = "backtest_execution.rs"]
mod execution;
#[cfg(feature = "interval")]
#[path = "interval_replay.rs"]
pub mod interval;
use execution::ReplayExecution;

use crate::historical_adapter::{
    DataQualityReport, HistoricalEventStream, HistoricalFeedConfig, HistoricalSource, ReplayDriver,
};
use crate::jsonutil;
use myrmeon_core::component::{CalculationPlan, ComponentValue, ValueState};
use myrmeon_core::core::{
    descriptor_for, EconomicCore, EconomicCoreConfig, ObservedVenueState,
};
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::{DecisionProposal, Level, MarketCut};
use myrmeon_core::fixed::{Bps, Cash, Price, Qty};
use myrmeon_core::ids::{
    AssetId, ChannelId, DecisionKey, DecisionSlot, Digest, InstrumentId, LogicalRunId,
    Mode, Product, ScopeId, StrategyId, TriggerKey, VenueId,
};
use myrmeon_core::json::Json;
use myrmeon_core::market::{ChannelKind, SourceBinding};
use myrmeon_core::perp::PerpMarginParams;
use myrmeon_core::replay::{Phase, ReplayScheduler, ScheduledEvent};
use myrmeon_core::risk::{CapitalAuthorization, RiskLimits};
use myrmeon_core::simulation::{SimulatedBook, LIQUIDITY_MODEL};
use myrmeon_core::strategy::builtins;
use myrmeon_core::strategy::{
    AccountView, ComponentPlanEngine, ExecutionScope, NativeProgramEngine, Program, StrategyEngine,
    StrategyInput, StrategyManifest, WorkerState,
};
use myrmeon_core::time::{LogicalTime, MonoTime, TimelineId, VirtualClock};
use myrmeon_core::sha256::Sha256;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Take};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Explicit acceptance policy for incomplete recorded data (directive section 10).
///
/// A result may use an incomplete input only with explicit Agent acceptance, and the
/// result itself must say so. Absence of this block means `REQUIRE_COMPLETE`: any recorded
/// defect fails the run closed instead of silently producing a "complete" result.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DataQualityPolicy {
    /// `false` (default) refuses any discovered defect; `true` requires `allowed_issues`.
    pub accept_incomplete: bool,
    /// Issue codes the Agent explicitly accepts. Empty + `accept_incomplete=true` means a
    /// blanket acceptance of every discovered issue, which is recorded as such.
    pub allowed_issues: Vec<String>,
    pub accepted_by: String,
    pub note: String,
}

impl DataQualityPolicy {
    pub fn from_json(value: Option<&Json>) -> Result<DataQualityPolicy> {
        let Some(value) = value else {
            return Ok(DataQualityPolicy::default());
        };
        if value.as_object().is_none() {
            return Err(EconError::InvalidJson("data_quality must be an object".into()));
        }
        value.config_fields("data_quality",&["accept_incomplete","allowed_issues","accepted_by","note"])?;
        let accept_incomplete = match value.get("accept_incomplete") {
            Some(item) => item.as_bool().ok_or_else(|| {
                EconError::InvalidJson("data_quality.accept_incomplete must be a boolean".into())
            })?,
            None => false,
        };
        let allowed_issues = match value.get("allowed_issues") {
            Some(Json::Array(items)) => items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| {
                            EconError::InvalidJson(
                                "data_quality.allowed_issues must be strings".into(),
                            )
                        })
                })
                .collect::<Result<Vec<_>>>()?,
            None => Vec::new(),
            Some(_) => {
                return Err(EconError::InvalidJson(
                    "data_quality.allowed_issues must be an array".into(),
                ))
            }
        };
        Ok(DataQualityPolicy {
            accept_incomplete,
            allowed_issues,
            accepted_by: value
                .config_str("accepted_by")?
                .unwrap_or("")
                .to_string(),
            note: value
                .config_str("note")?
                .unwrap_or("")
                .to_string(),
        })
    }

    /// Returns the defects that remain unaccepted (empty = the result may be produced).
    pub fn unaccepted(&self, quality: &DataQualityReport) -> Vec<String> {
        let codes = quality.issue_codes();
        if codes.is_empty() {
            return Vec::new();
        }
        if !self.accept_incomplete {
            return codes;
        }
        if self.allowed_issues.is_empty() {
            return Vec::new();
        }
        codes
            .into_iter()
            .filter(|code| !self.allowed_issues.iter().any(|allowed| allowed == code))
            .collect()
    }

    pub fn acceptance_json(&self, quality: &DataQualityReport) -> Json {
        let codes = quality.issue_codes();
        Json::object()
            .set(
                "policy",
                Json::str(if self.accept_incomplete {
                    "ACCEPT_DECLARED_ISSUES"
                } else {
                    "REQUIRE_COMPLETE"
                }),
            )
            .set(
                "accepted",
                Json::Bool(self.unaccepted(quality).is_empty()),
            )
            .set(
                "incomplete_data_used",
                Json::Bool(!codes.is_empty() && self.accept_incomplete),
            )
            .set("accepted_by", Json::str(self.accepted_by.clone()))
            .set("note", Json::str(self.note.clone()))
            .set(
                "allowed_issues",
                Json::array(self.allowed_issues.iter().cloned().map(Json::str).collect()),
            )
            .set(
                "observed_issues",
                Json::array(codes.into_iter().map(Json::str).collect()),
            )
            .set(
                "blanket_acceptance",
                Json::Bool(self.accept_incomplete && self.allowed_issues.is_empty()),
            )
    }
}

/// Optional replay risk/capital configuration so a Backtest can mirror the exact Paper
/// service limits (defaults keep the historical backtest behaviour byte-compatible).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BacktestRiskConfig {
    pub confirmed_position_basis: Option<String>,
    pub capital: CapitalAuthorization,
    pub max_position_notional: Cash,
    pub max_account_position_notional: Cash,
    pub max_order_notional: Cash,
    pub min_order_notional: Cash,
    pub max_in_flight_notional: Cash,
    pub max_open_orders: usize,
    pub price_band_bps: Option<Bps>,
    pub order_deadline_ns: i64,
    pub risk_contract_version: String,
}

impl BacktestRiskConfig {
    fn validate_position_basis(&self, product:Product)->Result<()> {
        let basis=match product {Product::Spot=>"SPOT_REFERENCE",Product::PredictionClaim=>"OUTCOME_FIFO_PUSD",Product::Perpetual=>"GROSS_PERP"};
        if self.confirmed_position_basis.as_deref().is_some_and(|b|b!=basis)
            || self.risk_contract_version==myrmeon_core::core::POSITION_RISK_VERSION
            && (self.max_position_notional.is_positive() || self.max_account_position_notional.is_positive())
            && self.confirmed_position_basis.as_deref()!=Some(basis) {
            return Err(EconError::InvalidInput(format!("POSITION_LIMIT_RECONFIRM_REQUIRED: {basis}")));
        }
        Ok(())
    }

    pub fn from_json(value: &Json) -> Result<BacktestRiskConfig> {
        value.config_fields("replay.risk",&["capital","limits","order_deadline_ns","risk_contract_version"])?;
        let limits = jsonutil::object(value, "limits")?;
        limits.config_fields("replay.risk.limits",&["confirmed_position_basis","max_account_position_notional","max_position_notional","max_order_notional","min_order_notional",
            "max_in_flight_notional","max_open_orders","price_band_bps"])?;
        Ok(BacktestRiskConfig {
            confirmed_position_basis:limits.config_str("confirmed_position_basis")?.map(str::to_owned),
            capital: match value.get("capital") {
                Some(Json::Str(cap)) => CapitalAuthorization::fixed(Cash::parse(cap)?),
                Some(v) => myrmeon_core::state::capital_from_json(v)?,
                None => return Err(EconError::InvalidInput("missing replay capital".into())),
            },
            max_account_position_notional: limits.config_str("max_account_position_notional")?
                    .map(Cash::parse).transpose()?.unwrap_or_default(),
                max_position_notional: limits.config_str("max_position_notional")?
                .map(|v| Cash::parse(&v))
                .transpose()?
                .unwrap_or(Cash::ZERO),
            max_order_notional: Cash::parse(
                jsonutil::string(limits, "max_order_notional")?.as_str(),
            )?,
            min_order_notional: Cash::parse(
                jsonutil::string(limits, "min_order_notional")?.as_str(),
            )?,
            max_in_flight_notional: Cash::parse(
                jsonutil::string(limits, "max_in_flight_notional")?.as_str(),
            )?,
            max_open_orders: usize::try_from(limits.int_field("max_open_orders")?).map_err(|_| EconError::InvalidInput("invalid max_open_orders".into()))?,
            price_band_bps: match limits.get("price_band_bps") { Some(Json::Null) => None, _ => Some(Bps::new(jsonutil::int(limits, "price_band_bps")?)?) },
            order_deadline_ns: value
                .config_integer_in("order_deadline_ns", 1, i64::MAX)?
                .unwrap_or(5_000_000_000),
            risk_contract_version: value
                .config_str("risk_contract_version")?
                .unwrap_or("risk/1")
                .to_string(),
        })
    }

    pub fn limits(&self) -> RiskLimits {
        RiskLimits {
            max_order_notional: self.max_order_notional,
            min_order_notional: self.min_order_notional,
            max_in_flight_notional: self.max_in_flight_notional,
            max_open_orders: self.max_open_orders,
            max_position_notional: self.max_position_notional,
            max_account_position_notional: self.max_account_position_notional,
            price_band_bps: self.price_band_bps,
        }
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set(
                "capital",
                if self.capital == CapitalAuthorization::fixed(self.capital.cap) {
                    Json::str(self.capital.cap.to_canonical())
                } else {
                    myrmeon_core::state::capital_to_json(&self.capital)
                },
            )
            .set(
                "limits",
                {
                    let limits=myrmeon_core::state::limits_to_json(&self.limits());
                    if let Some(b)=&self.confirmed_position_basis {limits.set("confirmed_position_basis",Json::str(b))}else{limits}
                },
            )
            .set("order_deadline_ns", Json::int(self.order_deadline_ns))
            .set(
                "risk_contract_version",
                Json::str(self.risk_contract_version.clone()),
            )
    }
}


#[derive(Debug, Clone)]
pub struct BacktestConfig {
    pub archive_quality_issues: Vec<Json>,
    pub research_window: Option<(i64, i64)>,
    pub warmup_start_ns: Option<i64>,
    pub expected_input_hashes: std::collections::BTreeMap<String, String>,
    pub declared_filters: Option<crate::market_adapter::SymbolRules>,
    pub logical_run: String,
    pub timeline: String,
    pub dataset: String,
    pub strategy_id: String,
    pub strategy_version: String,
    pub manifest: StrategyManifest,
    pub program: Program,
    /// Legacy fixed fast EMA period. Present only for `strategy.program` configs.
    pub fast_period: Option<i64>,
    /// Legacy fixed slow EMA period. Present only for `strategy.program` configs.
    pub slow_period: Option<i64>,
    /// Component plan (MC-W3/MC-W4). Present only for the component-plan config path.
    pub component_plan: Option<CalculationPlan>,
    pub source_bindings: Vec<SourceBinding>,
    /// Explicit ordered typed frames from the recorded publisher. None preserves
    /// the original one-event Replay boundary and all historical identities.
    pub market_event_batches: Option<Vec<Vec<Digest>>>,
    pub historical_feeds: Vec<HistoricalFeedConfig>,
    pub decision_triggers: Vec<ChannelKind>,
    pub authorized_capabilities: Vec<String>,
    pub mode: Mode,
    pub domain_id: String,
    pub risk_domain: String,
    pub venue: String,
    pub account: String,
    pub instrument: String,
    pub product: Product,
    pub base: String,
    pub quote: String,
    pub fee_bps: Bps,
    pub prediction_settlement: Option<Json>,
    pub independent_prediction_snapshots: bool,
    /// Validated initial and maintenance rates installed in the perpetual economic domain.
    pub perp_margin: PerpMarginParams,
    pub cut_deadline_ns: i64,
    pub spot_fees: myrmeon_core::event::SpotFeePolicy,
    pub balances: Vec<(String, Cash)>,
    pub allocations: Vec<(String, String, Cash)>,
    pub inventory: Vec<(String, String, Cash, Cash)>,
    pub send_delay_ns: i64,
    pub fill_visibility_ns: i64,
    pub max_events: usize,
    pub runs: u32,
    /// Include the ordered component/intent/economic traces in the report (bounded
    /// evidence for small scenarios; digests are always recorded).
    pub include_semantic_trace: bool,
    /// Explicit acceptance of incomplete recorded data (default: require complete).
    pub data_quality_policy: DataQualityPolicy,
    /// Deliberate early stop after this many visible events. A run that stops early is
    /// reported as ABORTED with the limit as reason; it is never presented as complete.
    pub event_limit: Option<usize>,
    /// Resource limit on accepted decisions; exceeding it aborts the run (ABORTED).
    pub decision_limit: Option<u64>,
    /// Resource limit on venue fills; exceeding it aborts the run (ABORTED).
    pub fill_limit: Option<u64>,
    /// Optional exact risk/capital mirror of the Paper service being compared against.
    pub risk: Option<BacktestRiskConfig>,
    /// Per-source replay options (declared cadence, logical-time rebase) keyed by alias.
    pub feed_options: std::collections::BTreeMap<String, historical_adapter::HistoricalFeedOptions>,
}

#[derive(Default)]
struct Span { first: Option<i64>, last: Option<i64>, count: i64 }

impl Span {
    fn observe(&mut self, time: i64) {
        self.first.get_or_insert(time);
        self.last = Some(time);
        self.count += 1;
    }

    fn json(&self) -> Json {
        Json::object().set("first_available_at_ns", self.first.map(Json::int).unwrap_or(Json::Null))
            .set("last_available_at_ns", self.last.map(Json::int).unwrap_or(Json::Null))
            .set("events", Json::int(self.count))
    }
}

#[derive(Default)]
struct ResearchProgress {
    warmup: Span,
    execution: Span,
    per_source: std::collections::BTreeMap<String, (Span, Span)>,
}

impl ResearchProgress {
    fn observe(&mut self, config: &BacktestConfig, alias: &str, time: i64) {
        let spans = if let Some(spans) = self.per_source.get_mut(alias) {
            spans
        } else {
            self.per_source.entry(alias.to_owned()).or_default()
        };
        if config.is_warmup(time) {
            self.warmup.observe(time);
            spans.0.observe(time);
        } else {
            self.execution.observe(time);
            spans.1.observe(time);
        }
    }
}

fn render_research_scope(
    config: &BacktestConfig,
    sources: &[(String, i64, i64, String)],
    progress: ResearchProgress,
) -> Json {
    let ResearchProgress { warmup, execution, per_source } = progress;
    let outside=|first:i64,last:i64| config.research_window.is_some_and(|(start,end)|
        config.warmup_start_ns.unwrap_or(start)<first || end>last);
    let coverage=Json::array(sources.iter().map(|(alias,first,last,hash)| {
        let empty=(Span::default(),Span::default());
        let spans=per_source.get(alias.as_str()).unwrap_or(&empty);
        Json::object().set("source",Json::str(alias)).set("input_sha256",Json::str(hash))
            .set("observed_first_ns",Json::int(*first)).set("observed_last_ns",Json::int(*last))
            .set("requested_bounds_extend_beyond_observations",Json::Bool(outside(*first,*last)))
            .set("has_execution_observations",Json::Bool(spans.1.count>0))
            .set("processed_warmup",spans.0.json()).set("processed_execution",spans.1.json())
    }).collect());
    let range=config.research_window.map(|(start,end)| Json::object().set("start_ns",Json::int(start)).set("end_ns",Json::int(end)));
    Json::object().set("requested",range.unwrap_or(Json::Null))
        .set("warmup_start_ns",config.warmup_start_ns.map(Json::int).unwrap_or(Json::Null))
        .set("coverage_basis",Json::str("RECORDED_AVAILABILITY_BOUNDS_PER_SOURCE"))
        .set("requested_bounds_within_observations",Json::Bool(!sources.iter().any(|(_,a,b,_)|outside(*a,*b))))
        .set("all_sources_observed_in_execution",Json::Bool(sources.iter().all(|(alias,_,_,_)|per_source.get(alias.as_str()).is_some_and(|s|s.1.count>0))))
        .set("observed_bounds_intersection",{
            let lo=sources.iter().map(|v|v.1).max(); let hi=sources.iter().map(|v|v.2).min();
            lo.zip(hi).filter(|(lo,hi)|lo<=hi).map(|(lo,hi)|Json::object().set("start_ns",Json::int(lo)).set("end_ns",Json::int(hi))).unwrap_or(Json::Null)
        })
        .set("sources",coverage).set("warmup",warmup.json()).set("execution",execution.json())
}

fn disclose_scope(quality: Json, scope: &Json, terminated: bool) -> Json {
    if terminated || ["requested_bounds_within_observations","all_sources_observed_in_execution"].iter().any(|k|scope.get(k)==Some(&Json::Bool(false))) {
        quality.set("result_may_be_presented_as_complete",Json::Bool(false))
    } else {quality}
}

fn cash_map(value: &Json) -> Result<Vec<(String, Cash)>> {
    let object = value
        .as_object()
        .ok_or_else(|| EconError::InvalidJson("balances must be an object".into()))?;
    object
        .iter()
        .map(|(asset, amount)| {
            let text = amount
                .as_str()
                .ok_or_else(|| EconError::InvalidJson("balance must be a decimal string".into()))?;
            Ok((asset.clone(), Cash::parse(text)?))
        })
        .collect()
}

/// Resolve a recorded path relative to the config file that references it. Both absolute
/// candidate paths and portable relative evidence paths are accepted.
fn resolve_path(config_dir: &Path, text: &str) -> PathBuf {
    let path = PathBuf::from(text);
    if path.is_relative() {
        config_dir.join(path)
    } else {
        path
    }
}

fn parse_source_bindings(value: &Json) -> Result<Vec<SourceBinding>> {
    let items = value
        .as_array()
        .ok_or_else(|| EconError::InvalidJson("source_bindings must be an array".into()))?;
    items.iter().map(SourceBinding::from_json).collect()
}

fn research_archive_issues(inputs:Option<&Json>) -> Result<Vec<Json>> {
    let mut issues=Vec::new();
    let Some(inputs)=inputs else {return Ok(issues)};
    for item in inputs.as_array().ok_or_else(||EconError::InvalidJson("research_input array required".into()))? {
        let source=item.get("dataset_id").or_else(||item.get("source")).cloned().unwrap_or(Json::Null);
        if let Some(raw)=item.get("archive_quality").filter(|value|**value!=Json::Null) {
            let integrity=raw.str_field("integrity")?;
            let complete=integrity=="COMPLETE" && raw.get("complete").and_then(Json::as_bool)==Some(true)
                && raw.get("close_error").is_none_or(|v|*v==Json::Null)
                && raw.get("unwritten_ranges").is_none_or(|v|v.as_array().is_some_and(|a|a.is_empty()));
            if !complete {issues.push(Json::object().set("code",Json::str("RAW_ARCHIVE_INCOMPLETE"))
                .set("dataset",source.clone()).set("archive_quality",raw.clone()));}
        }
        if item.get("dataset_quality").and_then(Json::as_str)==Some("SOURCE_GAPS") {
            issues.push(Json::object().set("code",Json::str("SOURCE_GAPS")).set("dataset",source));
        }
    }
    Ok(issues)
}

impl BacktestConfig {
    pub fn is_warmup(&self, time_ns: i64) -> bool {
        self.research_window.is_some_and(|(start, _)| time_ns < start)
    }

    fn effective_settings(&self) -> Json {
        let settings = Json::object().set("strategy_version",Json::str(&self.strategy_version))
            .set("economic_max_actions_per_proposal", Json::int(myrmeon_core::core::MAX_PROPOSAL_ACTIONS as i64))
            .set("mode",Json::str(self.mode.as_str())).set("product",Json::str(self.product.as_str())).set("cut_deadline_ns",Json::int(self.cut_deadline_ns))
            .set("send_delay_ns",Json::int(self.send_delay_ns)).set("fill_visibility_ns",Json::int(self.fill_visibility_ns))
            .set("runs",Json::int(i64::from(self.runs))).set("max_events",Json::int(self.max_events as i64))
            .set("event_limit",self.event_limit.map(|v|Json::int(v as i64)).unwrap_or(Json::Null))
            .set("decision_limit",self.decision_limit.map(|v|Json::int(v as i64)).unwrap_or(Json::Null))
            .set("fill_limit",self.fill_limit.map(|v|Json::int(v as i64)).unwrap_or(Json::Null))
            .set("include_semantic_trace",Json::Bool(self.include_semantic_trace))
            .set("fast_period",self.fast_period.map(Json::int).unwrap_or(Json::Null))
            .set("slow_period",self.slow_period.map(Json::int).unwrap_or(Json::Null))
            .set("data_quality",Json::object().set("accept_incomplete",Json::Bool(self.data_quality_policy.accept_incomplete))
                .set("allowed_issues",Json::array(self.data_quality_policy.allowed_issues.iter().map(Json::str).collect())));
        let settings = if self.independent_prediction_snapshots {
            settings.set("independent_prediction_snapshots", Json::Bool(true))
        } else {
            settings
        };
        match &self.market_event_batches {
            Some(batches) => settings.set("market_event_batches_digest", Json::str(Digest::of_json(&Json::array(
                batches.iter().map(|batch| Json::array(batch.iter().map(|id| Json::str(id.hex())).collect())).collect()
            )).hex())),
            None => settings,
        }
    }

    pub fn effective_execution_rules(&self, recorded: Option<&crate::market_adapter::SymbolRules>) -> Result<Option<crate::market_adapter::SymbolRules>> {
        let Some(custom)=self.declared_filters.as_ref() else {return Ok(recorded.cloned());};
        let Some(mut actual)=recorded.cloned() else {return Ok(Some(custom.clone()));};
        for (key,current,declared) in [
            ("price_tick",&mut actual.price_tick,&custom.price_tick),("qty_step",&mut actual.qty_step,&custom.qty_step),
            ("min_qty",&mut actual.min_qty,&custom.min_qty),("max_qty",&mut actual.max_qty,&custom.max_qty),
            ("min_notional",&mut actual.min_notional,&custom.min_notional),
        ] {
            if let Some(value)=declared {
                if let Some(known)=current {
                    if Cash::parse(value)? != Cash::parse(known)? {
                        return Err(EconError::InvalidInput(format!("{key} conflicts with registered instrument rules")));
                    }
                } else { *current=Some(value.clone()); }
            }
        }
        Ok(Some(actual))
    }

    fn verify_input(&self, alias: &str, actual: &str) -> Result<()> {
        if let Some(expected) = self.expected_input_hashes.get(alias) {
            if expected != actual {
                return Err(EconError::InvalidInput(format!("BACKTEST_INPUT_CHANGED {alias}: expected {expected}, read {actual}")));
            }
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<BacktestConfig> {
        let value = jsonutil::load(path)?;
        value.config_fields("replay",&["schema","metadata","logical_run","timeline","mode","product","base","quote","fee_bps","spot_fees",
            "domain","balances","allocations","inventory","risk","perp","strategy","dataset","source_bindings","historical_feeds",
            "research_input","research_window","data_quality","execution_authorization","max_events","runs","event_limit","decision_limit",
            "fill_limit","include_semantic_trace","send_delay_ns","fill_visibility_ns","market_policy","cut_deadline_ns","price_tick","qty_step","min_qty","max_qty","min_notional","market_event_batches","prediction_settlement","independent_prediction_snapshots"])?;
        let config_dir = path.parent().unwrap_or_else(|| Path::new("."));
        let strategy = jsonutil::object(&value, "strategy")?;
        strategy.config_fields("replay.strategy",&["id","version","manifest","program","component_plan","decision_triggers",
            "authorized_capabilities","fast_period","slow_period"])?;
        let strategy_id = jsonutil::string(strategy, "id")?;
        let manifest = match strategy.get("manifest") {
            Some(Json::Str(path)) => {
                let manifest_json = jsonutil::load(&resolve_path(config_dir, path))?;
                StrategyManifest::from_json(&manifest_json)?
            }
            Some(inline) => StrategyManifest::from_json(inline)?,
            None => StrategyManifest::with_defaults(&strategy_id)?,
        };
        if manifest.order_deadline_ns.is_some() || value.get("execution_authorization").is_some() {
            let raw=value.get("execution_authorization").ok_or_else(||EconError::InvalidInput("explicit strategy validity requires a replay execution authorization".into()))?;
            let grant=myrmeon_core::strategy::ExecutionAuthorization::from_json(raw)?;
            grant.validate(&manifest)?;
            if grant.auth_generation!=1 {return Err(EconError::InvalidInput("replay authorization generation mismatch".into()));}
        }
        let archive_quality_issues=research_archive_issues(value.get("research_input"))?;
        let component_plan = match strategy.get("component_plan") {
            Some(plan) => Some(CalculationPlan::from_json(plan)?),
            None => None,
        };
        let market_event_batches = value.config_array("market_event_batches")?.map(|batches| {
            if component_plan.is_none() || batches.is_empty() {
                return Err(EconError::InvalidInput("market_event_batches requires a component plan and nonempty frames".into()));
            }
            let mut seen = std::collections::BTreeSet::new();
            batches.iter().map(|batch| {
                batch.as_array().filter(|members| !members.is_empty())
                    .ok_or_else(|| EconError::InvalidJson("market-event batch requires ordered event digests".into()))?
                    .iter().map(|member| {
                        let id = Digest::parse_hex(member.as_str().ok_or_else(||
                            EconError::InvalidJson("market-event batch member must be an event digest".into()))?)?;
                        if !seen.insert(id) {
                            return Err(EconError::InvalidInput("duplicate event in market_event_batches".into()));
                        }
                        Ok(id)
                    }).collect::<Result<Vec<_>>>()
            }).collect::<Result<Vec<_>>>()
        }).transpose()?;
        if component_plan.is_some() && value.get("dataset").is_some() {
            return Err(EconError::InvalidInput("component-plan replay reads historical_feeds; dataset is a legacy-only input".into()));
        }
        if component_plan.is_none() && ["historical_feeds","source_bindings"].iter().any(|key|value.get(key).is_some()) {
            return Err(EconError::InvalidInput("legacy replay reads dataset; named feeds require a component plan".into()));
        }
        let program = match strategy.get("program") {
            Some(program) => Program::from_json(program)?,
            None => {
                if component_plan.is_none() {
                    return Err(EconError::InvalidJson(
                        "strategy.program is required for legacy configs".into(),
                    ));
                }
                Program { rules: Vec::new() }
            }
        };
        let fast_period = strategy.config_integer_in("fast_period", 1, i64::MAX)?;
        let slow_period = strategy.config_integer_in("slow_period", 1, i64::MAX)?;
        // Migration is explicit: never silently route one config shape to the other engine.
        if component_plan.is_some() && (fast_period.is_some() || slow_period.is_some()) {
            return Err(EconError::InvalidInput(
                "config mixes legacy fast_period/slow_period with a component_plan".into(),
            ));
        }
        if component_plan.is_none() && (fast_period.is_none() || slow_period.is_none()) {
            return Err(EconError::InvalidInput(
                "legacy config requires fast_period and slow_period".into(),
            ));
        }
        let source_bindings = match value.get("source_bindings") {
            Some(bindings) => parse_source_bindings(bindings)?,
            None if component_plan.is_some() => manifest.source_bindings.clone(),
            None => Vec::new(),
        };
        if component_plan.is_some() && source_bindings.is_empty() {
            return Err(EconError::InvalidInput(
                "component_plan config requires source_bindings".into(),
            ));
        }
        for binding in &source_bindings {
            binding.validate()?;
        }
        let mut historical_feeds: Vec<HistoricalFeedConfig> = Vec::new();
        let mut feed_options: std::collections::BTreeMap<
            String,
            historical_adapter::HistoricalFeedOptions,
        > = std::collections::BTreeMap::new();
        for item in value
            .config_array("historical_feeds")?
            .map(Vec::as_slice)
            .unwrap_or(&[])
        {
            item.config_fields("historical_feed",&["source","format","path","provenance","rules_version","dataset_instrument",
                "expected_evidence_origin","expected_interval_ns","logical_time_origin_ns","archive_visibility_delay_ns"])?;
            let alias = item.str_field("source")?;
            let binding = source_bindings
                .iter()
                .find(|binding| binding.alias == alias)
                .cloned()
                .ok_or_else(|| {
                    EconError::InvalidInput(format!(
                        "historical feed references undeclared source {alias}"
                    ))
                })?;
            let format = historical_adapter::HistoricalFormat::parse(item.str_field("format")?)?;
            let options = historical_adapter::HistoricalFeedOptions {
                expected_interval_ns: item
                    .config_integer_in("expected_interval_ns", 1, i64::MAX)?,
                logical_time_origin_ns: item
                    .config_int("logical_time_origin_ns")?,
                archive_visibility_delay_ns: item.config_integer_in("archive_visibility_delay_ns", 0, i64::MAX)?,
                archive_visibility_window: None,
            };
            if options != historical_adapter::HistoricalFeedOptions::default() {
                feed_options.insert(alias.to_string(), options);
            }
            historical_feeds.push(HistoricalFeedConfig {
                format,
                path: resolve_path(config_dir, item.str_field("path")?),
                binding,
                provenance: item.str_field("provenance")?.to_string(),
                rules_version: item.str_field("rules_version")?.to_string(),
                dataset_instrument: item
                    .config_str("dataset_instrument")?
                    .map(|v| v.to_string()),
                expected_evidence_origin: item
                    .config_str("expected_evidence_origin")?
                    .map(|v| v.to_string()),
            });
        }
        if component_plan.is_some() {
            if manifest.calculation_plan.is_some() && source_bindings != manifest.source_bindings {
                return Err(EconError::InvalidInput("configured historical bindings differ from strategy manifest".into()));
            }
            let mut supplied = std::collections::BTreeSet::new();
            for feed in &historical_feeds {
                if !supplied.insert(feed.binding.alias.as_str()) {
                    return Err(EconError::InvalidInput(format!("DATA_QUALITY_NOT_ACCEPTED: duplicate historical feed {}", feed.binding.alias)));
                }
            }
            for binding in &source_bindings {
                if !supplied.contains(binding.alias.as_str()) {
                    return Err(EconError::InvalidInput(format!("DATA_QUALITY_NOT_ACCEPTED: missing required historical feed {}", binding.alias)));
                }
            }
        }
        let decision_triggers = match strategy.get("decision_triggers") {
            Some(triggers) => triggers
                .as_array()
                .ok_or_else(|| EconError::InvalidJson("decision_triggers must be an array".into()))?
                .iter()
                .map(|item| {
                    ChannelKind::parse(
                        item.as_str()
                            .ok_or_else(|| EconError::InvalidJson("channel not a string".into()))?,
                    )
                })
                .collect::<Result<Vec<_>>>()?,
            None => Vec::new(),
        };
        let authorized_capabilities = match strategy.get("authorized_capabilities") {
            Some(items) => items
                .as_array()
                .ok_or_else(|| {
                    EconError::InvalidJson("authorized_capabilities must be an array".into())
                })?
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(|text| text.to_string())
                        .ok_or_else(|| {
                            EconError::InvalidJson("capability must be a string".into())
                        })
                })
                .collect::<Result<Vec<_>>>()?,
            None if component_plan.is_some() => {
                vec!["READ_MARKET".to_string(), "SPOT_IOC".to_string()]
            }
            None => Vec::new(),
        };
        let domain = jsonutil::object(&value, "domain")?;
        let product = Product::parse(value.config_str("product")?.unwrap_or("SPOT"))?;
        if let Some(declared) = domain.get("product") {
            if declared.as_str().map(Product::parse).transpose()? != Some(product) {
                return Err(EconError::InvalidInput("domain and replay execution products disagree".into()));
            }
        }
        myrmeon_core::core::validate_instrument_assets(
            domain.str_field("venue")?, product, domain.str_field("instrument")?,
            value.str_field("base")?, value.str_field("quote")?,
        )?;
        let mut allocations = Vec::new();
        for item in jsonutil::array(&value, "allocations")? {
            allocations.push((
                jsonutil::string(item, "strategy")?,
                jsonutil::string(item, "asset")?,
                Cash::parse(jsonutil::string(item, "amount")?.as_str())?,
            ));
        }
        let mut inventory = Vec::new();
        if let Some(items) = value.config_array("inventory")? {
            for item in items {
                inventory.push((
                    jsonutil::string(item, "strategy")?,
                    jsonutil::string(item, "asset")?,
                    Cash::parse(jsonutil::string(item, "qty")?.as_str())?,
                    Cash::parse(jsonutil::string(item, "cost")?.as_str())?,
                ));
            }
        }
        let window = value.config_object("research_window")?;
        if let Some(w)=window {w.config_fields("research_window",&["start_ns","end_ns","warmup_start_ns"])?;}
        let research_window = window.map(|w| -> Result<_> {Ok((w.int_field("start_ns")?,w.int_field("end_ns")?))}).transpose()?;
        let warmup_start_ns = window.map(|w| w.config_int("warmup_start_ns")).transpose()?.flatten();
        if research_window.is_some_and(|(start,end)| start > end || warmup_start_ns.is_some_and(|w| w > start)) {
            return Err(EconError::InvalidInput("require warmup_start_ns <= start_ns <= end_ns".into()));
        }
        let mut expected_input_hashes = std::collections::BTreeMap::new();
        for item in value.config_array("research_input")?.into_iter().flatten() {
            if let Some(hash) = item.config_str("sha256")? {
                let alias = item.config_str("alias")?.or(item.config_str("source")?)
                    .or_else(|| component_plan.is_none().then_some("dataset"))
                    .ok_or_else(|| EconError::InvalidInput("research_input SHA-256 requires a source alias".into()))?;
                if hash.len()!=64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) ||
                    !(if component_plan.is_none() {alias == "dataset"} else {historical_feeds.iter().any(|f| f.binding.alias == alias)}) ||
                    expected_input_hashes.insert(alias.to_string(), hash.to_ascii_lowercase()).is_some() {
                    return Err(EconError::InvalidInput(format!("invalid or duplicate research_input SHA-256 declaration for {alias}")));
                }
            }
        }
        let decimal = |key: &str| -> Result<Option<String>> {
            value.config_str(key)?.map(|text| {
                let v=Cash::parse(text)?;
                if !v.is_positive() {return Err(EconError::InvalidInput(format!("{key} must be positive")));}
                Ok(v.to_canonical())
            }).transpose()
        };
        if product == Product::PredictionClaim && program.rules.iter().any(|r|matches!(r.action,myrmeon_core::strategy::RuleAction::PlaceNative{..})) {
            if component_plan.is_none() || domain.str_field("venue")? != "polymarket"
                || !manifest.authorized_capabilities.iter().any(|c| c == myrmeon_core::native_order::NativeOrder::PREDICTION_REPLAY)
            {
                return Err(EconError::Unsupported("prediction PLACE_NATIVE requires explicit Backtest-only immediate replay composition"));
            }
            manifest.verify()?;
            program.verify(&manifest)?;
        }
        let declared_filters = if ["qty_step","price_tick","min_qty","max_qty","min_notional"].iter().any(|key|value.get(key).is_some()) {
            let filters=crate::market_adapter::SymbolRules {
                symbol:domain.str_field("instrument")?.to_owned(),status:"DECLARED_RESEARCH_FILTERS".into(),
                base_asset:value.str_field("base")?.to_owned(),quote_asset:value.str_field("quote")?.to_owned(),
                price_tick:decimal("price_tick")?,qty_step:decimal("qty_step")?,min_qty:decimal("min_qty")?,
                max_qty:decimal("max_qty")?,min_notional:decimal("min_notional")?,
            };
            if let (Some(min),Some(max))=(&filters.min_qty,&filters.max_qty) {
                if Cash::parse(min)? > Cash::parse(max)? {return Err(EconError::InvalidInput("min_qty exceeds max_qty".into()));}
            }
            if program.rules.iter().any(|r|matches!(r.action,myrmeon_core::strategy::RuleAction::BuyFakBudget{..} | myrmeon_core::strategy::RuleAction::PlaceNative{total_pusd:Some(_),..})) &&
                (filters.qty_step.is_some() || filters.max_qty.is_some()) {
                return Err(EconError::Unsupported("BUY_FAK_BUDGET does not support qty_step or max_qty in Replay"));
            }
            Some(filters)
        } else {None};
        let perp_margin = crate::perp_config::margin(product, &value, domain)?;
        if product == Product::Perpetual
            && domain.config_array("spot_instruments")?.is_some_and(|books| !books.is_empty())
        {
            return Err(EconError::Unsupported("perpetual replay requires a single instrument"));
        }
        if value.get("prediction_settlement").is_some() && component_plan.is_none() {
            return Err(EconError::InvalidInput("prediction settlement requires component-plan Replay".into()));
        }
        let independent_prediction_snapshots = value.config_bool("independent_prediction_snapshots")?.unwrap_or(false);
        let snapshot_projection = |feed: &HistoricalFeedConfig| {
            feed.provenance == "PENDULUMFLOW_PM_V3" && feed.rules_version == "v3-independent-book-snapshot/1"
        };
        if independent_prediction_snapshots {
            let instrument = domain.str_field("instrument")?;
            let valid_feed = historical_feeds.first().is_some_and(|feed| {
                snapshot_projection(feed)
                    && feed.format == historical_adapter::HistoricalFormat::NormalizedMarketEventJsonl
                    && feed.binding.channel == ChannelKind::BookSnapshot
                    && feed.binding.product == product
                    && feed.binding.venue.as_str() == "polymarket"
                    && feed.binding.instrument.as_str() == instrument
                    && expected_input_hashes.contains_key(feed.binding.alias.as_str())
            });
            if product != Product::PredictionClaim || component_plan.is_none()
                || value.config_str("mode")?.unwrap_or("BACKTEST") != "BACKTEST"
                || domain.str_field("venue")? != "polymarket"
                || historical_feeds.len() != 1 || source_bindings.len() != 1
                || market_event_batches.is_some() || !valid_feed
            {
                return Err(EconError::InvalidInput(
                    "independent snapshot Replay requires one checksum-pinned Polymarket book snapshot projection".into(),
                ));
            }
        } else if historical_feeds.iter().any(snapshot_projection) {
            return Err(EconError::InvalidInput(
                "independent book snapshots require independent_prediction_snapshots".into(),
            ));
        }
        let risk=value.config_object("risk")?.map(BacktestRiskConfig::from_json).transpose()?;
        if let Some(r)=&risk {
            r.validate_position_basis(product)?;
        }
        Ok(BacktestConfig {
            archive_quality_issues,
            declared_filters,
            warmup_start_ns,
            expected_input_hashes,
            research_window,
            logical_run: jsonutil::string(&value, "logical_run")?,
            timeline: jsonutil::string(&value, "timeline")?,
            dataset: match value.get("dataset") {
                Some(Json::Str(path)) => resolve_path(config_dir, path).display().to_string(),
                Some(_) => {
                    return Err(EconError::InvalidJson("dataset must be a path string".into()))
                }
                None if component_plan.is_some() => String::new(),
                None => return Err(EconError::InvalidJson("missing dataset".into())),
            },
            strategy_id,
            strategy_version: strategy
                .config_str("version")?
                .unwrap_or("1.0.0")
                .to_string(),
            manifest,
            program,
            fast_period,
            slow_period,
            component_plan,
            source_bindings,
            market_event_batches,
            historical_feeds,
            decision_triggers,
            authorized_capabilities,
            mode: Mode::parse(value.config_str("mode")?.unwrap_or("BACKTEST"))?,
            domain_id: jsonutil::string(domain, "domain_id")?,
            risk_domain: jsonutil::string(domain, "risk_domain")?,
            venue: jsonutil::string(domain, "venue")?,
            account: jsonutil::string(domain, "account")?,
            instrument: jsonutil::string(domain, "instrument")?,
            product,
            base: jsonutil::string(&value, "base")?,
            quote: jsonutil::string(&value, "quote")?,
            fee_bps: Bps::new(jsonutil::int(&value, "fee_bps")?)?,
            prediction_settlement: value.get("prediction_settlement").cloned(),
            independent_prediction_snapshots,
            spot_fees: myrmeon_core::simulation::simulated_fee_policy(product, &value)?,
            perp_margin,
            cut_deadline_ns: jsonutil::cut_deadline(&value)?,
            balances: cash_map(jsonutil::object(&value, "balances")?)?,
            allocations,
            inventory,
            send_delay_ns: value.config_integer_in("send_delay_ns", 0, i64::MAX)?.unwrap_or(0),
            fill_visibility_ns: value.config_integer_in("fill_visibility_ns", 0, i64::MAX)?.unwrap_or(0),
            max_events: usize::try_from(value.int_field("max_events")?).ok().filter(|n| *n > 0)
                .ok_or_else(|| EconError::InvalidInput("max_events must be positive".into()))?,
            runs: value.config_integer_in("runs", 1, u32::MAX as i64)?.unwrap_or(1) as u32,
            include_semantic_trace: value.config_bool("include_semantic_trace")?.unwrap_or(false),
            data_quality_policy: DataQualityPolicy::from_json(value.get("data_quality"))?,
            event_limit: value.config_integer_in("event_limit", 1, i64::MAX)?.map(usize::try_from)
                .transpose().map_err(|_| EconError::InvalidInput("event_limit exceeds platform size".into()))?,
            decision_limit: value.config_integer_in("decision_limit", 1, i64::MAX)?.map(|n| n as u64),
            fill_limit: value.config_integer_in("fill_limit", 1, i64::MAX)?.map(|n| n as u64),
            risk,
            feed_options,
        })
    }

    /// Legacy fixed-EMA config path. Kept byte-for-byte compatible: plan configs are
    /// rejected instead of being silently routed through the old engine.
    pub fn legacy_ema(&self) -> Option<(i64, i64)> {
        match (self.fast_period, self.slow_period) {
            (Some(fast), Some(slow)) if self.component_plan.is_none() => Some((fast, slow)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct DatasetRow {
    ts_ns: i64,
    bids: Vec<Level>,
    asks: Vec<Level>,
    last_price: Option<Price>,
}

fn parse_levels(value: &Json) -> Result<Vec<Level>> {
    value
        .as_array()
        .ok_or_else(|| EconError::InvalidJson("levels must be an array".into()))?
        .iter()
        .map(|level| {
            Ok(Level {
                price: Price::parse(level.str_field("price")?)?,
                qty: Qty::parse(level.str_field("qty")?)?,
            })
        })
        .collect()
}

const LEGACY_DATASET_KEYS: &[&str] = &["ts_ns", "bids", "asks", "last_price"];

fn legacy_unknown_keys(row: &Json) -> Vec<String> {
    match row {
        Json::Object(map) => map
            .keys()
            .filter(|key| !LEGACY_DATASET_KEYS.contains(&key.as_str()))
            .cloned()
            .collect(),
        _ => Vec::new(),
    }
}

/// Validates the full file and freezes only the descriptor of the selected slice.
/// The same file handle is reused for execution even if its path is replaced.
struct DecodedLegacyDataset {
    input: File,
    selected: LegacySelection,
    dataset_digest: Digest,
    input_rows_total: u64,
    skipped_blank_lines: u64,
    first_observed_ns: i64,
    last_observed_ns: i64,
    unknown_field_rows: u64,
    unknown_fields: std::collections::BTreeMap<String, u64>,
}

#[derive(Default)]
struct LegacySelection {
    bounds: Option<(i64, i64)>,
    offset: u64,
    end: u64,
    count: usize,
    digest: Option<Digest>,
    bids: Option<(u64, u64)>,
    asks: Option<(u64, u64)>,
    deltas: Option<(i64, i64)>,
}

fn observe_range<T: Copy + Ord>(bounds: &mut Option<(T, T)>, value: T) {
    *bounds = Some(bounds.map_or((value, value), |(low, high)| (low.min(value), high.max(value))));
}

impl LegacySelection {
    fn observe(&mut self, row: &DatasetRow, start: u64, end: u64) {
        let first = if let Some((first, previous)) = self.bounds {
            observe_range(&mut self.deltas, row.ts_ns.saturating_sub(previous));
            first
        } else {
            self.offset = start;
            row.ts_ns
        };
        self.bounds = Some((first, row.ts_ns));
        self.end = end;
        self.count += 1;
        observe_range(&mut self.bids, row.bids.len() as u64);
        observe_range(&mut self.asks, row.asks.len() as u64);
    }
}

fn legacy_io(error: std::io::Error) -> EconError {
    EconError::InvalidInput(format!("cannot read dataset: {error}"))
}

fn legacy_record(line: &str) -> Option<&str> {
    let record = line.strip_suffix('\n').map_or(line, |record| record.strip_suffix('\r').unwrap_or(record));
    let trimmed = record.trim();
    (!trimmed.is_empty() && !trimmed.starts_with('#')).then_some(record)
}

fn parse_legacy_row(value: &Json) -> Result<DatasetRow> {
    let ts_ns = value.int_field("ts_ns")?;
    let bids = parse_levels(value.get("bids").ok_or_else(|| EconError::InvalidJson("missing bids".into()))?)?;
    let asks = parse_levels(value.get("asks").ok_or_else(|| EconError::InvalidJson("missing asks".into()))?)?;
    let last_price = match value.get("last_price") {
        Some(Json::Str(text)) => Some(Price::parse(text)?),
        _ => None,
    };
    Ok(DatasetRow { ts_ns, bids, asks, last_price })
}

fn load_dataset(path: &Path, window: Option<(i64, i64)>) -> Result<DecodedLegacyDataset> {
    let mut reader = BufReader::new(File::open(path).map_err(legacy_io)?);
    let mut hash = Sha256::new();
    let mut selected_hash = Sha256::new();
    let mut selected = LegacySelection::default();
    let mut first_observed = None;
    let mut previous_ts = i64::MIN;
    let mut input_rows_total = 0u64;
    let mut skipped_blank_lines = 0u64;
    let mut unknown_field_rows = 0u64;
    let mut unknown_fields = std::collections::BTreeMap::new();
    let mut line = String::new();
    let mut offset = 0u64;
    loop {
        line.clear();
        let count = reader.read_line(&mut line).map_err(legacy_io)?;
        if count == 0 { break; }
        let start = offset;
        offset += count as u64;
        hash.update(line.as_bytes());
        let Some(record) = legacy_record(&line) else {
            skipped_blank_lines += 1;
            continue;
        };
        input_rows_total += 1;
        let value = Json::parse(record)?;
        let ts_ns = value.int_field("ts_ns")?;
        first_observed.get_or_insert(ts_ns);
        if ts_ns < previous_ts {
            return Err(EconError::InvalidInput("dataset timestamps are not non-decreasing".into()));
        }
        previous_ts = ts_ns;
        let row = parse_legacy_row(&value)?;
        if window.is_some_and(|(start, end)| !(start..=end).contains(&ts_ns)) {
            continue;
        }
        let extra = legacy_unknown_keys(&value);
        unknown_field_rows += u64::from(!extra.is_empty());
        for field in extra { *unknown_fields.entry(field).or_default() += 1; }
        selected.observe(&row, start, offset);
        selected_hash.update(line.as_bytes());
    }
    if selected.count > 0 {
        selected.digest = Some(Digest::from_bytes(selected_hash.finalize()));
    }
    let first_observed_ns = first_observed
        .ok_or_else(|| EconError::InvalidInput("dataset is empty".into()))?;
    Ok(DecodedLegacyDataset {
        input: reader.into_inner(),
        selected,
        dataset_digest: Digest::from_bytes(hash.finalize()),
        input_rows_total,
        skipped_blank_lines,
        first_observed_ns,
        last_observed_ns: previous_ts,
        unknown_field_rows,
        unknown_fields,
    })
}

struct LegacyRows<'a> {
    reader: BufReader<Take<&'a mut File>>,
    line: String,
    hash: Sha256,
    count: usize,
}

impl<'a> LegacyRows<'a> {
    fn new(file: &'a mut File, selection: &LegacySelection) -> Result<Self> {
        file.seek(SeekFrom::Start(selection.offset)).map_err(legacy_io)?;
        Ok(Self {
            reader: BufReader::new(file.take(selection.end - selection.offset)),
            line: String::new(), hash: Sha256::new(), count: 0,
        })
    }

    fn next_row(&mut self) -> Result<Option<DatasetRow>> {
        loop {
            self.line.clear();
            if self.reader.read_line(&mut self.line).map_err(legacy_io)? == 0 {
                return Ok(None);
            }
            if let Some(record) = legacy_record(&self.line) {
                self.hash.update(self.line.as_bytes());
                self.count += 1;
                return parse_legacy_row(&Json::parse(record)?).map(Some);
            }
        }
    }

    fn finish(mut self, selection: &LegacySelection) -> Result<()> {
        // An early event or decision limit cannot hide a changed selected suffix.
        while self.next_row()?.is_some() {}
        if self.count != selection.count || Some(Digest::from_bytes(self.hash.finalize())) != selection.digest {
            return Err(EconError::Conflict { what: "legacy dataset changed within the selected interval" });
        }
        Ok(())
    }
}

struct RunOutput {
    summary: Json,
    event_digest: String,
    ledger_digest: String,
    progress: ResearchProgress,
}

fn ledger_snapshot(core: &EconomicCore, assets: &[AssetId]) -> Result<(Json, Json)> {
    let mut strategies = Vec::new();
    let mut performance = Vec::new();
    for (id, book) in core.ledger().strategies() {
        let mut balances = Vec::new();
        for (asset, balance) in book.assets.assets() {
            let row = Json::object();
            let row = if balance.settlement_due.is_zero() {
                row
            } else {
                row.set(
                    "settlement_due",
                    Json::str(balance.settlement_due.to_canonical()),
                )
            };
            balances.push(
                row.set("asset", Json::str(asset.as_str()))
                    .set("free", Json::str(balance.free.to_canonical()))
                    .set("reserved", Json::str(balance.reserved.to_canonical())),
            );
        }
        let row = core.realized_performance(id)?;
        performance.push(row.clone());
        let row = if book.non_quote_fees.is_empty() {
            row
        } else {
            row.set(
                "non_quote_fees",
                Json::array(
                    book.non_quote_fees
                        .iter()
                        .map(|(asset, amount)| {
                            Json::object()
                                .set("asset", Json::str(asset.as_str()))
                                .set("amount", Json::str(amount.to_canonical()))
                        })
                        .collect(),
                ),
            )
        };
        strategies.push(
            row.set("balances", Json::array(balances))
                .set("lots", Json::int(book.lots.len() as i64)),
        );
    }
    let mut totals = Vec::new();
    for asset in assets {
        totals.push(
            Json::object()
                .set("asset", Json::str(asset.as_str()))
                .set("total", Json::str(core.ledger().total(asset)?.to_canonical())),
        );
    }
    Ok((Json::object()
        .set("strategies", Json::array(strategies))
        .set("totals", Json::array(totals))
        .set("seq", Json::int(core.seq() as i64))
        .set(
            "financial_revision",
            Json::int(core.financial_revision() as i64),
        ), Json::array(performance)))
}

fn run_once(
    config: &BacktestConfig,
    dataset: &mut DecodedLegacyDataset,
    data_quality: Json,
) -> Result<RunOutput> {
    let selection = &dataset.selected;
    let (first_row, last_row) = selection.bounds
        .ok_or_else(|| EconError::InvalidInput("no selected legacy dataset rows".into()))?;
    let dataset_digest = dataset.dataset_digest;
    let dataset_input_rows = dataset.input_rows_total;
    let dataset_skipped_blank_lines = dataset.skipped_blank_lines;
    let market_coverage_end_ns = dataset.last_observed_ns;
    let row_count = selection.count;
    let mut rows = LegacyRows::new(&mut dataset.input, selection)?;
    let timeline = TimelineId::new(config.timeline.clone())?;
    let clock = VirtualClock::new(timeline.clone(), first_row);
    let mut descriptor = descriptor_for(
        &config.domain_id,
        &config.risk_domain,
        Mode::Backtest,
        &config.venue,
        &config.account,
        &config.instrument,
        config.product,
        &[config.base.as_str(), config.quote.as_str()],
    )?;
    descriptor.spot_fees = config.spot_fees.clone();
    let core_config = EconomicCoreConfig {
        descriptor,
        base: AssetId::new(config.base.clone())?,
        quote: AssetId::new(config.quote.clone())?,
        fee_bps: config.fee_bps,
        limits: config
            .risk
            .as_ref()
            .map(BacktestRiskConfig::limits)
            .unwrap_or(RiskLimits {
                max_order_notional: Cash::parse("100000").unwrap(),
                min_order_notional: Cash::parse("1").unwrap(),
                max_in_flight_notional: Cash::parse("200000").unwrap(),
                max_open_orders: 16,
                max_position_notional: Cash::ZERO,
                max_account_position_notional: Cash::ZERO,
                price_band_bps: Some(Bps::ONE_HUNDRED_PERCENT),
            }),
        capital: config
            .risk
            .as_ref()
            .map(|r| r.capital.clone())
            .unwrap_or(CapitalAuthorization::fixed(Cash::parse("100000")?)),
        client_namespace: format!("bt.{}", config.logical_run),
        logical_run: LogicalRunId::new(config.logical_run.clone())?,
        next_client_ordinal: 1,
        order_deadline_ns: config.manifest.order_deadline_ns.or_else(||config.risk.as_ref().map(|r|r.order_deadline_ns)).unwrap_or(5_000_000_000),
        risk_contract_version: config.risk.as_ref().map(|r|r.risk_contract_version.clone()).unwrap_or_else(||"risk/1".into()),
    };
    let economic_settings = core_config.to_json();
    let simulation_assumptions = Json::object()
        .set("risk_limits", economic_settings.get("limits").unwrap().clone())
        .set("capital_authorization", economic_settings.get("capital").unwrap().clone())
        .set("fee_bps", Json::int(config.fee_bps.raw()))
        .set("opening_balances", Json::Object(config.balances.iter().map(|(asset, amount)|
            (asset.clone(), Json::str(amount.to_canonical()))).collect()));
    let simulation_assumptions = simulation_assumptions.set("execution_rules",config.declared_filters.as_ref().map(|r|r.to_json()).unwrap_or(Json::Null));
    let mut core = EconomicCore::new(core_config, timeline.clone())?;
    if config.product == Product::Perpetual {
        core.set_perp_margin_params(config.perp_margin)?;
    }
    for (asset, amount) in &config.balances {
        core.install_balance(&AssetId::new(asset.clone())?, *amount)?;
    }
    for (strategy, asset, amount) in &config.allocations {
        core.allocate(
            &StrategyId::new(strategy.clone())?,
            &AssetId::new(asset.clone())?,
            *amount,
        )?;
    }
    for (strategy, asset, qty, cost) in &config.inventory {
        core.allocate_inventory(
            &StrategyId::new(strategy.clone())?,
            &AssetId::new(asset.clone())?,
            *qty,
            *cost,
        )?;
    }
    let strategy = StrategyId::new(config.strategy_id.clone())?;
    let (fast_period, slow_period) = config.legacy_ema().ok_or_else(|| {
        EconError::InvalidInput("legacy EMA path requires fast_period/slow_period".into())
    })?;
    let mut engine = NativeProgramEngine::new(
        config.program.clone(),
        fast_period,
        slow_period,
    )?;
    engine.set_scope(
        VenueId::new(config.venue.clone())?,
        InstrumentId::new(config.instrument.clone())?,
    );
    engine.install(&config.manifest)?;
    let mut state = WorkerState::new("myrmeon-state/1");
    let scope = ScopeId::new(format!("{}-{}", config.venue, config.instrument))?;
    let schedule_digest = dataset_digest;
    let horizon = config.research_window.map_or(last_row, |(_, end)| end);
    let market_horizon = horizon.min(market_coverage_end_ns);
    let mut scheduler = ReplayScheduler::new(first_row, horizon, config.max_events);
    let mut venue = ReplayExecution::new(config, horizon, market_horizon, Capture::Resident)?;
    let simulation_assumptions = venue.assumptions(simulation_assumptions);
    let mut last_book_deadline: Option<i64> = None;
    let mut hasher = Sha256::new();
    let mut market_events: u64 = 0;
    let mut decisions: u64 = 0;
    let mut no_order: u64 = 0;
    let mut rejected: u64 = 0;
    let mut duplicates: u64 = 0;
    let mut rejection_codes: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    let mut orders: u64 = 0;
    scheduler.reserve_ordered_roots(row_count)?;
    let market_root = |index: usize, row: &DatasetRow| {
        let ordinal = (index + 1) as u64;
        let payload = Json::object()
            .set("kind", Json::str("MARKET"))
            .set("ts_ns", Json::int(row.ts_ns))
            .set("seq", Json::int(ordinal as i64));
        let event_id = Digest::of_json(&payload);
        ScheduledEvent::new("MARKET", row.ts_ns, Phase::Observation, 1,
            ordinal, event_id, payload, row.ts_ns, row.ts_ns)
    };
    let mut scheduled_row = rows.next_row()?;
    scheduler.schedule_ordered_root(market_root(0, scheduled_row.as_ref()
        .ok_or(EconError::Conflict { what: "missing first legacy market row" })?))?;
    let mut progress = ResearchProgress::default();
    let wall = Instant::now();
    let mut abort = None;
    while let Some(event) = scheduler.step() {
        let logical = clock.advance_to(event.key.dispatch_ns)?;
        hasher.update(&event.key.event_id.as_bytes()[..]);
        match event.kind.as_str() {
            "MARKET" => {
                if config.event_limit.is_some_and(|v|market_events>=v as u64) {
                    abort=Some(("EVENT_LIMIT",Json::object().set("processed_events",Json::int(market_events as i64))));
                    break;
                }
                let index = event.key.stable_ordinal.saturating_sub(1) as usize;
                let row = scheduled_row.take()
                    .ok_or(EconError::Conflict { what: "missing scheduled legacy market row" })?;
                if index + 1 < row_count {
                    scheduled_row = rows.next_row()?;
                    let next = scheduled_row.as_ref()
                        .ok_or(EconError::Conflict { what: "missing next legacy market row" })?;
                    scheduler.schedule_ordered_root(market_root(index + 1, next))?;
                }
                market_events += 1;
                progress.observe(config, "dataset", row.ts_ns);
                venue.book.observe(&row.bids, &row.asks)?;
                let cut = MarketCut {
                    venue: VenueId::new(config.venue.clone())?,
                    instrument: InstrumentId::new(config.instrument.clone())?,
                    cut_ref: myrmeon_core::event::ExactCutRef {
                        scope: scope.clone(), source_generation: 1, apply_sequence: (index + 1) as u64,
                        source_identity: format!("{}:{}", dataset_digest.hex(), index + 1),
                        schedule_digest, rules_version: "recorded-market/1".into(),
                        occurred_at_ns: Some(row.ts_ns), received_at_ns: row.ts_ns, available_at_ns: row.ts_ns,
                        logical_time: logical.clone(),
                        original_deadline_ns: row.ts_ns.checked_add(config.cut_deadline_ns)
                            .ok_or(EconError::Overflow("recorded execution cut deadline"))?,
                    },
                    bids: row.bids.clone(),
                    asks: row.asks.clone(),
                    last_price: row.last_price,
                };
                cut.validate()?;
                last_book_deadline = Some(cut.cut_ref.original_deadline_ns);
                hasher.update(&cut.cut_ref.digest().as_bytes()[..]);
                let account_view = plan_account_view(false, &core, &strategy, config)?;
                let trigger = TriggerKey {
                    mode: Mode::Backtest,
                    logical_run: LogicalRunId::new(config.logical_run.clone())?,
                    scope: scope.clone(),
                    schedule_digest,
                    channel: ChannelId::new("trade")?,
                    canonical_occurrence_key: format!("market:{}", index + 1),
                };
                let input = StrategyInput {
                    cut: cut.clone(),
                    trigger: trigger.clone(),
                    logical_time: logical.clone(),
                    features: myrmeon_core::strategy::compute_features(&cut, &state),
                    account: account_view,
                    // Legacy cuts carry no typed facts; the fixed EMA engine uses features.
                    events: Vec::new(),
                };
                let draft = engine.on_event(&mut state, &input, &clock)?;
                if config.is_warmup(logical.ticks_ns) { continue; }
                let decision_key = DecisionKey {
                    strategy_id: strategy.clone(),
                    strategy_version: config.manifest.strategy_version.clone(),
                    trigger_digest: trigger.digest(),
                    predecessor_revision: account_view.economic_revision,
                    decision_slot: DecisionSlot(1),
                };
                let proposal = DecisionProposal {
            position_guard: draft.position_guard.clone(),
                    perp_options: Vec::new(),
                    decision_key,
                    trigger_key: trigger,
                    cut_ref: cut.cut_ref.clone(),
                    predecessor_revision: account_view.economic_revision,
                    state_before_ref: draft.state_before,
                    proposed_state_after_ref: draft.state_after,
                    dependencies: Vec::new(),
                    actions: draft.actions.clone(),
                    strategy_instance: strategy.clone(),
                    logical_run: LogicalRunId::new(config.logical_run.clone())?,
                    auth_generation: 1,
                };
                let receipt = core.admit(
                    &proposal,
                    &logical,
                    &MonoTime::new("replay", logical.ticks_ns),
                    row.last_price.or_else(|| row.bids.first().map(|l| l.price)),
                )?;
                match &receipt.disposition {
                    myrmeon_core::event::Disposition::Accepted => {
                        if receipt.order_refs.is_empty() {
                            no_order += 1;
                        } else {
                            decisions += 1;
                        }
                    }
                    myrmeon_core::event::Disposition::NoOrder => no_order += 1,
                    myrmeon_core::event::Disposition::Rejected { code } => {
                        rejected += 1;
                        *rejection_codes.entry(code.clone()).or_insert(0) += 1;
                    }
                    myrmeon_core::event::Disposition::Duplicate => duplicates += 1,
                    myrmeon_core::event::Disposition::Conflict { code } => {
                        rejected += 1;
                        *rejection_codes.entry(format!("CONFLICT_{code}")).or_insert(0) += 1;
                    }
                }
                engine.on_decision_receipt(&mut state, &receipt);
                for domain_event in core.drain_events() {
                    hasher.update(&domain_event.to_json().canonical_bytes());
                }
                orders += receipt.order_refs.len() as u64;
                venue.admit(&mut scheduler, &event, &receipt, true)?;
                if config.decision_limit.is_some_and(|n|decisions>=n) {
                    abort=Some(("DECISION_LIMIT",Json::object().set("accepted_decisions",Json::int(decisions as i64))));
                    break;
                }
            }
            _ => {
                let book_available = last_book_deadline.is_some_and(|until| logical.ticks_ns <= until);
                venue.dispatch(&mut scheduler, &event, &logical, &mut core, book_available, |order|{
                    match &config.declared_filters { Some(filters)=>filters.order_violation(order.price,order.qty),None=>Ok(None) }
                })?;
                // The legacy book schema contains no independent perpetual mark.
                venue.check_margin(None, logical.ticks_ns)?;
                if let Some(detail) = venue.fill_limit_detail(market_events) {
                    abort = Some(("FILL_LIMIT", detail));
                    break;
                }
                for domain_event in core.drain_events() {
                    hasher.update(&domain_event.to_json().canonical_bytes());
                }
            }
        }
    }
    for domain_event in core.drain_events() {
        hasher.update(&domain_event.to_json().canonical_bytes());
    }
    rows.finish(selection)?;
    let order_log = venue.order_log(&core).collect::<Result<Vec<_>>>()?;
    let execution_summary = venue.summary(&core);
    let data_quality = if abort.is_none() && venue.economic_path_verified() { data_quality } else {
        data_quality.set("result_may_be_presented_as_complete", Json::Bool(false))
    };
    let fills = venue.fills;
    let fill_qty = venue.quantity;
    let fees = venue.fees;
    let fill_log = venue.fill_log.finish()?.into_memory();
    let (ledger, realized_pnl) = ledger_snapshot(&core, &[AssetId::new(config.base.clone())?, AssetId::new(config.quote.clone())?])?;
    let ledger_digest = Digest::of_json(&ledger).hex();
    let event_digest = myrmeon_core::sha256::hex(&{ let h = hasher; h.finalize() });
    let wall_ns = wall.elapsed().as_nanos().min(i64::MAX as u128) as i64;
    let economic_performance = Json::object()
        .set("measured_over", Json::str("RECORDED_VISIBLE_INPUT_ONLY"))
        .set("strategy_id", Json::str(config.strategy_id.clone()))
        .set("market_events", Json::int(market_events as i64))
        .set("decisions", Json::int(decisions as i64))
        .set("no_order", Json::int(no_order as i64))
        .set("rejected", Json::int(rejected as i64))
        .set("duplicates", Json::int(duplicates as i64))
        .set("orders", Json::int(orders as i64))
        .set("fills", Json::int(fills as i64))
        .set("filled_qty", Json::str(fill_qty.to_canonical()))
        .set(
            "fee_asset",
            Json::str(
                if config.spot_fees == myrmeon_core::event::SpotFeePolicy::Base {
                    &config.base
                } else {
                    &config.quote
                },
            ),
        )
        .set("fees", Json::str(fees.to_canonical()))
        .set("realized_pnl", realized_pnl)
        .set("ledger_digest", Json::str(ledger_digest.clone()));
    let capabilities = capability_sections(economic_performance, wall_ns, market_events);
    let summary = Json::object()
        .set("mode", Json::str("BACKTEST"))
        .set("execution_model", Json::str(execution::MODEL))
        .set("execution_summary", execution_summary)
        .set("liquidity_model", Json::str(LIQUIDITY_MODEL))
        .set("logical_run", Json::str(config.logical_run.clone()))
        .set("timeline", Json::str(config.timeline.clone()))
        .set("dataset_digest", Json::str(dataset_digest.hex()))
        .set("strategy_id", Json::str(config.strategy_id.clone()))
        .set("strategy_version", Json::str(config.manifest.strategy_version.clone()))
        .set("manifest_digest", Json::str(config.manifest.digest().hex()))
        .set("program_digest", Json::str(config.program.digest().hex()))
        .set("market_events", Json::int(market_events as i64))
        .set("decisions", Json::int(decisions as i64))
        .set("no_order", Json::int(no_order as i64))
        .set("rejected", Json::int(rejected as i64))
        .set(
            "rejection_codes",
            Json::Object(
                rejection_codes
                    .iter()
                    .map(|(k, v)| (k.clone(), Json::int(*v as i64)))
                    .collect(),
            ),
        )
        .set("duplicates", Json::int(duplicates as i64))
        .set("orders", Json::int(orders as i64))
        .set("fills", Json::int(fills as i64))
        .set("filled_qty", Json::str(fill_qty.to_canonical()))
        .set("fee_asset", Json::str(if config.spot_fees == myrmeon_core::event::SpotFeePolicy::Base { &config.base } else { &config.quote }))
        .set("fees", Json::str(fees.to_canonical()))
        .set("event_stream_digest", Json::str(event_digest.clone()))
        .set("ledger_digest", Json::str(ledger_digest.clone()))
        .set("state_digest", Json::str(state.digest().hex()))
        .set("simulation_assumptions", simulation_assumptions)
        .set("data_quality", data_quality)
        .set("capabilities", capabilities)
        .set(
            "outcome",
            match abort {
                Some((reason, detail)) => outcome_json("ABORTED", reason, detail),
                None => outcome_json("COMPLETE", "NONE", Json::object()
                    .set("dataset_rows", Json::int(row_count as i64))
                    .set("processed_events", Json::int(market_events as i64))),
            },
        )
        .set(
            "input",
            Json::object()
                .set("dataset_rows", Json::int(row_count as i64))
                .set("dataset_rows_total", Json::int(dataset_input_rows as i64))
                .set(
                    "skipped_blank_lines",
                    Json::int(dataset_skipped_blank_lines as i64),
                )
                .set("processed_events", Json::int(market_events as i64))
                .set(
                    "accounting",
                    Json::str(
                        "Selected market rows are delivered in recorded availability order until the run ends.",
                    ),
                ),
        )
        .set("ledger", ledger)
        .set("orders_log", Json::array(order_log))
        .set("fills_log", Json::array(fill_log))
        .set("wall_ns", Json::int(wall_ns))
        .set(
            "virtual_span_ns",
            Json::int(
                last_row - first_row,
            ),
        );
    Ok(RunOutput {
        summary,
        event_digest,
        ledger_digest,
        progress,
    })
}

// ---------------------------------------------------------------------------
// MC-W4 component-plan replay path
//
// The plan path below is the production replay driver for component-plan strategies.
// It uses the SAME `CalculationPlan`/`CompiledPlan` (inside `ComponentPlanEngine`),
// static `builtins::registry()`, `StrategyEngine` and `EconomicCore` as Paper/Live; only
// the recorded data source (historical adapter) and the execution model differ.
// No indicator, strategy, IR or financial logic is implemented in this file.
// ---------------------------------------------------------------------------

/// Execution model of a plan replay. Cross-mode equivalence compares component values,
/// intents and economic admission while execution results are allowed to differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanExecutionModel {
    /// IOC matched at its scheduled arrival against fresh, already visible book depth.
    SimulatedIoc,
    /// Admission path only; no venue matching. Used by the cross-mode equivalence harness
    /// because MC-04 requires equal feature/intent/economic semantics, not equal fills.
    NoExecution,
}

/// Driver/session boundary difference between Backtest and the in-process Paper-style path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanDriverBoundary {
    /// Backtest: one continuous in-process engine lifetime.
    Backtest,
    /// Paper-style: the same engine state is snapshotted and restored across steps
    /// (session persistence / restart boundary). Semantics must be identical.
    PaperPersisted,
}

/// MC-W4 semantic trace used to prove cross-mode equivalence without comparing execution.
#[derive(Debug, Clone)]
pub struct PlanSemanticSummary {
    /// Digest of the ordered component-value trace (per visible event).
    pub component_digest: String,
    /// Digest of the ordered decision-intent trace (actions per triggered event).
    pub intent_digest: String,
    /// Digest of the ordered economic-admission trace (disposition + revisions).
    pub economic_digest: String,
    pub component_trace: Vec<Json>,
    pub intent_trace: Vec<Json>,
    pub economic_trace: Vec<Json>,
    pub component_values: Json,
    pub component_calls: Json,
    pub report: Json,
}

fn plan_account_view(
    economic: bool,
    core: &EconomicCore,
    strategy: &StrategyId,
    config: &BacktestConfig,
) -> Result<AccountView> {
    let book = core.ledger().strategy(strategy);
    let quote_asset = AssetId::new(config.quote.clone())?;
    let base_asset = AssetId::new(config.base.clone())?;
    let position = core.strategy_position(strategy, &InstrumentId::new(&config.instrument)?);
    Ok(AccountView {
        economic: if economic {
            let instrument = InstrumentId::new(&config.instrument)?;
            position.and_then(|p|myrmeon_core::strategy::EconomicInputs::capture(core,strategy,&instrument,&quote_asset,p))
        } else { None },
        cash_free: book
            .map(|b| b.assets.balance(&quote_asset).free.raw())
            .unwrap_or(0),
        base_free: book
            .map(|b| b.assets.balance(&base_asset).free.raw())
            .unwrap_or(0),
        position: position.map_or(0, |(settled, _)| settled.raw()),
        projected_position: position.and_then(|(_, q)| q).map(Cash::raw),
        economic_revision: core.financial_revision(),
    })
}

fn plan_component_values(engine: &ComponentPlanEngine) -> Json {
    let mut values = Vec::new();
    for (instance, value) in engine.values() {
        values.push(
            Json::object()
                .set("instance_id", Json::str(instance.clone()))
                .set("value", value.to_json()),
        );
    }
    Json::array(values)
}

fn plan_component_calls(
    engine: &ComponentPlanEngine,
    plan: &CalculationPlan,
    registry: &myrmeon_core::component::ComponentRegistry,
) -> Json {
    let mut instances = Vec::new();
    for instance in &plan.instances {
        instances.push(
            Json::object()
                .set("instance_id", Json::str(instance.instance_id.clone()))
                .set("output_unit", engine.instance_unit(&instance.instance_id)
                    .map(|unit| Json::str(unit.as_str())).unwrap_or(Json::Null))
                .set(
                    "component_id",
                    Json::str(format!(
                        "{}@{}",
                        instance.component_id, instance.semantic_version
                    )),
                )
                .set(
                    "calls",
                    Json::int(engine.component_calls(&instance.instance_id) as i64),
                ),
        );
    }
    let selected: std::collections::BTreeSet<(String, String)> = plan
        .instances
        .iter()
        .map(|instance| (instance.component_id.clone(), instance.semantic_version.clone()))
        .collect();
    let registry_components: Vec<Json> = registry
        .descriptors()
        .iter()
        .map(|descriptor| {
            Json::object()
                .set(
                    "component_id",
                    Json::str(format!(
                        "{}@{}",
                        descriptor.component_id, descriptor.semantic_version
                    )),
                )
                .set(
                    "selected",
                    Json::Bool(selected.contains(&(
                        descriptor.component_id.clone(),
                        descriptor.semantic_version.clone(),
                    ))),
                )
        })
        .collect();
    Json::object()
        .set("instances", Json::array(instances))
        .set(
            "total_component_calls",
            Json::int(engine.total_component_calls() as i64),
        )
        .set("plan_updates", Json::int(engine.updates() as i64))
        .set("registry_components", Json::array(registry_components))
        .set(
            "unselected_component_calls",
            Json::int(
                engine
                    .total_component_calls()
                    .saturating_sub(
                        plan.instances
                            .iter()
                            .map(|instance| engine.component_calls(&instance.instance_id))
                            .sum::<u64>(),
                    ) as i64,
            ),
        )
}

fn replay_violation(rules: Option<&crate::market_adapter::SymbolRules>, order: &myrmeon_core::event::ApprovedOrderRef) -> Result<Option<&'static str>> {
    match rules {
        Some(rules) if order.product == Product::PredictionClaim && order.buy_budget.is_some() => {
            let budget = order.buy_budget.unwrap();
            let principal = match rules.price_tick.as_deref() {
                Some(raw) => {
                    let tick = Price::parse(raw)?;
                    if tick.raw() <= 0 || order.price.raw() % tick.raw() != 0 {
                        return Ok(Some("PRICE_TICK"));
                    }
                    match budget.on_prediction_grid(order.price, tick) {
                        Ok(b) => b.max_principal,
                        Err(_) => return Ok(Some("PREDICTION_BUDGET_GRID")),
                    }
                }
                None => budget.max_principal,
            };
            let minimum = rules.min_notional.as_deref().map(Cash::parse).transpose()?;
            if minimum.is_some_and(|min| principal < min) {
                return Ok(Some("MINIMUM_NOTIONAL"));
            }
            // Submitted size at the limit, before improvement or partial execution.
            let units = myrmeon_core::fixed::scale_ratio(Cash::from_raw(principal.raw() / 100),
                myrmeon_core::fixed::SCALE, i128::from(order.price.raw()), false)?.raw();
            let mut share_rules = rules.clone();
            share_rules.min_notional = None;
            share_rules.order_violation(order.price, Qty::from_raw(u64::try_from(units.saturating_mul(100)).unwrap_or(u64::MAX)))
        }
        Some(rules) => rules.order_violation(order.price, order.qty),
        None => Ok(None),
    }
}

fn plan_disposition_tag(receipt: &myrmeon_core::event::DecisionReceipt) -> String {
    use myrmeon_core::event::Disposition;
    match &receipt.disposition {
        Disposition::Accepted => {
            if receipt.order_refs.is_empty() {
                "ACCEPTED_NO_ORDER".to_string()
            } else {
                "ACCEPTED_ORDERS".to_string()
            }
        }
        Disposition::NoOrder => "NO_ORDER".to_string(),
        Disposition::Rejected { code } => format!("REJECTED:{code}"),
        Disposition::Duplicate => "DUPLICATE".to_string(),
        Disposition::Conflict { code } => format!("CONFLICT:{code}"),
    }
}

fn plan_actions_json(actions: &[myrmeon_core::event::Action]) -> Json {
    Json::array(actions.iter().map(|action| action.to_json()).collect())
}

// ---------------------------------------------------------------------------
// Shared result semantics: data-quality acceptance, execution-independent semantic
// projection, outcome status and capability separation.
// ---------------------------------------------------------------------------

/// Execution- and identity-independent projection of one component value.
///
/// Kept: state / unit / exact numeric / reason (the semantic value).
/// Removed: `cut_digest`, `source_versions`, `available_at_ns` (transport identity and
/// wall-clock position, which legitimately differ between Paper and Backtest).
pub fn project_component_value(value: &Json) -> Json {
    Json::object()
        .set(
            "state",
            Json::str(value.get("state").and_then(Json::as_str).unwrap_or("")),
        )
        .set(
            "numeric",
            match value.get("numeric") {
                Some(Json::Str(text)) => Json::str(text.clone()),
                _ => Json::Null,
            },
        )
        .set(
            "unit",
            Json::str(value.get("unit").and_then(Json::as_str).unwrap_or("")),
        )
        .set(
            "reason",
            Json::str(value.get("reason").and_then(Json::as_str).unwrap_or("")),
        )
}

/// Projection of one step's component output set (stable instance-id order).
pub fn project_component_step(values: &[Json]) -> Json {
    let mut projected: Vec<Json> = values
        .iter()
        .map(|item| {
            Json::object()
                .set(
                    "instance_id",
                    Json::str(item.get("instance_id").and_then(Json::as_str).unwrap_or("")),
                )
                .set(
                    "value",
                    project_component_value(item.get("value").unwrap_or(&Json::Null)),
                )
        })
        .collect();
    projected.sort_by(|left, right| {
        left.get("instance_id")
            .and_then(Json::as_str)
            .unwrap_or("")
            .cmp(right.get("instance_id").and_then(Json::as_str).unwrap_or(""))
    });
    Json::array(projected)
}

fn project_action(action: &Json, include_qty: bool) -> Json {
    match action {
        Json::Object(map) => {
            let mut projected = std::collections::BTreeMap::new();
            for (key, value) in map {
                if !include_qty && key == "qty" {
                    continue;
                }
                projected.insert(key.clone(), value.clone());
            }
            Json::Object(projected)
        }
        other => other.clone(),
    }
}

/// Execution-independent decision-intent projection. `include_qty=true` keeps the
/// account/execution-derived order quantity (equal only when execution realized the same
/// fills); the default projection keeps kind/side/venue/instrument/product/price.
pub fn project_intent(decision: bool, actions: &[Json], include_qty: bool) -> Json {
    Json::object()
        .set("decision", Json::Bool(decision))
        .set(
            "actions",
            Json::array(
                actions
                    .iter()
                    .map(|action| project_action(action, include_qty))
                    .collect(),
            ),
        )
}

/// Canonical admission-semantics class. Replay tags are `ACCEPTED_ORDERS`,
/// `ACCEPTED_NO_ORDER`, `NO_ORDER`, `REJECTED:<code>`, `DUPLICATE`, `CONFLICT:<code>`.
pub fn admission_class_of_tag(tag: &str) -> String {
    match tag.split_once(':') {
        Some((class, code)) => format!("{class}:{code}"),
        None => tag.to_string(),
    }
}

/// Canonical admission-semantics class from the Paper worker receipt disposition JSON.
pub fn admission_class_of_receipt(disposition: &Json, order_count: u64) -> String {
    let kind = disposition
        .get("disposition")
        .and_then(Json::as_str)
        .unwrap_or("UNKNOWN");
    let code = disposition.get("code").and_then(Json::as_str).unwrap_or("");
    match kind {
        "ACCEPTED" => {
            if order_count > 0 {
                "ACCEPTED_ORDERS".to_string()
            } else {
                "ACCEPTED_NO_ORDER".to_string()
            }
        }
        "NO_ORDER" => "NO_ORDER".to_string(),
        "REJECTED" => format!("REJECTED:{code}"),
        "DUPLICATE" => "DUPLICATE".to_string(),
        "CONFLICT" => format!("CONFLICT:{code}"),
        other => other.to_string(),
    }
}

/// Execution-independent admission projection step.
pub fn project_admission(class: &str, order_count: u64) -> Json {
    Json::object()
        .set("class", Json::str(class.to_string()))
        .set("orders", Json::int(order_count as i64))
}

/// Hash the exact canonical JSON array, one row at a time. This is the existing
/// identity contract (including the brackets and commas), not a new digest scheme.
struct TraceDigest {
    hasher: myrmeon_core::sha256::Sha256,
    count: usize,
}
impl TraceDigest {
    fn new() -> Self {
        let mut hasher = myrmeon_core::sha256::Sha256::new();
        hasher.update(b"[");
        Self { hasher, count: 0 }
    }
    fn push(&mut self, item: &Json) {
        if self.count != 0 { self.hasher.update(b","); }
        self.hasher.update(&item.canonical_bytes());
        self.count += 1;
    }
    fn finish(mut self) -> String {
        self.hasher.update(b"]");
        Digest::from_bytes(self.hasher.finalize()).hex()
    }
}

struct TraceRows {
    digest: TraceDigest,
    rows: Rows,
}
impl TraceRows {
    fn new(capture: Capture) -> Self { Self { digest: TraceDigest::new(), rows: Rows::new(capture) } }
    fn push(&mut self, row: Json) -> Result<()> {
        self.digest.push(&row);
        self.rows.push(row)
    }
    fn finish(self) -> Result<(String, Array)> { Ok((self.digest.finish(), self.rows.finish()?)) }
}

pub fn semantic_digest(items: &[Json]) -> String {
    let mut digest = TraceDigest::new();
    for item in items { digest.push(item); }
    digest.finish()
}

/// Plan warm-up/short-history accounting.
///
/// A component that never reached readiness may lack warmup. A component can also
/// lose a valid value later because an input or the book depth no longer qualifies.
fn plan_readiness_issues(
    plan: &CalculationPlan,
    engine: &ComponentPlanEngine,
    stream: &HistoricalEventStream,
    reached_ready: &std::collections::BTreeSet<String>,
    first_invalid: &std::collections::BTreeMap<String, ComponentValue>,
) -> Vec<Json> {
    let counts = stream.event_counts_by_channel();
    let mut issues = Vec::new();
    for instance in &plan.instances {
        if let Some(value) = first_invalid.get(&instance.instance_id) {
            issues.push(
                Json::object()
                    .set("code", Json::str("COMPONENT_INVALID"))
                    .set("instance_id", Json::str(&instance.instance_id))
                    .set("component", Json::str(format!("{}@{}", instance.component_id, instance.semantic_version)))
                    .set("first_invalid_available_at_ns", Json::int(value.available_at_ns))
                    .set("event_digest", Json::str(value.cut_digest.hex()))
                    .set("reason", Json::str(&value.reason)),
            );
            continue;
        }
        if reached_ready.contains(&instance.instance_id) { continue; }
        let Some(value) = engine.values().get(&instance.instance_id) else {
            issues.push(
                Json::object()
                    .set("code", Json::str("SHORT_HISTORY"))
                    .set("instance_id", Json::str(instance.instance_id.clone()))
                    .set(
                        "component",
                        Json::str(format!(
                            "{}@{}",
                            instance.component_id, instance.semantic_version
                        )),
                    )
                    .set("state", Json::str("ABSENT"))
                    .set("visible_events", Json::int(stream.len() as i64))
                    .set(
                        "detail",
                        Json::str(
                            "the declared component was never updated by the visible recorded input",
                        ),
                    ),
            );
            continue;
        };
        if value.is_ready() {
            continue;
        }
        let channel_counts: Json = Json::Object(
            counts
                .iter()
                .map(|(channel, count)| (channel.clone(), Json::int(*count as i64)))
                .collect(),
        );
        issues.push(
            Json::object()
                .set("code", Json::str("SHORT_HISTORY"))
                .set("instance_id", Json::str(instance.instance_id.clone()))
                .set(
                    "component",
                    Json::str(format!(
                        "{}@{}",
                        instance.component_id, instance.semantic_version
                    )),
                )
                .set("state", Json::str(value.state.as_str()))
                .set("reason", Json::str(value.reason.clone()))
                .set("visible_events", Json::int(stream.len() as i64))
                .set("visible_events_by_channel", channel_counts)
                .set(
                    "detail",
                    Json::str(
                        "the declared component never reached READY over the visible recorded input (warm-up cannot complete)",
                    ),
                ),
        );
    }
    issues
}

/// Validate the recorded input against the explicit acceptance policy and build the
/// result `data_quality` block. Refuses (fail closed, no result) when defects are present
/// and the Agent did not accept them.
fn finalize_data_quality(config: &BacktestConfig, quality: &DataQualityReport) -> Result<Json> {
    let mut quality=quality.clone();
    quality.stream_issues.extend(config.archive_quality_issues.iter().cloned());
    let quality=&quality;
    let unaccepted = config.data_quality_policy.unaccepted(quality);
    if !unaccepted.is_empty() {
        let issues = Json::array(quality.issues());
        let rendered = issues.canonical_string();
        let rendered = if rendered.len() > 2400 {
            format!("{}...", rendered.chars().take(2400).collect::<String>())
        } else {
            rendered
        };
        return Err(EconError::InvalidInput(format!(
            "DATA_QUALITY_NOT_ACCEPTED: incomplete recorded input is not accepted by the configured data_quality policy (unaccepted issues: {}). issues: {rendered}",
            unaccepted.join(",")
        )));
    }
    let acceptance = config.data_quality_policy.acceptance_json(quality);
    let mut block = quality.to_json();
    block = block.set("acceptance", acceptance);
    block = block.set(
        "result_may_be_presented_as_complete",
        Json::Bool(quality.is_complete()),
    );
    Ok(block)
}

/// Build the data-quality report for the legacy dataset path (no declared cadence
/// expectation exists, so no gap claim is made in either direction).
fn legacy_data_quality(
    config: &BacktestConfig,
    dataset: &DecodedLegacyDataset,
) -> DataQualityReport {
    let selection = &dataset.selected;
    let (first, last) = selection.bounds.unwrap_or_default();
    let (min_bid_depth, max_bid_depth) = selection.bids.unwrap_or_default();
    let (min_ask_depth, max_ask_depth) = selection.asks.unwrap_or_default();
    let (min_delta, max_delta) = selection.deltas.unwrap_or_default();
    let row_count = selection.count as u64;
    let source = crate::historical_adapter::SourceDataQuality {
        alias: "dataset".to_string(),
        channel: "LEGACY_BOOK".to_string(),
        format: "BACKTEST_DATASET_JSONL".to_string(),
        path: config.dataset.clone(),
        input_sha256: dataset.dataset_digest.hex(),
        input_rows_total: row_count,
        consumed_events: row_count,
        skipped_blank_lines: dataset.skipped_blank_lines,
        unknown_field_rows: dataset.unknown_field_rows,
        unknown_fields: dataset.unknown_fields.clone(),
        quality_complete: row_count,
        required_depth: 0,
        min_bid_depth,
        max_bid_depth,
        min_ask_depth,
        max_ask_depth,
        first_available_at_ns: first,
        last_available_at_ns: last,
        recorded_first_available_at_ns: first,
        expected_interval_ns: None,
        min_timestamp_delta_ns: min_delta,
        max_timestamp_delta_ns: max_delta,
        ..crate::historical_adapter::SourceDataQuality::default()
    };
    let mut issues = Vec::new();
    // Warm-up accounting: the fixed dual-EMA engine needs at least `slow_period` samples
    // before its slow EMA is meaningful. Short history is reported, never hidden.
    if let Some((fast, slow)) = config.legacy_ema() {
        let required = fast.max(slow).max(0) as u64;
        if required > 0 && row_count < required {
            issues.push(
                Json::object()
                    .set("code", Json::str("SHORT_HISTORY"))
                    .set("instance_id", Json::str("legacy-ema"))
                    .set("required_samples", Json::int(required as i64))
                    .set("available_samples", Json::int(row_count as i64))
                    .set(
                        "detail",
                        Json::str("dataset is shorter than the fixed EMA warm-up window"),
                    ),
            );
        }
    }
    DataQualityReport {
        sources: vec![source],
        stream_issues: issues,
        accounting: Json::object()
            .set("input_rows_total", Json::int(dataset.input_rows_total as i64))
            .set("consumed_events", Json::int(row_count as i64))
            .set("visible_events", Json::int(row_count as i64))
            .set(
                "proof",
                Json::str(
                    "every decoded dataset row is consumed by the legacy scheduler exactly once; no period is filtered, sub-sampled or deleted",
                ),
            ),
    }
}

/// Result outcome status. Early termination / resource caps are ABORTED, never success.
fn outcome_json(status: &str, reason: &str, detail: Json) -> Json {
    Json::object()
        .set("status", Json::str(status))
        .set("reason", Json::str(reason))
        .set("aborted", Json::Bool(status == "ABORTED"))
        .set("detail", detail)
}

/// Strategy economic performance and real-time capability are reported separately: a
/// virtual-time replay may spend arbitrary computation between logical events, so it can
/// never be evidence of live throughput/latency capability.
fn capability_sections(economic: Json, wall_ns: i64, market_events: u64) -> Json {
    let events_per_second = if wall_ns > 0 {
        (market_events as i128 * 1_000_000_000i128) / wall_ns as i128
    } else {
        0
    };
    Json::object()
        .set("economic_performance", economic)
        .set(
            "real_time_capability",
            Json::object()
                .set("evidence", Json::str("NONE"))
                .set("virtual_time", Json::Bool(true))
                .set("live_throughput_evidence", Json::Bool(false))
                .set(
                    "computation",
                    Json::object()
                        .set("wall_ns", Json::int(wall_ns))
                        .set(
                            "market_events_per_wall_second",
                            Json::int(events_per_second.min(i64::MAX as i128) as i64),
                        )
                        .set(
                            "note",
                            Json::str(
                                "engine computation cost on a virtual clock only; not network, venue round-trip or live strategy latency",
                            ),
                        ),
                )
                .set(
                    "note",
                    Json::str(
                        "Backtest/replay uses virtual time and may compute arbitrarily between logical events. This report says nothing about whether the same strategy keeps up live; real-time capability must be measured on the real Paper/Live process chain.",
                    ),
                ),
        )
}

/// Only the last genuinely published execution BOOK may price a decision. The
/// ReplayStep of a Trade/Quote is a trigger/feature view, not a new book publication.
fn decision_execution_book<'a>(
    latest: &'a Option<(MarketCut, i64)>, driver: &ReplayDriver, product: Product, time: &LogicalTime,
) -> Option<&'a MarketCut> {
    latest.as_ref().filter(|(book, _)| driver.has_visible_book(book, product)
        && crate::protocol::execution_cut_visible_at(&book.cut_ref, time)).map(|(book, _)| book)
}

// Preserve the independent research matching constraint: simulated arrivals need
// fresh liquidity, not just a valid decision-time price. The source freshness bound
// continues to apply here (see replay_scheduled_execution regression).
fn fresh_execution_book<'a>(
    latest: &'a Option<(MarketCut, i64)>, driver: &ReplayDriver, product: Product, time: &LogicalTime,
) -> Option<&'a MarketCut> {
    let book = decision_execution_book(latest, driver, product, time)?;
    let freshness = latest.as_ref()?.1;
    time.ticks_ns.checked_sub(book.cut_ref.available_at_ns)
        .filter(|age| (0..=freshness).contains(age)).map(|_| book)
}

fn fresh_mark(latest: Option<(Price, i64, i64)>, at_ns: i64) -> Option<(Price, i64)> {
    latest.filter(|(_, visible, freshness)| at_ns.checked_sub(*visible)
        .is_some_and(|age| (0..=*freshness).contains(&age))).map(|(price, visible, _)| (price, visible))
}

fn valuation_price(product: Product, mark: Option<(Price, i64)>, book: Option<&MarketCut>) -> Option<Price> {
    match product {
        Product::Perpetual => mark.map(|(price, _)| price),
        _ => book.and_then(|cut| cut.bids.first()).map(|level| level.price),
    }
}

/// Run one component-plan replay through the shared plan/engine/core path.
pub fn run_plan(
    config: &BacktestConfig,
    mode: Mode,
    execution: PlanExecutionModel,
    boundary: PlanDriverBoundary,
) -> Result<PlanSemanticSummary> {
    // The public analysis/test API explicitly exposes traces even when the report
    // omits them. Preserve that contract; CLI reports do not need these vectors.
    Ok(run_plan_inner(config, mode, execution, boundary, true, Capture::Resident,None)?.0)
}

fn run_plan_inner(
    config: &BacktestConfig, mode: Mode, execution: PlanExecutionModel,
    boundary: PlanDriverBoundary,
    retain_summary_trace: bool,
    capture: Capture,
    callback: Option<myrmeon_core::strategy::custom::External>,
) -> Result<(PlanSemanticSummary, Spills)> {
    if callback.is_some()!=config.program.requires_external_strategy()
        || callback.is_some() && (mode!=Mode::Backtest || boundary!=PlanDriverBoundary::Backtest) {
        return Err(EconError::Unsupported("Python strategies require an explicit offline replay driver"));
    }
    let project_prediction = config.manifest.authorized_capabilities.iter()
        .any(|c| c == myrmeon_core::native_order::NativeOrder::PREDICTION_REPLAY);
    if project_prediction && (mode != Mode::Backtest || execution != PlanExecutionModel::SimulatedIoc
        || boundary != PlanDriverBoundary::Backtest || config.product != Product::PredictionClaim
        || config.venue != "polymarket") {
        return Err(EconError::Unsupported("prediction projection is restricted to Backtest matching"));
    }
    let mut settlement_at = None;
    if let Some(settlement) = &config.prediction_settlement {
        if mode == Mode::Paper {
            // A historical Backtest observation has no outcome identity. Never
            // reinterpret it as a PAPER instruction when the user changes mode.
            settlement.config_fields("prediction_settlement", &["available_at_ns", "payout_per_share", "evidence", "instrument"])?;
            if config.mode != Mode::Paper || boundary != PlanDriverBoundary::PaperPersisted
                || execution != PlanExecutionModel::SimulatedIoc || config.venue != "polymarket"
                || config.quote != "pUSD" || config.base != config.instrument
                || settlement.config_str("instrument")? != Some(config.instrument.as_str())
            {
                return Err(EconError::InvalidInput("prediction settlement requires explicit evidence for the exact PAPER Replay outcome".into()));
            }
        } else {
            settlement.config_fields("prediction_settlement", &["available_at_ns", "payout_per_share", "evidence"])?;
        }
        let payout = Cash::parse(settlement.str_field("payout_per_share")?)?;
        if !matches!(mode, Mode::Backtest | Mode::Paper) || config.product != Product::PredictionClaim
            || config.research_window.map(|(_, end)| end) != Some(settlement.int_field("available_at_ns")?)
            || payout.is_negative() || payout.raw() > myrmeon_core::fixed::SCALE
            || settlement.str_field("evidence")?.trim().is_empty()
        {
            return Err(EconError::InvalidInput("prediction settlement requires explicit evidence and a 0–1 payout visible at the Replay window end".into()));
        }
        settlement_at = Some(settlement.int_field("available_at_ns")?);
    }
    let trace_capture = if retain_summary_trace || config.include_semantic_trace { capture } else { Capture::Discard };
    let plan = config
        .component_plan
        .clone()
        .ok_or_else(|| EconError::InvalidInput("component_plan is not configured".into()))?;
    let timeline = TimelineId::new(config.timeline.clone())?;
    let mut feed_options = config.feed_options.clone();
    if let Some((start, end)) = config.research_window {
        for options in feed_options.values_mut() {
            if options.archive_visibility_delay_ns.is_some() && options.logical_time_origin_ns.is_none() {
                options.archive_visibility_window = Some((config.warmup_start_ns.unwrap_or(start), end));
            }
        }
    }
    let input_window = config.research_window.map(|(start, end)| (config.warmup_start_ns.unwrap_or(start), end));
    let mut stream = HistoricalEventStream::load_component(
        &config
            .historical_feeds
            .iter()
            .enumerate()
            .map(|(rank, feed)| HistoricalSource {
                feed: feed.clone(),
                source_rank: rank.min(u16::MAX as usize) as u16,
            })
            .collect::<Vec<_>>(),
        &timeline,
        &feed_options,
        input_window,
    )?;
    let horizon = config.research_window.map_or(stream.last_available_at_ns(), |(_, end)| end);
    // Coverage bounds only. Matching below always reads the driver's dispatched view.
    let market_horizon = stream.market_horizon(&config.venue, config.product, &config.instrument).min(
        settlement_at.map_or(horizon, |time| time.saturating_sub(1)),
    );
    let recorded_rules=stream.execution_rules(&config.venue,config.product,&config.instrument,&config.base,&config.quote)?;
    let execution_rules=config.effective_execution_rules(recorded_rules)?;
    if project_prediction && execution_rules.as_ref().and_then(|r| r.price_tick.as_ref()).is_none() {
        return Err(EconError::Unsupported("prediction projection requires a price_tick"));
    }
    if execution_rules.as_ref().is_some_and(|r| r.qty_step.is_some() || r.max_qty.is_some())
        && config.program.rules.iter().any(|r|matches!(r.action,myrmeon_core::strategy::RuleAction::BuyFakBudget{..} | myrmeon_core::strategy::RuleAction::PlaceNative{total_pusd:Some(_),..})) {
        return Err(EconError::Unsupported("BUY_FAK_BUDGET does not support qty_step or max_qty in Replay"));
    }
    let source_bounds = stream.recorded_bounds().to_vec();
    for (alias, _, _, hash) in &source_bounds { config.verify_input(alias, hash)?; }
    if let Some((start, _)) = config.research_window {
        if stream.last_available_at_ns() < start {
            return Err(EconError::InvalidInput("DATA_QUALITY_NOT_ACCEPTED: no events in execution interval".into()));
        }
    }
    let registry = builtins::registry()?;
    let replay_started = Instant::now();
    let manifest = if config.manifest.calculation_plan.is_some() {
        if config.manifest.calculation_plan.as_ref()!=Some(&plan) || config.manifest.source_bindings!=config.source_bindings
            || config.manifest.decision_triggers!=config.decision_triggers || config.manifest.strategy_id.as_str()!=config.strategy_id {
            return Err(EconError::InvalidInput("research plan differs from declared manifest".into()));
        }
        config.manifest.clone()
    } else {
        StrategyManifest::component_plan_manifest(&config.strategy_id,&config.strategy_version,plan.clone(),
            config.source_bindings.clone(),config.decision_triggers.clone(),config.product,config.authorized_capabilities.clone(),&registry)?
    };
    let mut engine = ComponentPlanEngine::new(config.program.clone())?;
    if let Some(callback) = callback {engine.bind_replay_callback(callback)?;}
    engine.set_execution_scope(ExecutionScope {
        venue: VenueId::new(config.venue.clone())?,
        instrument: InstrumentId::new(config.instrument.clone())?,
        product: config.product,
    })?;
    engine.install_component_plan(
        &manifest,
        &plan,
        &registry,
        myrmeon_core::component::ComponentLimits::for_plan(&plan),
    )?;
    engine.enable_deterministic_replay_training();
    let state_schema = if config.market_event_batches.is_some() {
        "myrmeon-state/1"
    } else {
        "myrmeon-plan-state/1"
    };
    let mut state = WorkerState::new(state_schema);
    let mut driver = ReplayDriver::through(&stream, timeline.clone(), config.max_events, horizon, config.cut_deadline_ns)?;
    let mut venue = ReplayExecution::new(config, horizon, market_horizon, capture)?;
    venue.use_prediction_rules(execution_rules.as_ref())?;
    // The baseline archive models bounded book reconstructions as research inputs and
    // reports their recorded depth and partial continuity. Native feeds cannot opt in
    // by using the same reason string on a partial transport fact.
    let reconstructed_feeds: std::collections::BTreeSet<_> = config.historical_feeds.iter()
        .filter(|feed| feed.format == historical_adapter::HistoricalFormat::B13BinanceBookDataset)
        .map(|feed| feed.binding.alias.as_str()).collect();
    let mut quality = crate::worker::WorkerQuality::classify(&config.source_bindings, Some(&plan),
        &config.program, &config.decision_triggers, (config.venue.clone(), config.product, config.instrument.clone()));

    let mut descriptor = descriptor_for(
        &config.domain_id,
        &config.risk_domain,
        mode,
        &config.venue,
        &config.account,
        &config.instrument,
        config.product,
        &[config.base.as_str(), config.quote.as_str()],
    )?;
    // Risk/capital configuration: an optional block mirrors the exact Paper service limits
    // so the two modes make the same admission decisions; defaults keep the historical
    // Backtest behaviour byte-compatible.
    let (limits, capital, order_deadline_ns, risk_contract_version) = match &config.risk {
        Some(risk) => (
            risk.limits(),
            risk.capital.clone(),
            risk.order_deadline_ns,
            risk.risk_contract_version.clone(),
        ),
        None => (
            RiskLimits {
                max_order_notional: Cash::parse("100000").unwrap(),
                min_order_notional: Cash::parse("1").unwrap(),
                max_in_flight_notional: Cash::parse("200000").unwrap(),
                max_open_orders: 16,
                max_position_notional: Cash::ZERO,
                max_account_position_notional: Cash::ZERO,
                price_band_bps: Some(Bps::ONE_HUNDRED_PERCENT),
            },
            CapitalAuthorization::fixed(Cash::parse("100000").unwrap()),
            5_000_000_000,
            "risk/1".to_string(),
        ),
    };
    descriptor.spot_fees = config.spot_fees.clone();
    let core_config = EconomicCoreConfig {
        descriptor,
        base: AssetId::new(config.base.clone())?,
        quote: AssetId::new(config.quote.clone())?,
        fee_bps: config.fee_bps,
        limits,
        capital,
        client_namespace: format!("{}.{}", mode.as_str().to_ascii_lowercase(), config.logical_run),
        logical_run: LogicalRunId::new(config.logical_run.clone())?,
        next_client_ordinal: 1,
        order_deadline_ns,
        risk_contract_version,
    };
    let economic_settings = core_config.to_json();
    let simulation_assumptions = Json::object()
        .set("risk_limits", economic_settings.get("limits").unwrap().clone())
        .set("capital_authorization", economic_settings.get("capital").unwrap().clone())
        .set("fee_bps", Json::int(config.fee_bps.raw()))
        .set("opening_balances", Json::Object(config.balances.iter().map(|(asset, amount)|
            (asset.clone(), Json::str(amount.to_canonical()))).collect()));
    let mut core = EconomicCore::new(core_config, timeline.clone())?;
    if config.product == Product::Perpetual {
        core.set_perp_margin_params(config.perp_margin)?;
    }
    for (asset, amount) in &config.balances {
        core.install_balance(&AssetId::new(asset.clone())?, *amount)?;
    }
    for (strategy, asset, amount) in &config.allocations {
        core.allocate(
            &StrategyId::new(strategy.clone())?,
            &AssetId::new(asset.clone())?,
            *amount,
        )?;
    }
    for (strategy, asset, qty, cost) in &config.inventory {
        core.allocate_inventory(
            &StrategyId::new(strategy.clone())?,
            &AssetId::new(asset.clone())?,
            *qty,
            *cost,
        )?;
    }
    let strategy = StrategyId::new(config.strategy_id.clone())?;
    let callbacks = |core: &mut myrmeon_core::core::EconomicCore, engine: &mut ComponentPlanEngine| -> Result<()> {
        #[cfg(test)]
        let queued = core.pending_event_count();
        // This replay owns the outbox. Reports use their own trace rows, so
        // drain each batch even when there is no callback subscriber.
        let events = core.drain_events();
        if let Some(spec) = config.program.custom().filter(|s| s.events) {
            for e in events {
                if e.strategy_instance.as_ref() != Some(&strategy) { continue; }
                if let Some(row) = crate::python_worker::observation(&e) {
                    crate::python_worker::observe(spec,true,engine.callback_memory.as_mut()
                        .ok_or(EconError::Unsupported("missing callback memory"))?,&row)?;
                }
            }
        }
        #[cfg(test)]
        round9_final_trace_tests::record_queue(queued, core.pending_event_count());
        Ok(())
    };
    let economic_inputs = myrmeon_core::strategy::EconomicInputs::requested(&config.program.to_json());
    if economic_inputs { core.restore_managed_lot_basis(&strategy)?; }
    let scope = ScopeId::new(format!("{}-{}", config.venue, config.instrument))?;
    let logical_run = LogicalRunId::new(config.logical_run.clone())?;
    let mut component_trace = TraceRows::new(trace_capture);
    let mut reached_ready = std::collections::BTreeSet::new();
    let mut first_invalid = std::collections::BTreeMap::new();
    let mut intent_trace = TraceRows::new(trace_capture);
    let mut economic_trace = TraceRows::new(trace_capture);
    // Execution/identity-independent semantic projections, comparable with the real
    // multi-process Paper trace recorded by the joint-validation harness.
    // Only a visible book from the configured execution market may price or fill
    // an order. The triggering market remains the decision identity.
    let mut execution_book: Option<(MarketCut,i64)> = None;
    let simulation_assumptions = venue.assumptions(simulation_assumptions)
        .set("execution_model", Json::str(match execution {
            PlanExecutionModel::SimulatedIoc => execution::MODEL,
            PlanExecutionModel::NoExecution => "NO_EXECUTION_SEMANTIC_SEGMENT",
        }))
        .set("execution_rules", execution_rules.as_ref().map(|rules| rules.to_json()).unwrap_or(Json::Null));
    let mut liquidity_rebases = 0;
    let mut semantic_components = TraceDigest::new();
    let mut semantic_intents_decision = TraceDigest::new();
    let mut semantic_intents_full = TraceDigest::new();
    let mut semantic_admissions = TraceDigest::new();
    let mut equity = reporting::Equity::new(&core, strategy.clone(), capture);
    let mut equity_started = false;
    let mut last_mark = None;
    let mut progress = ResearchProgress::default();
    let mut market_events = 0u64;
    let mut decisions = 0u64;
    let mut no_order = 0u64;
    let mut rejected = 0u64;
    let mut duplicates = 0u64;
    let mut orders = 0u64;
    let mut abort: Option<(&'static str, Json)> = None;
    let mut batches = config.market_event_batches.as_ref().map(|batches| batches.iter());
    let typed_archive = batches.is_some();
    let typed_channels = if config.decision_triggers.is_empty() {
        config.source_bindings.iter().map(|binding| binding.channel).collect()
    } else {
        config.decision_triggers.iter().copied().collect()
    };
    let mut decision_steps = 0u64;
    while let Some(mut scheduled) = driver.step_scheduled(&stream)? {
        if scheduled.kind == "BOOK_TAKEOVER" {
            driver.apply_takeover(&stream, &scheduled)?;
            continue;
        }
        if scheduled.kind != "MARKET_EVENT" {
            let at = driver.clock().advance_to(scheduled.key.dispatch_ns)?;
            let book = fresh_execution_book(&execution_book, &driver, config.product, &at);
            let mark = fresh_mark(last_mark, at.ticks_ns);
            let valuation_book = if config.independent_prediction_snapshots {
                decision_execution_book(&execution_book, &driver, config.product, &at)
            } else {
                book
            };
            let valuation = valuation_price(config.product, mark, valuation_book);
            let book_available = book.is_some();
            let before = venue.fills;
            venue.dispatch(driver.scheduler(), &scheduled, &at, &mut core, book_available, |order| {
                replay_violation(execution_rules.as_ref(),order)
            })?;
            callbacks(&mut core,&mut engine)?;
            if venue.fills != before {
                equity.observe(&core, valuation, at.ticks_ns)?;
            }
            if let Some(detail) = venue.check_margin(mark, at.ticks_ns)? {
                equity.observe(&core, valuation, at.ticks_ns)?;
                abort = Some(("PERP_MAINTENANCE_MARGIN_BREACH", detail));
                break;
            }
            if let Some(detail) = venue.fill_limit_detail(market_events) {
                abort = Some(("FILL_LIMIT", detail));
                break;
            }
            continue;
        }
        let members = match &mut batches {
            Some(batches) => batches.next().ok_or(EconError::Conflict {
                what: "recorded frames do not cover the selected Replay events",
            })?.as_slice(),
            None => &[],
        };
        let group_size = members.len().max(1) as u64;
        if let Some(limit) = config.event_limit {
            if market_events.saturating_add(group_size) > limit as u64 {
                abort = Some((
                    "EVENT_LIMIT",
                    Json::object()
                        .set("limit", Json::int(limit as i64))
                        .set("processed_events", Json::int(market_events as i64))
                        .set("stream_events", Json::int(stream.len() as i64)),
                ));
                break;
            }
        }
        if members.first().is_some_and(|id| *id != scheduled.key.event_id) {
            return Err(EconError::Conflict { what: "recorded market batch does not match Replay event order" });
        }
        let step = driver.apply_market_event(&stream, &scheduled)?;
        let mut siblings = Vec::new();
        for id in members.iter().skip(1) {
            let next = driver.step_scheduled(&stream)?.ok_or(EconError::Conflict { what: "recorded market batch is incomplete" })?;
            if next.kind != "MARKET_EVENT" || next.key.event_id != *id
                || next.key.dispatch_ns != scheduled.key.dispatch_ns {
                return Err(EconError::Conflict { what: "recorded market batch crosses an event, clock or order boundary" });
            }
            siblings.push(driver.apply_market_event(&stream, &next)?);
            scheduled = next;
        }
        let market_steps = std::iter::once(&step).chain(&siblings);
        let events: Vec<_> = market_steps.clone().map(|step| step.event.clone()).collect();
        for event in &events {
            progress.observe(config, &event.binding.alias, event.available_at_ns);
        }
        market_events += group_size;
        decision_steps += 1;
        let account_view = plan_account_view(economic_inputs, &core, &strategy, config)?;
        let carrier = if typed_archive {
            crate::worker::carrier_from_events(&events, None, config.cut_deadline_ns)?
        } else {
            step.cut.clone()
        };
        let mut trigger = TriggerKey {
            mode,
            logical_run: logical_run.clone(),
            scope: scope.clone(),
            schedule_digest: driver.schedule_digest(),
            channel: ChannelId::new(step.event.binding.channel.as_str())?,
            canonical_occurrence_key: step.event.logical_occurrence(),
        };
        let mut input = StrategyInput {
            cut: carrier.clone(),
            trigger: trigger.clone(),
            logical_time: step.logical_time.clone(),
            features: std::collections::BTreeMap::new(),
            account: account_view,
            events,
        };
        let clock = driver.clock();
        for step in market_steps.clone() {
            let binding = &step.event.binding;
            let bounded_reconstruction = reconstructed_feeds.contains(binding.alias.as_str())
                && step.event.continuity.status == myrmeon_core::market::QualityStatus::Partial
                && step.event.continuity.reason == "bounded_reconstruction";
            if binding.venue.as_str() == config.venue && binding.product == config.product
                && binding.instrument.as_str() == config.instrument
                && matches!(step.event.payload, myrmeon_core::market::MarketPayload::Book { .. }) {
                if step.event.continuity.status == myrmeon_core::market::QualityStatus::Complete || bounded_reconstruction {
                    if step.new_liquidity_baseline {
                        venue.book = SimulatedBook::default();
                        liquidity_rebases += 1;
                    }
                    venue.book.observe(&step.cut.bids, &step.cut.asks)?;
                    let freshness = if config.independent_prediction_snapshots { 0 } else { binding.freshness_ns };
                    execution_book = Some((step.cut.clone(), freshness));
                } else {
                    execution_book = None;
                }
            }
            if binding.venue.as_str() == config.venue && binding.instrument.as_str() == config.instrument
                && binding.product == config.product && binding.channel == ChannelKind::PerpMark
            {
                last_mark = match &step.event.payload {
                    myrmeon_core::market::MarketPayload::PerpMark {price}
                        if step.event.continuity.status == myrmeon_core::market::QualityStatus::Complete =>
                        Some((*price, step.event.available_at_ns, binding.freshness_ns)),
                    _ => None,
                };
            }
        }
        let execution_cut = decision_execution_book(&execution_book, &driver, config.product, &step.logical_time);
        let perp_mark = fresh_mark(last_mark, step.logical_time.ticks_ns);
        let mark = valuation_price(config.product, perp_mark, execution_cut);
        if let Some(v)=account_view.economic {
            input.account.economic=Some(v.marked(&core,&strategy,&InstrumentId::new(&config.instrument)?,
                &AssetId::new(config.quote.clone())?,Cash::from_raw(account_view.position),mark));
        }
        if !equity_started && !config.is_warmup(step.logical_time.ticks_ns) {
            equity_started = true;
            equity.start(&core, mark, step.logical_time.ticks_ns)?;
        }
        if let Some(detail) = venue.check_margin(perp_mark, step.logical_time.ticks_ns)? {
            equity.observe(&core, mark, step.logical_time.ticks_ns)?;
            abort = Some(("PERP_MAINTENANCE_MARGIN_BREACH", detail));
            break;
        }
        let mut input = input;
        let mut applied: Vec<myrmeon_core::market::NormalizedMarketEvent> = Vec::new();
        // Inspect every ordered fact before the one decision; a later gap for an
        // alias invalidates preceding facts in that same frame.
        for event in input.events.drain(..) {
            let binding = &event.binding;
            let bounded_reconstruction = reconstructed_feeds.contains(binding.alias.as_str())
                && event.continuity.status == myrmeon_core::market::QualityStatus::Partial
                && event.continuity.reason == "bounded_reconstruction";
            if !engine.observe_source_generation(&event)? {
                continue;
            }
            let include = match event.continuity.status {
                status if (status == myrmeon_core::market::QualityStatus::Complete || bounded_reconstruction)
                    && quality.observe_depth_shortfall(&event, binding.required_depth) => {
                    engine.observe_missing_trigger(&event);
                    false
                }
                myrmeon_core::market::QualityStatus::Complete => {
                    quality.observe_complete_event(&event);
                    true
                }
                myrmeon_core::market::QualityStatus::Partial if bounded_reconstruction => true,
                status => {
                    quality.observe_quality_fact(status.as_str(), &event);
                    engine.observe_missing_trigger(&event);
                    false
                }
            };
            if include {
                applied.push(event);
            } else {
                applied.retain(|previous| previous.binding.alias != binding.alias);
            }
        }
        input.events = applied;
        if typed_archive {
            let (channel, occurrence) = crate::worker::typed_trigger_origin(
                &input.events, &typed_channels, &carrier.cut_ref.source_identity,
            );
            trigger = TriggerKey {
                scope: carrier.cut_ref.scope.clone(),
                schedule_digest: Digest::of(b"myrmeon-typed-source-schedule/1"),
                channel: ChannelId::new(channel)?,
                canonical_occurrence_key: occurrence,
                ..trigger
            };
            input.trigger = trigger.clone();
        }
        quality.apply_to(&mut engine);
        if let Some(m) = &engine.callback_memory { crate::python_worker::set_state(m)?; }
        let mut draft = engine.on_event_with_execution(&mut state, &input, clock, execution_cut)?;
        if let Some(m) = &mut engine.callback_memory {
            *m = m.clone().set("state", Json::str(crate::python_worker::state()));
        }
        // Replay budgets cannot spend a fractional pUSD micro-unit. Always round down
        // at the order boundary, keeping the strategy's arithmetic at full precision.
        for action in &mut draft.actions {
            if let myrmeon_core::event::Action::BuyFakBudget { total, .. } = action {
                *total = Cash::from_raw(total.raw() / 100 * 100);
            }
        }
        if quality.gate(Some(&input.events)).is_some() {
            if !draft.actions.is_empty() {
                let suppressed = draft.actions.len() as u64;
                quality.note_gated(suppressed);
                draft.actions.clear();
            }
        }
        for (id, value) in engine.values() {
            match value.state {
                ValueState::Ready if !reached_ready.contains(id) => {
                    reached_ready.insert(id.clone());
                }
                ValueState::Invalid if !first_invalid.contains_key(id) => {
                    first_invalid.insert(id.clone(), value.clone());
                }
                _ => {}
            }
        }
        let values = plan_component_values(&engine);
        semantic_components.push(&project_component_step(
            values.as_array().map(Vec::as_slice).unwrap_or(&[]),
        ));
        let step_state = match engine.adaptive_state() {
            Some(registers) => Json::object().set("adaptive_state", registers),
            None => Json::object(),
        };
        let step_state = if typed_archive {
            step_state.set("batch_event_digests", Json::array(members.iter().map(|id| Json::str(id.hex())).collect()))
                .set("event_occurrences", Json::array(input.events.iter().map(|event| Json::str(&event.native_occurrence_id)).collect()))
        } else {
            step_state
        };
        component_trace.push(
            step_state.set("execution_cut", execution_cut.map(|book| Json::str(crate::protocol::execution_price_ref(book,config.product).hex())).unwrap_or(Json::Null))
                .set("ordinal", Json::int(step.ordinal as i64))
                .set("event_digest", Json::str(step.event.digest().hex()))
                .set("logical_ns", Json::int(step.logical_time.ticks_ns))
                .set("values", values),
        )?;
        // Warmup advances declared model and strategy state, without an economic receipt.
        if config.is_warmup(step.logical_time.ticks_ns)
            || settlement_at.is_some_and(|time| step.logical_time.ticks_ns >= time)
        {
            continue;
        }
        if draft.actions.is_empty() {
            intent_trace.push(
                Json::object()
                    .set("ordinal", Json::int(step.ordinal as i64))
                    .set("event_digest", Json::str(step.event.digest().hex()))
                    .set("decision", Json::Bool(false))
                    .set("actions", Json::array(Vec::new())),
            )?;
            semantic_intents_decision.push(&project_intent(false, &[], false));
            semantic_intents_full.push(&project_intent(false, &[], true));
            equity.observe(&core, mark, step.logical_time.ticks_ns)?;
            continue;
        }
        let decision_key = DecisionKey {
            strategy_id: strategy.clone(),
            strategy_version: manifest.strategy_version.clone(),
            trigger_digest: trigger.digest(),
            predecessor_revision: account_view.economic_revision,
            decision_slot: DecisionSlot(1),
        };
        // Preserve the source action in the trace. Core only sees a simulated
        // budget or share IOC. The virtual venue binds TIF to each order below.
        let mut actions = draft.actions.clone();
        if project_prediction {
            use myrmeon_core::event::Action;
            for action in &mut actions {
                if let Action::PlaceNative { venue, instrument, product, side, price, qty, total_pusd, reduce_only, native_order } = action {
                    native_order.validate(venue, *product, *side, total_pusd.is_some(), *reduce_only)?;
                    if !matches!(native_order.order_type.as_str(), "FAK" | "FOK") || *reduce_only {
                        return Err(EconError::Unsupported("no resting order simulation in prediction Replay"));
                    }
                    *action = match (*side, *total_pusd) {
                        (myrmeon_core::ids::Side::Buy, Some(total)) if qty.is_zero() => Action::BuyFakBudget {
                            venue: venue.clone(), instrument: instrument.clone(), product: *product, price: *price, total },
                        (myrmeon_core::ids::Side::Sell, None) if qty.is_positive() => Action::PlaceIoc {
                            venue: venue.clone(), instrument: instrument.clone(), product: *product, price: *price, side: *side, qty: *qty },
                        _ => return Err(EconError::Unsupported("invalid prediction immediate size")),
                    };
                }
            }
        }
        let proposal = DecisionProposal {
            position_guard: draft.position_guard.clone(),
            perp_options: Vec::new(),
            decision_key,
            trigger_key: trigger,
            cut_ref: carrier.cut_ref.clone(),
            predecessor_revision: account_view.economic_revision,
            state_before_ref: draft.state_before,
            proposed_state_after_ref: draft.state_after,
            dependencies: execution_cut.filter(|_| actions.iter().any(myrmeon_core::event::Action::is_place_ioc))
                .map(|book| vec![crate::protocol::execution_price_ref(book,config.product)]).unwrap_or_default(),
            actions,
            strategy_instance: strategy.clone(),
            logical_run: logical_run.clone(),
            auth_generation: 1,
        };
        let reference_price = execution_cut.and_then(|book| book.last_price.or_else(|| book.bids.first().map(|level|level.price)));
        let window=manifest.order_deadline_ns.unwrap_or(order_deadline_ns);
        let deadline=step.event.available_at_ns.checked_add(window).ok_or(EconError::Overflow("research trigger validity"))?;
        let receipt=core.admit_at_trigger_deadline(&proposal,&step.logical_time,
            &MonoTime::new("replay",step.logical_time.ticks_ns),reference_price,deadline)?;
        callbacks(&mut core,&mut engine)?;
        StrategyEngine::on_decision_receipt(&mut engine, &mut state, &receipt);
        let disposition = plan_disposition_tag(&receipt);
        let actions_json = plan_actions_json(&draft.actions);
        let action_items = actions_json.as_array().cloned().unwrap_or_default();
        intent_trace.push(
            Json::object()
                .set("ordinal", Json::int(step.ordinal as i64))
                .set("event_digest", Json::str(step.event.digest().hex()))
                .set("decision", Json::Bool(true))
                .set("actions", actions_json),
        )?;
        semantic_intents_decision.push(&project_intent(true, &action_items, false));
        semantic_intents_full.push(&project_intent(true, &action_items, true));
        let comparison = if typed_archive {
            Json::object().set("proposal_digest", Json::str(proposal.payload_digest().hex()))
                .set("decision_origin", Json::str(&proposal.trigger_key.canonical_occurrence_key))
                .set("decision_key", Json::str(&receipt.decision_key))
                .set("proposed_state_after_ref", Json::str(proposal.proposed_state_after_ref.hex()))
                .set("accepted_cursor", Json::int(receipt.accepted_cursor as i64))
        } else {
            Json::object()
        };
        economic_trace.push(
            comparison.set("ordinal", Json::int(step.ordinal as i64))
                .set("event_digest", Json::str(step.event.digest().hex()))
                .set("disposition", Json::str(disposition.clone()))
                .set(
                    "economic_revision",
                    Json::int(receipt.economic_revision as i64),
                )
                .set(
                    "predecessor_revision",
                    Json::int(account_view.economic_revision as i64),
                )
                .set("order_count", Json::int(receipt.order_refs.len() as i64)),
        )?;
        semantic_admissions.push(&project_admission(
            &admission_class_of_tag(&disposition),
            receipt.order_refs.len() as u64,
        ));
        use myrmeon_core::event::Disposition;
        match &receipt.disposition {
            Disposition::Accepted => {
                if receipt.order_refs.is_empty() {
                    no_order += 1;
                } else {
                    decisions += 1;
                }
            }
            Disposition::NoOrder => no_order += 1,
            Disposition::Rejected { .. } | Disposition::Conflict { .. } => rejected += 1,
            Disposition::Duplicate => duplicates += 1,
        }
        orders += receipt.order_refs.len() as u64;
        if execution == PlanExecutionModel::SimulatedIoc && !receipt.order_refs.is_empty() && execution_cut.is_none() {
            return Err(EconError::InvalidInput("accepted order lacks a priced execution cut".into()));
        }
        if project_prediction {
            venue.admit_prediction(driver.scheduler(), &scheduled, &receipt, &draft.actions)?;
        } else {
            venue.admit(driver.scheduler(), &scheduled, &receipt, execution == PlanExecutionModel::SimulatedIoc)?;
        }
        if boundary == PlanDriverBoundary::PaperPersisted {
            // Paper-style session persistence: snapshot/restore must not change semantics.
            let bytes = StrategyEngine::snapshot(&engine, &state);
            state = StrategyEngine::restore(&mut engine, &bytes, receipt.accepted_cursor)?;
        }
        equity.observe(&core, mark, step.logical_time.ticks_ns)?;
        if let Some(limit) = config.decision_limit {
            if decisions >= limit {
                abort = Some((
                    "DECISION_LIMIT",
                    Json::object()
                        .set("limit", Json::int(limit as i64))
                        .set("decisions", Json::int(decisions as i64))
                        .set("processed_events", Json::int(market_events as i64)),
                ));
                break;
            }
        }
    }
    let mut prediction_settlement = Json::Null;
    if let Some(settlement) = &config.prediction_settlement {
        prediction_settlement = settlement.clone().set("status", Json::str("UNSETTLED_INCOMPLETE_EXECUTION"));
        if abort.is_none() && market_events as usize == stream.len() && venue.economic_path_verified()
            && !core.orders().any(|(_, order)| core.order_obligation_open(order))
        {
            let instrument = InstrumentId::new(config.instrument.clone())?;
            let shares = core.strategy_position(&strategy, &instrument).map_or(Cash::ZERO, |(amount, _)| amount);
            let payout = Cash::parse(settlement.str_field("payout_per_share")?)?;
            let received = myrmeon_core::fixed::scale_ratio(shares, payout.raw(), myrmeon_core::fixed::SCALE, false)?;
            if shares.is_positive() {
                let at = driver.clock().advance_to(settlement.int_field("available_at_ns")?)?;
                let observation = if mode == Mode::Paper {
                    settlement.clone()
                        .set("logical_run", Json::str(&config.logical_run))
                        .set("timeline", Json::str(&config.timeline))
                } else {
                    settlement.clone()
                };
                let fact = Json::object().set("simulated_settlement_id", Json::str(Digest::of_json(&observation).hex()))
                    .set("resolution_observation", observation)
                    .set("legs", Json::array(vec![Json::object()
                        .set("instrument", Json::str(instrument.as_str()))
                        .set("collateral_asset", Json::str(&config.quote))
                        .set("fee_asset", Json::str(&config.quote))
                        .set("fee", Json::str("0"))
                        .set("burned_shares", Json::str(shares.to_canonical()))
                        .set("received", Json::str(received.to_canonical()))
                        .set("owners", Json::array(vec![Json::object()
                            .set("strategy", Json::str(strategy.as_str()))
                            .set("shares", Json::str(shares.to_canonical()))]))]));
                core.apply_finalized_prediction_redemption(&fact, &at, &MonoTime::new("replay", at.ticks_ns))?;
                equity.observe(&core, None, at.ticks_ns)?;
            }
            prediction_settlement = settlement.clone()
                .set("status", Json::str(if shares.is_positive() { "SIMULATED_REDEEMED" } else { "NO_INVENTORY" }))
                .set("shares", Json::str(shares.to_canonical()))
                .set("received", Json::str(received.to_canonical()));
        }
    }
    let mut orders_log = Rows::new(capture);
    for order in venue.order_log(&core) {
        orders_log.push(order?)?;
    }
    let orders_log = orders_log.finish()?;
    let execution_summary = venue.summary(&core);
    let verified_economic_path = venue.economic_path_verified();
    let counters = (venue.fills, venue.quantity, venue.fees);
    let fills_log = venue.fill_log.finish()?;
    let execution_digest = report_rows::execution_digest(&orders_log, &fills_log, &execution_summary)?.hex();
    let wall_ns = replay_started
        .elapsed()
        .as_nanos()
        .min(i64::MAX as u128) as i64;
    // A calculation failure remains part of the research record even if the component
    // was ready earlier or recovered. Independently valid rules still ran on each step.
    let readiness_issues = if abort.is_none() { plan_readiness_issues(&plan, &engine, &stream, &reached_ready, &first_invalid) } else { Vec::new() };
    stream
        .quality_mut()
        .stream_issues
        .extend(readiness_issues.clone());
    let mut data_quality = finalize_data_quality(config, stream.quality())?;
    if abort.is_some() || !verified_economic_path {
        data_quality = data_quality.set("result_may_be_presented_as_complete", Json::Bool(false));
    }
    // Early termination / resource caps are ABORTED, never success. A run that did not
    // consume every visible event is also ABORTED even if no explicit limit fired.
    if abort.is_none() && batches.is_some_and(|mut batches| batches.next().is_some()) {
        return Err(EconError::Conflict { what: "recorded market batches extend beyond the selected Replay events" });
    }
    let (outcome_status, outcome_reason, outcome_detail) = match abort {
        Some((reason, detail)) => ("ABORTED", reason, detail),
        None if market_events as usize == stream.len() => (
            "COMPLETE",
            "NONE",
            Json::object()
                .set("processed_events", Json::int(market_events as i64))
                .set("stream_events", Json::int(stream.len() as i64)),
        ),
        None => (
            "ABORTED",
            "DRIVER_ENDED_EARLY",
            Json::object()
                .set("processed_events", Json::int(market_events as i64))
                .set("stream_events", Json::int(stream.len() as i64)),
        ),
    };
    let outcome = outcome_json(outcome_status, outcome_reason, outcome_detail);
    let (equity_summary, equity_curve) = equity.finish()?;
    let (ledger, realized_pnl) = ledger_snapshot(
        &core,
        &[
            AssetId::new(config.base.clone())?,
            AssetId::new(config.quote.clone())?,
        ],
    )?;
    let ledger_digest = Digest::of_json(&ledger).hex();
    let (component_digest, component_trace) = component_trace.finish()?;
    let (intent_digest, intent_trace) = intent_trace.finish()?;
    let (economic_digest, economic_trace) = economic_trace.finish()?;
    let semantic_decision_count = semantic_admissions.count;
    let semantic_component_digest = semantic_components.finish();
    let semantic_intent_decision_digest = semantic_intents_decision.finish();
    let semantic_intent_full_digest = semantic_intents_full.finish();
    let semantic_admission_digest = semantic_admissions.finish();
    let semantic_projection = Json::object()
        .set("schema", Json::str("myrmeon-semantic-projection/1"))
        .set("steps", Json::int(decision_steps as i64))
        .set("decisions", Json::int(semantic_decision_count as i64))
        .set(
            "component_values_digest",
            Json::str(semantic_component_digest.clone()),
        )
        .set(
            "intent_decision_digest",
            Json::str(semantic_intent_decision_digest.clone()),
        )
        .set(
            "intent_full_digest",
            Json::str(semantic_intent_full_digest.clone()),
        )
        .set(
            "admission_digest",
            Json::str(semantic_admission_digest.clone()),
        )
        .set(
            "excluded_fields",
            Json::array(vec![
                Json::str("component.cut_digest"),
                Json::str("component.source_versions"),
                Json::str("component.available_at_ns"),
                Json::str("admission.economic_revision"),
                Json::str("admission.predecessor_revision"),
                Json::str("event.digest"),
                Json::str("logical_time"),
            ]),
        )
        .set(
            "note",
            Json::str(
                "Component values (state/unit/numeric/reason), decision intents (kind/side/venue/instrument/product/price; full also qty) and admission classes are execution- and transport-identity-independent and must match the real Paper run. Revisions, digests and timestamps are execution/transport facts and are compared separately.",
            ),
        );
    let economic_performance = Json::object()
        .set(
            "measured_over",
            Json::str("RECORDED_VISIBLE_INPUT_ONLY"),
        )
        .set("strategy_id", Json::str(config.strategy_id.clone()))
        .set("market_events", Json::int(market_events as i64))
        .set("decisions", Json::int(decisions as i64))
        .set("no_order", Json::int(no_order as i64))
        .set("rejected", Json::int(rejected as i64))
        .set("duplicates", Json::int(duplicates as i64))
        .set("orders", Json::int(orders as i64))
        .set("fills", Json::int(counters.0 as i64))
        .set("filled_qty", Json::str(counters.1.to_canonical()))
        .set(
            "fee_asset",
            Json::str(
                if config.spot_fees == myrmeon_core::event::SpotFeePolicy::Base {
                    &config.base
                } else {
                    &config.quote
                },
            ),
        )
        .set("fees", Json::str(counters.2.to_canonical()))
        .set("realized_pnl", realized_pnl)
        .set("ledger_digest", Json::str(ledger_digest.clone()));
    let capabilities = capability_sections(economic_performance, wall_ns, market_events);
    let component_values = plan_component_values(&engine);
    let component_calls = plan_component_calls(&engine, &plan, &registry);
    let first_processed = progress.warmup.first.or(progress.execution.first);
    let last_processed = progress.execution.last.or(progress.warmup.last);
    let scope = render_research_scope(config, &source_bounds, progress);
    let data_quality = disclose_scope(data_quality,&scope,outcome_status != "COMPLETE");
    let logical_time = Json::object()
        .set("timeline", Json::str(config.timeline.clone()))
        .set(
            "first_available_at_ns",
            first_processed.map_or(Json::Null, Json::int),
        )
        .set(
            "last_available_at_ns",
            last_processed.map_or(Json::Null, Json::int),
        )
        .set(
            "rebase",
            Json::array(
                stream
                    .quality()
                    .sources
                    .iter()
                    .map(|source| {
                        Json::object()
                            .set("source", Json::str(source.alias.clone()))
                            .set(
                                "recorded_first_available_at_ns",
                                Json::int(source.recorded_first_available_at_ns),
                            )
                            .set(
                                "origin_ns",
                                match source.logical_time_origin_ns {
                                    Some(v) => Json::int(v),
                                    None => Json::Null,
                                },
                            )
                            .set("shift_ns", Json::int(source.logical_time_shift_ns))
                            .set("summary", Json::str(source.rebase_summary()))
                    })
                    .collect(),
            ),
        );
    let decoded_rows: i64 = stream.quality().accounting.get("input_rows_total").and_then(Json::as_i64).unwrap_or(0);
    // T14 per-input-class I/O accounting (C1/C2/C3). Identity bytes are the mandatory
    // whole-file fingerprint scope; decoded rows/bytes are what the active decode read. A
    // pruned columnar source declares `decoding_scope` instead of silently changing meaning.
    let input_io = stream
        .quality()
        .accounting
        .get("input_io")
        .cloned()
        .unwrap_or(Json::Null);
    let io_field = |key: &str| input_io.get(key).cloned().unwrap_or(Json::Null);
    let input_accounting = Json::object()
        .set("stream_events", Json::int(stream.len() as i64))
        .set("processed_events", Json::int(market_events as i64))
        .set(
            "dispatched_events",
            Json::int(driver.steps() as i64),
        )
        .set("input_rows_total",Json::int(decoded_rows))
        .set("decoded_rows", io_field("decoded_rows"))
        .set("bytes_identity_read", io_field("bytes_identity_read"))
        .set("bytes_decoded", io_field("bytes_decoded"))
        .set("sequential_passes", io_field("sequential_passes"))
        .set("row_groups_total", io_field("row_groups_total"))
        .set("row_groups_decoded", io_field("row_groups_decoded"))
        .set("input_io", input_io)
        .set("consumed_events", Json::int(market_events as i64))
        .set("accounting",Json::str("Input rows are decoded archive records. Processed events count selected occurrences actually delivered to the strategy, including declared warmup."));
    let header = match &engine.callback_memory {
        Some(m) => Json::object().set("callback_state_sha256",
            Json::str(Digest::of(m.str_field("state")?.as_bytes()).hex())),
        None => Json::object(),
    };
    let report = header
        .set("schema", Json::str("myrmeon-mc-replay-report/1"))
        .set("execution_summary", execution_summary)
        .set("execution_digest", Json::str(execution_digest))
        .set("simulation_assumptions", simulation_assumptions)
        .set("strategy_input_quality", quality.report())
        .set("liquidity_model", if execution == PlanExecutionModel::SimulatedIoc { Json::str(LIQUIDITY_MODEL) } else { Json::Null })
        .set("liquidity_rebases_after_discontinuity", Json::int(liquidity_rebases))
        .set("mode", Json::str(mode.as_str()))
        .set("execution_model", Json::str(match execution {
            PlanExecutionModel::SimulatedIoc => execution::MODEL,
            PlanExecutionModel::NoExecution => "NO_EXECUTION_SEMANTIC_SEGMENT",
        }))
        .set(
            "driver_boundary",
            Json::str(match boundary {
                PlanDriverBoundary::Backtest => "BACKTEST_IN_PROCESS",
                PlanDriverBoundary::PaperPersisted => "PAPER_IN_PROCESS_PERSISTED_SESSION",
            }),
        )
        .set("logical_run", Json::str(config.logical_run.clone()))
        .set("timeline", Json::str(config.timeline.clone()))
        .set("strategy_id", Json::str(config.strategy_id.clone()))
        .set("strategy_version", Json::str(manifest.strategy_version.clone()))
        .set("execution_scope", Json::object().set("venue", Json::str(&config.venue))
            .set("product", Json::str(config.product.as_str())).set("instrument", Json::str(&config.instrument))
            .set("base", Json::str(&config.base)).set("quote", Json::str(&config.quote)))
        .set("plan_id", Json::str(plan.plan_id.clone()))
        .set("plan_digest", Json::str(plan.digest().hex()))
        .set("manifest_digest", Json::str(manifest.digest().hex()))
        .set("program_digest", Json::str(config.program.digest().hex()))
        .set(
            "artifact_digest",
            Json::str(manifest.artifact_digest.hex()),
        )
        .set("outcome", outcome)
        .set("data_quality", data_quality)
        .set("input", input_accounting)
        .set("logical_time", logical_time)
        .set("research_window",scope)
        .set("effective_configuration",config.effective_settings())
        .set("semantic_projection", semantic_projection)
        .set("capabilities", capabilities)
        .set(
            "risk",
            match &config.risk {
                Some(risk) => risk.to_json(),
                None => Json::Null,
            },
        )
        .set(
            "resource_limits",
            Json::object()
                .set(
                    "event_limit",
                    match config.event_limit {
                        Some(limit) => Json::int(limit as i64),
                        None => Json::Null,
                    },
                )
                .set(
                    "decision_limit",
                    match config.decision_limit {
                        Some(limit) => Json::int(limit as i64),
                        None => Json::Null,
                    },
                )
                .set(
                    "fill_limit",
                    match config.fill_limit {
                        Some(limit) => Json::int(limit as i64),
                        None => Json::Null,
                    },
                ),
        )
        .set("wall_ns", Json::int(wall_ns))
        .set("visible_event_stream_digest", Json::str(stream.digest().hex()))
        .set(
            "source_digests",
            Json::Object(
                stream
                    .source_digests()
                    .into_iter()
                    .map(|(alias, digest)| (alias, Json::str(digest.hex())))
                    .collect(),
            ),
        )
        .set("market_events", Json::int(market_events as i64))
        .set("decisions", Json::int(decisions as i64))
        .set("no_order", Json::int(no_order as i64))
        .set("rejected", Json::int(rejected as i64))
        .set("duplicates", Json::int(duplicates as i64))
        .set("orders", Json::int(orders as i64))
        .set("fills", Json::int(counters.0 as i64))
        .set("filled_qty", Json::str(counters.1.to_canonical()))
        .set(
            "fee_asset",
            Json::str(
                if config.spot_fees == myrmeon_core::event::SpotFeePolicy::Base {
                    &config.base
                } else {
                    &config.quote
                },
            ),
        )
        .set("fees", Json::str(counters.2.to_canonical()))
        .set("component_digest", Json::str(component_digest.clone()))
        .set("intent_digest", Json::str(intent_digest.clone()))
        .set("economic_semantic_digest", Json::str(economic_digest.clone()))
        .set("plan_state_digest", Json::str(state.digest().hex()))
        .set("component_values", component_values.clone())
        .set("component_calls", component_calls.clone())
        .set("ledger_digest", Json::str(ledger_digest.clone()))
        .set("ledger", ledger)
        .set("equity_summary", equity_summary);
    let mut spills = Spills::new();
    let report = report_rows::attach(report, &mut spills, "equity_curve", equity_curve);
    let report = report_rows::attach(report, &mut spills, "orders_log", orders_log);
    let report = report_rows::attach(report, &mut spills, "fills_log", fills_log);
    let report = if engine.has_managed_learning() {
        report.set("component_diagnostics", engine.component_diagnostics())
    } else {
        report
    };
    let mut report = report;
    if config.product == Product::PredictionClaim {
        report = report
            .set("prediction_fee_model", Json::str("SHARES_TIMES_RATE_TIMES_PRICE_TIMES_ONE_MINUS_PRICE_5DP"))
            .set("prediction_settlement", prediction_settlement);
    }
    let mut traces = [Vec::new(), Vec::new(), Vec::new()];
    for ((key, rows), summary) in [
        ("component_trace", component_trace),
        ("intent_trace", intent_trace),
        ("economic_trace", economic_trace),
    ].into_iter().zip(&mut traces) {
        if retain_summary_trace {
            *summary = rows.into_memory();
            if config.include_semantic_trace {
                report = report.set(key, Json::array(summary.clone()));
            }
        } else if config.include_semantic_trace {
            report = report_rows::attach(report, &mut spills, key, rows);
        }
    }
    let [component_trace, intent_trace, economic_trace] = traces;
    Ok((PlanSemanticSummary {
        component_digest,
        intent_digest,
        economic_digest,
        component_trace,
        intent_trace,
        economic_trace,
        component_values,
        component_calls,
        report,
    }, spills))
}

/// Write one canonical JSON value directly to `sink` instead of first materializing a second
/// full-size `Vec<u8>` copy of the document. Byte-identical to `Json::canonical_bytes`:
/// object keys are already UTF-8 sorted in `Json::Object`, numbers are integers and strings
/// use the same minimal escaping. T14 report path only; digests/fields are untouched.
fn write_canonical_stream(sink: &mut impl std::io::Write, value: &Json) -> std::io::Result<()> {
    match value {
        Json::Null => sink.write_all(b"null"),
        Json::Bool(true) => sink.write_all(b"true"),
        Json::Bool(false) => sink.write_all(b"false"),
        Json::Int(number) => sink.write_all(number.to_string().as_bytes()),
        Json::Str(text) => write_canonical_string(sink, text),
        Json::Array(items) => {
            sink.write_all(b"[")?;
            for (index, item) in items.iter().enumerate() {
                if index != 0 {
                    sink.write_all(b",")?;
                }
                write_canonical_stream(sink, item)?;
            }
            sink.write_all(b"]")
        }
        Json::Object(fields) => {
            sink.write_all(b"{")?;
            for (index, (key, item)) in fields.iter().enumerate() {
                if index != 0 {
                    sink.write_all(b",")?;
                }
                write_canonical_string(sink, key)?;
                sink.write_all(b":")?;
                write_canonical_stream(sink, item)?;
            }
            sink.write_all(b"}")
        }
    }
}

fn write_canonical_string(sink: &mut impl std::io::Write, text: &str) -> std::io::Result<()> {
    sink.write_all(b"\"")?;
    for character in text.chars() {
        match character {
            '"' => sink.write_all(b"\\\"")?,
            '\\' => sink.write_all(b"\\\\")?,
            '\n' => sink.write_all(b"\\n")?,
            '\r' => sink.write_all(b"\\r")?,
            '\t' => sink.write_all(b"\\t")?,
            '\u{08}' => sink.write_all(b"\\b")?,
            '\u{0c}' => sink.write_all(b"\\f")?,
            control if (control as u32) < 0x20 => {
                sink.write_all(format!("\\u{:04x}", control as u32).as_bytes())?
            }
            printable => {
                let mut buffer = [0u8; 4];
                sink.write_all(printable.encode_utf8(&mut buffer).as_bytes())?;
            }
        }
    }
    sink.write_all(b"\"")
}

/// Atomically publish the canonical report document as one terminal file: a sibling temp
/// file is written with the streamed canonical bytes, flushed/fsynced and renamed over the
/// target. The MCP field-range pager therefore always sees either the previous or the new
/// complete canonical JSON, never a partially written page source. Field order, bytes and
/// digest meaning are unchanged (the same canonical serialization is emitted).
fn save_report(path: &Path, report: &Json) -> Result<()> {
    save_report_document(path, report, &Spills::new())
}

fn save_report_document(path: &Path, report: &Json, spills: &Spills) -> Result<()> {
    use std::io::Write;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    if !parent.as_os_str().is_empty() {
        std::fs::create_dir_all(parent).map_err(|error| {
            EconError::InvalidInput(format!("cannot create {}: {error}", parent.display()))
        })?;
    }
    let file_name = path
        .file_name()
        .ok_or_else(|| EconError::InvalidInput(format!("{} has no file name", path.display())))?;
    let temp = parent.join(format!(
        "{}.tmp-{}-{}",
        file_name.to_string_lossy(),
        std::process::id(),
        crate::jsonutil::now_ns()
    ));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)?;
        {
            let mut sink = std::io::BufWriter::with_capacity(64 * 1024, &mut file);
            report_rows::write_document(&mut sink, report, spills)?;
            sink.flush()?;
        }
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temp);
        return Err(EconError::InvalidInput(format!(
            "cannot write {}: {error}",
            path.display()
        )));
    }
    Ok(())
}

fn run_plan_config(config: &BacktestConfig, capture: Capture,callback:Option<myrmeon_core::strategy::custom::External>) -> Result<(Json, Spills)> {
    let runs = config.runs.max(1);
    let mut digests = Vec::new();
    let mut first = None;
    let mut aborted_runs: Vec<Json> = Vec::new();
    for run_index in 0..runs {
        let (summary, spills) = run_plan_inner(
            config,
            config.mode,
            PlanExecutionModel::SimulatedIoc,
            if config.mode == Mode::Paper && config.prediction_settlement.is_some() {
                PlanDriverBoundary::PaperPersisted
            } else {
                PlanDriverBoundary::Backtest
            },
            false,
            capture,
            callback,
        )?;
        digests.push(
            Json::object()
                .set("execution_digest", summary.report.get("execution_digest").cloned().unwrap_or(Json::Null))
                .set("ledger_digest", summary.report.get("ledger_digest").cloned().unwrap_or(Json::Null))
                .set("component_digest", Json::str(summary.component_digest.clone()))
                .set("intent_digest", Json::str(summary.intent_digest.clone()))
                .set(
                    "economic_semantic_digest",
                    Json::str(summary.economic_digest.clone()),
                ),
        );
        let outcome = summary.report.get("outcome").cloned().unwrap_or(Json::Null);
        if outcome.get("status").and_then(Json::as_str) == Some("ABORTED") {
            aborted_runs.push(
                Json::object()
                    .set("run", Json::int(run_index as i64))
                    .set(
                        "reason",
                        Json::str(
                            outcome
                                .get("reason")
                                .and_then(Json::as_str)
                                .unwrap_or("UNKNOWN"),
                        ),
                    )
                    .set("detail", outcome.get("detail").cloned().unwrap_or(Json::Null)),
            );
        }
        if first.is_none() {
            first = Some((summary.report, spills));
        }
    }
    let deterministic = digests.windows(2).all(|pair| pair[0] == pair[1]);
    let (mut report, spills) = first.expect("at least one run");
    let (status, reason) = if !deterministic {
        ("ABORTED", "NON_DETERMINISTIC".to_string())
    } else if let Some(first_abort) = aborted_runs.first() {
        (
            "ABORTED",
            first_abort
                .get("reason")
                .and_then(Json::as_str)
                .unwrap_or("EARLY_TERMINATION")
                .to_string(),
        )
    } else {
        ("COMPLETE", "NONE".to_string())
    };
    let outcome = outcome_json(
        status,
        &reason,
        Json::object()
            .set("runs", Json::int(runs as i64))
            .set("non_deterministic", Json::Bool(!deterministic))
            .set("aborted_runs", Json::array(aborted_runs)),
    );
    report = report
        .set("runs", Json::int(runs as i64))
        .set("run_digests", Json::array(digests))
        .set("deterministic", Json::Bool(deterministic))
        .set("outcome", outcome);
    Ok((report, spills))
}

/// Run the backtest `runs` times and verify deterministic equality.
pub fn run(config_path: &Path, output: Option<&Path>) -> Result<Json> {
    let config = BacktestConfig::load(config_path)?;
    if config.component_plan.is_some() {
        let (report, spills) = run_plan_config(&config, Capture::Resident,None)?;
        if let Some(path) = output {
            save_report_document(path, &report, &spills)?;
        }
        return Ok(report);
    }
    run_legacy_config(config, output)
}

/// An explicit local research driver owns the callback. The strategy has no
/// ability to choose an executable, file path, mode or destination.
pub fn run_external(config_path:&Path, output:&Path, callback:myrmeon_core::strategy::custom::External)->Result<Json>{
    let config=BacktestConfig::load(config_path)?;
    if config.mode!=Mode::Backtest || config.component_plan.is_none() || !config.program.requires_external_strategy(){
        return Err(EconError::Unsupported("expected a Python component-plan backtest"));
    }
    let (report,spills)=run_plan_config(&config,Capture::Spill,Some(callback))?;
    save_report_document(output,&report,&spills)?;
    Ok(report.get("outcome").cloned().unwrap_or(Json::Null))
}

/// Stream the CLI report to the requested file and stdout, then return only the outcome.
/// The file contains canonical bytes and stdout adds the CLI's trailing newline.
pub fn run_report(config_path: &Path, output: Option<&Path>, stdout: &mut impl std::io::Write) -> Result<Json> {
    let config = BacktestConfig::load(config_path)?;
    let (report, spills) = if config.component_plan.is_some() {
        run_plan_config(&config, Capture::Spill,None)?
    } else {
        (run_legacy_config(config, None)?, Spills::new())
    };
    if let Some(path) = output {
        save_report_document(path, &report, &spills)?;
    }
    report_rows::write_document(stdout, &report, &spills).map_err(report_rows::report_io)?;
    stdout.write_all(b"\n").map_err(report_rows::report_io)?;
    stdout.flush().map_err(report_rows::report_io)?;
    Ok(report.get("outcome").cloned().unwrap_or(Json::Null))
}

fn run_legacy_config(config: BacktestConfig, output: Option<&Path>) -> Result<Json> {
    let retained_window = config.research_window
        .map(|(start, end)| (config.warmup_start_ns.unwrap_or(start), end));
    let mut dataset = load_dataset(Path::new(&config.dataset), retained_window)?;
    let input_digest = dataset.dataset_digest.hex();
    config.verify_input("dataset", &input_digest)?;
    let source_bounds = vec![(
        "dataset".to_owned(), dataset.first_observed_ns, dataset.last_observed_ns, input_digest,
    )];
    if config.research_window.is_some_and(|(start, _)| {
        dataset.selected.bounds.is_none_or(|(_, last)| last < start)
    }) {
        return Err(EconError::InvalidInput("DATA_QUALITY_NOT_ACCEPTED: no events in execution interval".into()));
    }
    let legacy_quality = legacy_data_quality(&config, &dataset);
    let data_quality = finalize_data_quality(&config, &legacy_quality)?;
    let row_count = dataset.selected.count;
    let runs = config.runs.max(1);
    let mut digests = Vec::new();
    let mut first = None;
    let mut aborted_runs: Vec<Json> = Vec::new();
    for run_index in 0..runs {
        let output = run_once(&config, &mut dataset, data_quality.clone())?;
        digests.push(
            Json::object()
                .set("event_stream_digest", Json::str(output.event_digest.clone()))
                .set("ledger_digest", Json::str(output.ledger_digest.clone())),
        );
        let outcome = output
            .summary
            .get("outcome")
            .cloned()
            .unwrap_or(Json::Null);
        if outcome.get("status").and_then(Json::as_str) == Some("ABORTED") {
            aborted_runs.push(
                Json::object()
                    .set("run", Json::int(run_index as i64))
                    .set(
                        "reason",
                        Json::str(
                            outcome
                                .get("reason")
                                .and_then(Json::as_str)
                                .unwrap_or("UNKNOWN"),
                        ),
                    ).set("detail", outcome.get("detail").cloned().unwrap_or(Json::Null)),
            );
        }
        if first.is_none() {
            first = Some(output);
        }
    }
    let deterministic = digests
        .windows(2)
        .all(|pair| pair[0] == pair[1]);
    let first = first.expect("at least one run");
    let mut report = first.summary;
    let (status, reason) = if !deterministic {
        ("ABORTED", "NON_DETERMINISTIC".to_owned())
    } else if let Some(first_abort) = aborted_runs.first() {
        ("ABORTED", first_abort.get("reason").and_then(Json::as_str).unwrap_or("EARLY_TERMINATION").to_owned())
    } else {
        ("COMPLETE", "NONE".to_owned())
    };
    let outcome = outcome_json(
        status,
        &reason,
        Json::object()
            .set("runs", Json::int(runs as i64))
            .set("non_deterministic", Json::Bool(!deterministic))
            .set("aborted_runs", Json::array(aborted_runs))
            .set(
                "input",
                Json::object()
                    .set("dataset_rows", Json::int(row_count as i64))
                    .set(
                        "dataset_rows_decoded",
                        Json::int(dataset.input_rows_total as i64),
                    )
                    .set(
                        "skipped_blank_lines",
                        Json::int(dataset.skipped_blank_lines as i64),
                    )
                    .set(
                        "accounting",
                        Json::str(
                            "Decoded rows cover the archive. Dataset rows cover the requested execution and declared warmup interval.",
                        ),
                    ),
            ),
    );
    report = report
        .set("runs", Json::int(runs as i64))
        .set("run_digests", Json::array(digests))
        .set("deterministic", Json::Bool(deterministic))
        .set("outcome", outcome);
    let first_at = first.progress.warmup.first.or(first.progress.execution.first);
    let last_at = first.progress.execution.last.or(first.progress.warmup.last);
    let scope = render_research_scope(&config, &source_bounds, first.progress);
    let data_quality=disclose_scope(report.get("data_quality").cloned().unwrap_or(Json::Null),&scope,status!="COMPLETE");
    report=report.set("data_quality",data_quality)
        .set("logical_time",Json::object().set("timeline",Json::str(&config.timeline))
            .set("first_available_at_ns",first_at.map(Json::int).unwrap_or(Json::Null))
            .set("last_available_at_ns",last_at.map(Json::int).unwrap_or(Json::Null)))
        .set("research_window",scope).set("effective_configuration",config.effective_settings());
    if let Some(path) = output {
        save_report(path, &report)?;
    }
    Ok(report)
}

/// Convenience: reconcile the backtest ledger against the venue tape is covered by the
/// live/paper components; this helper exposes the observed-state type for adapters.
pub fn observed_state(trades: Vec<myrmeon_core::simulation::VenueTrade>) -> ObservedVenueState {
    ObservedVenueState {
        trades,
        open_client_order_ids: Vec::new(),
    }
}



#[cfg(test)]
mod round9_final_trace_tests {
    use super::*;

    thread_local! {
        static QUEUE: std::cell::Cell<(usize, usize, usize)> = const { std::cell::Cell::new((0,0,0)) };
    }
    pub(super) fn record_queue(before: usize, after: usize) {
        let (calls, peak, retained) = QUEUE.get();
        QUEUE.set((calls + usize::from(before > 0), peak.max(before), retained.max(after)));
    }

    #[test]
    fn callback_free_replay_drains_after_each_batch_and_preserves_digests() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/replay-paper/configs/replay-no-future-leak.json");
        let mut config = BacktestConfig::load(&path).unwrap();
        assert!(!config.program.custom().is_some_and(|s| s.events));
        config.include_semantic_trace = false;
        QUEUE.set((0, 0, 0));
        let (off, _) = run_plan_config(&config, Capture::Discard, None).unwrap();
        let (calls, peak, retained) = QUEUE.get();
        assert!(calls > 1 && peak > 0 && retained == 0,
            "queued batches {calls}, peak {peak}, retained {retained}");
        let (report, _) = run_plan_config(&config, Capture::Resident, None).unwrap();
        config.include_semantic_trace = true;
        let (on, _) = run_plan_config(&config, Capture::Resident, None).unwrap();
        assert!(off.get("economic_trace").is_none());
        assert!(report.get("economic_trace").is_none());
        assert_eq!(report.get("run_digests"), on.get("run_digests"));
        // Discard omits the order and fill rows included in execution_digest.
        let runs = |doc: &Json| doc.get("run_digests").unwrap().as_array().unwrap().to_vec();
        assert_eq!(runs(&off).len(), config.runs as usize);
        for (a, b) in runs(&off).iter().zip(runs(&report)) {
            for key in ["ledger_digest", "intent_digest", "economic_semantic_digest", "component_digest"] {
                assert_eq!(a.get(key).unwrap(), b.get(key).unwrap());
            }
        }
    }

    #[test]
    fn round9_final_trace_digest_matches_canonical_array_without_retaining_rows() {
        let mut rows = vec![Json::Null, Json::Bool(true), Json::int(-12), Json::str("comma,\nquote\"中文")];
        rows.extend((0..10_000).map(|i| Json::object().set("z", Json::int(i)).set("a", Json::str("x"))));
        for slice in [&rows[..0], &rows[..1], rows.as_slice()] {
            let expected = Digest::of_json(&Json::array(slice.to_vec())).hex();
            assert_eq!(semantic_digest(slice), expected);
            for retain in [false, true] {
                let mut trace = TraceRows::new(if retain { Capture::Resident } else { Capture::Discard });
                for row in slice { trace.push(row.clone()).unwrap(); }
                let (actual, stored) = trace.finish().unwrap();
                let stored = stored.into_memory();
                assert_eq!(actual, expected);
                if retain { assert_eq!(stored.as_slice(), slice); } else { assert!(stored.is_empty()); }
            }
        }
    }

    #[test]
    fn round9_task14_legacy_jsonl_keeps_only_window_and_fingerprints_full_input() {
        use std::io::Write;

        let path = std::env::temp_dir().join(format!(
            "round9-legacy-window-{}-{}.jsonl", std::process::id(), crate::jsonutil::now_ns()
        ));
        let mut file = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
        write!(file, "# Recorded books\r\n\r\n").unwrap();
        for ts in 0..10_000 {
            write!(file, "{{\"ts_ns\":{ts},\"bids\":[],\"asks\":[],\"extra\":true}}\r\n").unwrap();
        }
        write!(file, "{{\"ts_ns\":10000,\"bids\":[],\"asks\":[]}}").unwrap();
        drop(file);
        let bytes = std::fs::read(&path).unwrap();
        let mut dataset = load_dataset(&path, Some((4000, 4002))).unwrap();
        assert_eq!(dataset.dataset_digest, Digest::of(&bytes));
        assert_eq!((dataset.first_observed_ns, dataset.last_observed_ns), (0, 10_000));
        assert_eq!(dataset.input_rows_total, 10_001);
        assert_eq!(dataset.skipped_blank_lines, 2);
        assert_eq!(dataset.selected.count, 3);
        let mut rows = LegacyRows::new(&mut dataset.input, &dataset.selected).unwrap();
        for expected in [4000, 4001, 4002] {
            assert_eq!(rows.next_row().unwrap().unwrap().ts_ns, expected);
        }
        rows.finish(&dataset.selected).unwrap();
        drop(dataset.input);
        assert_eq!(dataset.unknown_field_rows, 3);
        assert_eq!(dataset.unknown_fields.get("extra"), Some(&3));
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, "\n{{\"ts_ns\":10001,\"asks\":[]}}").unwrap();
        assert!(matches!(
            load_dataset(&path, Some((4000, 4002))),
            Err(EconError::InvalidJson(message)) if message == "missing bids"
        ));
        drop(file);
        std::fs::remove_file(path).unwrap();
    }


    /// T14 report path: the streaming canonical writer is byte-identical to the canonical
    /// serializer and publishes one terminal file; a trace-off report builds no detail
    /// arrays; multi-run digests are recomputed per run; the written report file equals the
    /// canonical bytes of the returned report.
    #[test]
    fn round9_final_streaming_report_writer_is_byte_identical_and_trace_off_has_no_arrays() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("task14-tests");
        let directory = root.join(format!("writer-{}", crate::jsonutil::now_ns()));
        std::fs::create_dir_all(&directory).unwrap();
        let mut rows = vec![
            Json::Null,
            Json::Bool(true),
            Json::Bool(false),
            Json::int(i64::MIN),
            Json::int(i64::MAX),
            Json::str("quote\"backslash\\newline\ncontrol\u{1}中文"),
        ];
        rows.extend((0..500).map(|i| Json::object().set("z", Json::int(i)).set("a", Json::str("x,\"y\""))));
        let document = Json::object()
            .set("schema", Json::str("task14-report/1"))
            .set("nested", Json::object().set("b", Json::array(Vec::new())).set("a", Json::Null))
            .set("rows", Json::array(rows));
        let path = directory.join("report.json");
        save_report(&path, &document).unwrap();
        let written = std::fs::read(&path).unwrap();
        assert_eq!(written, document.canonical_bytes());
        assert_eq!(Json::parse(std::str::from_utf8(&written).unwrap()).unwrap(), document);
        // Exactly one terminal report file: the sibling temp file was renamed away.
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
        std::fs::remove_dir_all(&directory).unwrap();

        let configs = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests").join("fixtures").join("replay-paper").join("configs");
        // Trace-off CLI/report path: no detail arrays are built or retained.
        let trace_off = root.join(format!("trace-off-{}", crate::jsonutil::now_ns()));
        std::fs::create_dir_all(&trace_off).unwrap();
        let out = trace_off.join("report.json");
        let report = run(&configs.join("replay-gap-accepted.json"), Some(&out)).expect("trace-off backtest");
        for key in ["component_trace", "intent_trace", "economic_trace"] {
            assert!(report.get(key).is_none(), "trace-off report must not build {key}");
        }
        assert_eq!(std::fs::read(&out).unwrap(), report.canonical_bytes());
        let input = report.get("input").expect("input accounting");
        assert_eq!(input.get("sequential_passes").and_then(Json::as_i64), Some(2));
        assert_eq!(input.get("decoded_rows").and_then(Json::as_i64), Some(2 * 597));
        let dataset = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures")
            .join("replay-paper").join("fixtures").join("gap-dataset.jsonl");
        let file_len = std::fs::metadata(&dataset).unwrap().len() as i64;
        assert_eq!(input.get("bytes_identity_read").and_then(Json::as_i64), Some(2 * file_len));
        std::fs::remove_dir_all(&trace_off).unwrap();

        let mut stdout = Vec::new();
        let outcome = run_report(&configs.join("replay-gap-accepted.json"), None, &mut stdout).unwrap();
        let streamed = Json::parse(std::str::from_utf8(&stdout).unwrap()).unwrap();
        assert_eq!(streamed.get("outcome"), Some(&outcome));
        for key in ["component_trace", "intent_trace", "economic_trace"] {
            assert!(streamed.get(key).is_none(), "trace-off stream must not emit {key}");
        }
        assert_eq!(without_timing(streamed), without_timing(report));

        // Multi-run: every run re-decodes the frozen input and recomputes its digest.
        let trace_on = root.join(format!("trace-on-{}", crate::jsonutil::now_ns()));
        std::fs::create_dir_all(&trace_on).unwrap();
        let out = trace_on.join("report.json");
        let report = run(&configs.join("replay-no-future-leak.json"), Some(&out)).expect("trace-on backtest");
        let digests = report.get("run_digests").and_then(Json::as_array).expect("run_digests");
        assert_eq!(digests.len(), 2);
        assert_eq!(digests[0], digests[1]);
        assert!(report.get("component_trace").and_then(Json::as_array).is_some_and(|rows| !rows.is_empty()));
        assert_eq!(std::fs::read(&out).unwrap(), report.canonical_bytes());
        let mut stdout = Vec::new();
        let outcome = run_report(&configs.join("replay-no-future-leak.json"), Some(&out), &mut stdout).unwrap();
        let written = std::fs::read(&out).unwrap();
        assert!(stdout.ends_with(b"\n"));
        assert_eq!(written, stdout[..stdout.len() - 1]);
        let streamed = Json::parse(std::str::from_utf8(&written).unwrap()).unwrap();
        assert_eq!(written, streamed.canonical_bytes());
        assert_eq!(streamed.get("outcome"), Some(&outcome));
        assert_eq!(without_timing(streamed), without_timing(report));
        std::fs::remove_dir_all(&trace_on).unwrap();
    }

    fn without_timing(mut doc: Json) -> Json {
        match &mut doc {
            Json::Object(fields) => {
                for key in ["wall_ns", "market_events_per_wall_second"] {
                    fields.remove(key);
                }
                for value in fields.values_mut() {
                    *value = without_timing(std::mem::replace(value, Json::Null));
                }
            }
            Json::Array(rows) => {
                for row in rows {
                    *row = without_timing(std::mem::replace(row, Json::Null));
                }
            }
            _ => {}
        }
        doc
    }
}
