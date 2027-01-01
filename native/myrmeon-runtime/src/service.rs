//! Trusted Rust Trading Service: one Economic Core owner per risk domain plus the
//! co-located, independently implemented Gateway actual writer (`gateway.rs`) fed by the
//! controlled native venue adapter (`adapter.rs`).
//!
//! # Recovery / gateway / STOP integration (review items R01, R03, R04)
//!
//! * **R01 - real recovery wiring.** The inline writer (`GatewayGate` / `GatewayOrder` /
//!   `spawn_gateway`) is gone. Approved orders are handed to
//!   [`crate::gateway::GatewayWriter`] and the venue connection is owned by
//!   [`crate::adapter::VenueAdapter`]. On a restart the Economic Core is restored from the
//!   Journal's durable prefix + the independent venue trade tape
//!   ([`crate::recovery::restore_economic_state`]) in the documented order:
//!
//!   1. construct the core and install the static opening balances/allocations/inventory;
//!   2. run recovery **before** any economic event is produced;
//!   3. adopt the new stream epoch;
//!   4. apply the local durable-STOP policy;
//!   5. keep the Gateway gate closed until the restore is complete (and, for a restart,
//!      until a trusted recovery approval is consumed);
//!   6. continue the economic sequence from `durable_prefix + 1` (the Core already sits on
//!      the replayed prefix, so the next event continues it).
//!
//!   Recovery approval is only accepted when `economic_restore_complete` is true, and every
//!   Core authorization-generation bump is published to the Gateway before it may write
//!   again: the writer re-checks the generation at the final write boundary.
//!
//! * **R03 - scoped STOP, no global lock across IO.** The STOP command is bound to this
//!   service's management scope/tag (`<venue>-<instrument>`) and mode; a command for
//!   another scope is refused with a named reason and closes nothing. The in-memory gate
//!   ([`crate::gateway::GatewayWriter::stop`]) closes first and is linearised against the
//!   only wire writer; the service loop never holds a runtime mutex across network I/O
//!   (there is no global runtime lock: the single service thread owns the Core, the venue
//!   adapter owns its own write stream mutex, the Gateway owns the lane gate). After STOP
//!   the only send-capable component observes the closed lane gate, queued orders are
//!   proven locally-not-sent (`PROVEN_NOT_SENT`/`stop-closed`, no wire bytes), and orders
//!   approved under an old authorization generation are fenced at the final write boundary
//!   (`STALE_AUTH_GENERATION`). Exchange rejections after a real send keep their
//!   `WRITER_STARTED`/`HANDED_OFF` facts and their UNKNOWN/report outcome.
//!
//! * **R04 - durable STOP revoke and trusted recovery approval.** The STOP durable record
//!   is written with an fsync'd temp file + atomic rename + read-back verification
//!   ([`crate::jsonutil::save_durable`]). If that fails the service answers with a named
//!   failure (`DURABLE_REVOKE_FAILED: ...`, `durable_ack: false`) and keeps the in-memory
//!   gate closed - it never sends a fake durable ACK. Recovery verifies the `approval_ref`
//!   against a trusted, service-configured approval store (not merely "non-empty") and
//!   durably consumes it before reopening; unknown/expired/replayed/wrong-scope approvals
//!   are refused with named reasons.
//!
//! The Service never sends an order itself and never accepts an order from a management
//! path: workers propose, the Core approves, the Gateway writes, the venue reports.

use crate::adapter;
use crate::faults;
use crate::gateway;
use crate::journal::JournalOutbox;
use crate::journal::paper_namespace;
use crate::jsonutil;
use crate::market_publication::{MarketTicket, MarketWrite};
use crate::protocol;
use crate::recovery;
use myrmeon_core::core::{EconomicCore, EconomicCoreConfig};
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::{
    Action, ControlAction, ControlCommand, DecisionProposal, DecisionReceipt, Disposition, DomainEvent,
    MarketCut, TransportFact, VenueReport,
};
use myrmeon_core::fixed::{Bps, Cash, Price, Qty};
use myrmeon_core::ids::{
    AccountId, AssetId, Digest, InstrumentId, LogicalRunId, Mode, Product, RiskDomainId, ScopeId, StrategyId,
};
use myrmeon_core::json::Json;
use myrmeon_core::market::{
    AdapterCapability, ChannelKind, NormalizedMarketEvent, QualityStatus, SourceBinding,
};
use myrmeon_core::multidomain::{
    AuthenticatedSession, CrossDomainRule, DomainAdmission, SharedBehaviorOwner, MultiDomain, StrategyDomainAuthorization, TrustedDomainConfig,
};
use myrmeon_core::risk::{CapitalAuthorization, RiskLimits};
use myrmeon_core::time::{AuthorityClock, AuthorityClockHandle, LogicalTime, MonoTime, TimelineId};
use myrmeon_platform::clock::boot_namespace;
use myrmeon_platform::ipc::{
    bind, handshake_server_if, read_frame, set_timeouts, write_frame, PeerRole,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Write;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Schema of the trusted recovery-approval store fixture.
#[path = "service_lifecycle.rs"]
mod lifecycle;
pub use lifecycle::covered_paper::run_local as run_local_covered_paper;
#[cfg(all(test, feature = "capital-controlled-fixtures"))]
pub(crate) use lifecycle::cash_fixture_review;
#[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
pub use lifecycle::covered_paper;
#[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
pub(crate) use lifecycle::resume::receipt_recovery::{
    checkpoint as match_receipt_checkpoint, report as stopped_receipt_report,
};
#[cfg(test)]
mod paper_recovery_cuts;
#[cfg(all(test, feature = "paper-fee-fixtures"))]
pub(crate) mod suffix_reader {
    use super::*;

    // Opening a live store may create or repair files. Use its parsers only.
    pub(crate) fn metadata() -> Result<Option<(u64, u64)>> {
        InputSuffixStore::read_meta(Path::new("."))
    }

    pub(crate) fn frame(line: &[u8]) -> Result<(u64, Vec<u8>)> {
        parse_suffix_line(line)
    }
}
#[path = "service/capital.rs"]
mod capital;
mod execution_gaps;
pub(crate) mod independent_spot;
#[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
pub(crate) use capital::cold_sale::{RecoveredPermit, ConsentFiles};
mod protection;
mod responsibility;
#[path = "service_order_archive.rs"]
mod order_archive;
#[path = "paper_view.rs"]
mod paper_view;
#[path = "service_paper_margin.rs"]
mod paper_margin;
#[cfg(windows)]
use crate::service_winsock_send as winsock_send;
#[cfg(feature = "polymarket-native")]
mod prediction_redemption;
#[cfg(feature = "polymarket-native")]
mod prediction_startup;

pub const APPROVAL_STORE_SCHEMA: &str = "myrmeon-recovery-approval-store/1";

/// Environment variable that enables the optional diagnostics JSONL trace.
pub const TRACE_ENV: &str = crate::product_env::TRACE_DIR;
/// Service trace file name inside `MYRMEON_TRACE_DIR` (consumed by the replay-paper agent).
pub const TRACE_FILE: &str = "service-trace.jsonl";
/// Bounded service trace queue: diagnostics may drop (and count) but never block.
const TRACE_QUEUE: usize = 8192;

/// A data-authorized public market source for this lane. Execution authority stays with
/// the lane's product; a Spot lane may consume authorized Perp market data (funding etc.)
/// without obtaining any Perp execution permission.
#[derive(Debug, Clone)]
pub struct MarketSource {
    pub venue: String,
    pub product: Product,
    pub instrument: String,
    pub authorized_scope: String,
    pub channels: Vec<ChannelKind>,
}

impl MarketSource {
    pub fn scope(&self) -> String {
        format!("{}-{}", self.venue, self.instrument)
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("venue", Json::str(self.venue.clone()))
            .set("product", Json::str(self.product.as_str()))
            .set("instrument", Json::str(self.instrument.clone()))
            .set("authorized_scope", Json::str(self.authorized_scope.clone()))
            .set(
                "channels",
                Json::array(
                    self.channels
                        .iter()
                        .map(|channel| Json::str(channel.as_str()))
                        .collect(),
                ),
            )
    }
}

fn parse_market_sources(
    value: &Json,
    default_venue: &str,
    default_product: Product,
    default_instrument: &str,
) -> Result<Vec<MarketSource>> {
    let Some(sources) = value.get("market_sources") else {
        // Backward-compatible default: the execution lane itself is an authorized data
        // source for the channels the compact/typed market transport can carry.
        return Ok(vec![MarketSource {
            venue: default_venue.to_string(),
            product: default_product,
            instrument: default_instrument.to_string(),
            authorized_scope: "data:controlled:read".into(),
            channels: vec![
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
        }]);
    };
    let items = sources
        .as_array()
        .ok_or_else(|| EconError::InvalidJson("market_sources must be an array".into()))?;
    let mut parsed = Vec::new();
    for item in items {
        let channels = match item.get("channels") {
            Some(Json::Array(channels)) => channels
                .iter()
                .map(|channel| {
                    channel
                        .as_str()
                        .ok_or_else(|| EconError::InvalidJson("channel is not a string".into()))
                        .and_then(ChannelKind::parse)
                })
                .collect::<Result<Vec<_>>>()?,
            None => vec![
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
            Some(_) => {
                return Err(EconError::InvalidJson(
                    "market_sources.channels must be an array".into(),
                ))
            }
        };
        parsed.push(MarketSource {
            venue: jsonutil::string(item, "venue")?,
            product: Product::parse(item.config_str("product")?.unwrap_or("SPOT"))?,
            instrument: jsonutil::string(item, "instrument")?,
            authorized_scope: item.config_str("authorized_scope")?.unwrap_or("data:public:read")
                .to_string(),
            channels,
        });
    }
    Ok(parsed)
}

/// Original ownership only. It says nothing about the current balance, a
/// grant's remaining limit, a delegated session or permission to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OpeningBook {
    DeskTickets,
    Static(StrategyId),
    #[cfg(feature = "capital-controlled-fixtures")]
    ControlledFixture,
}

#[derive(Debug, Clone)]
pub struct ServiceConfig {
    #[cfg(feature = "interval")]
    pub interval_paper: Option<Json>,
    #[cfg(feature="interval")]
    pub rolling_source: Option<Json>,
    #[cfg(feature="interval")]
    rolling_opening:Option<Json>,
    pub execution_authorizations: Vec<myrmeon_core::strategy::ExecutionAuthorization>,
    pub fixed_usdm_books: bool,
    pub spot_instruments: BTreeMap<String, (String, BTreeSet<String>)>,
    pub spot_fees: myrmeon_core::event::SpotFeePolicy,
    pub mode: Mode,
    pub bind: String,
    pub token: String,
    pub control_token: String,
    pub boot_file: PathBuf,
    pub logical_run: String,
    pub timeline: String,
    pub domain_id: String,
    pub risk_domain: String,
    pub venue_name: String,
    pub account: String,
    pub instrument: String,
    pub product: Product,
    pub perp_margin: myrmeon_core::perp::PerpMarginParams,
    pub perp_hedge_mode: bool,
    pub perp_execution_policies: Vec<myrmeon_core::perp_execution::PerpExecutionPolicy>,
    pub cut_deadline_ns: i64,
    pub base: String,
    pub quote: String,
    pub fee_bps: Bps,
    pub limits: RiskLimits,
    pub personal_wallet_cash: bool,
    pub capital: CapitalAuthorization,
    pub(crate) opening_book: Option<OpeningBook>,
    pub(crate) controlled_spot_digest: Option<Digest>,
    pub(crate) controlled_prediction_digest: Option<Digest>,
    #[cfg(feature = "capital-controlled-fixtures")]
    pub(crate) capital_fixture: Option<(Digest, PathBuf)>,
    pub client_namespace: String,
    pub order_deadline_ns: i64,
    pub risk_contract_version: String,
    split_buy_fee: bool,
    pub execution_risk: Option<Json>,
    pub balances: Vec<(String, Cash)>,
    pub allocations: Vec<(String, String, Cash)>,
    pub inventory: Vec<(String, String, Cash, Cash)>,
    pub venue_addr: String,
    pub venue_token: String,
    pub(crate) live_config_digest: Option<Digest>,
    pub(crate) paper_service_digest: Option<Digest>,
    pub(crate) live_opening_digest: Option<Digest>,
    pub(crate) account_origin: Digest,
    live_programs: BTreeMap<StrategyId, Digest>,
    live_strategy_expiries: BTreeMap<StrategyId, i64>,
    single_contract: Option<SingleContract>,
    pub binance: Option<crate::binance::NativeConfig>,
    pub polymarket: Option<Json>,
    pub journal_addr: String,
    pub journal_token: String,
    pub ready_file: PathBuf,
    pub status_file: PathBuf,
    pub stop_file: PathBuf,
    pub allow_auto_recovery: bool,
    pub rate_capacity: u64,
    pub rate_refill_per_second: u64,
    /// Management scope/tag of this execution lane: `<venue>-<instrument>`.
    pub scope: ScopeId,
    /// Raw `recovery` block of the service config (PostgreSQL read path, venue tape,
    /// trusted approval store). `None` means a restart stays fail-closed.
    pub recovery: Option<Json>,
    /// Trusted recovery-approval store path (`recovery.approval_file`). The service reads
    /// it from its own config, never from the control message.
    pub recovery_approval_file: Option<PathBuf>,
    pub strategy_management: Option<Json>,
    /// Authorized public data sources (venue/product/instrument/channels). Execution
    /// authority remains the lane's product; a Spot lane may consume authorized Perp
    /// market data without any Perp execution permission.
    pub market_sources: Vec<MarketSource>,
}

fn cash_map(value: &Json) -> Result<Vec<(String, Cash)>> {
    value
        .as_object()
        .ok_or_else(|| EconError::InvalidJson("balances must be an object".into()))?
        .iter()
        .map(|(asset, amount)| {
            Ok((
                asset.clone(),
                Cash::parse(
                    amount
                        .as_str()
                        .ok_or_else(|| EconError::InvalidJson("balance must be string".into()))?,
                )?,
            ))
        })
        .collect()
}

const ACCOUNT_SCHEMA: &str = "myrmeon-account/2";

impl ServiceConfig {
    // Version the existing durable epoch even when the account has never traded.
    // A changed origin must never replay a valid journal onto a different opening.
    fn epoch_record(&self, epoch: u64) -> Json {
        let record = Json::object().set("schema", Json::str(ACCOUNT_SCHEMA))
            .set("origin", Json::str(self.account_origin.hex()))
            .set("epoch", Json::int(epoch as i64));
        let record = if self.split_buy_fee {
            record.set("paper_fee_policy", Json::str("SPLIT_BUY_TERMINAL_V1"))
        } else { record };
        match self.recovery.as_ref().and_then(|r| r.get("controlled_spot_archive_sha256")) {
            Some(pin) => record.set("controlled_spot_archive_sha256", pin.clone()),
            None => record,
        }
    }

    fn archive_only(&self) -> bool {
        #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
        {self.recovery.as_ref().is_some_and(|r|r.get("controlled_spot_archive_sha256").is_some())}
        #[cfg(not(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures")))]
        {false}
    }

    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    fn controlled_spot_approval(&self) -> Option<String> {
        self.capital_fixture.as_ref().filter(|_|
            self.mode == Mode::LiveControlled && self.product == Product::Spot
            && (matches!(self.opening_book, Some(OpeningBook::Static(_))) || self.archive_only())
            && self.binance.is_some()
        ).map(|(digest, _)| digest.hex())
    }

    pub(crate) fn read_epoch(&self) -> Result<u64> {
        client_session::native::validate(self)?;
        if let Some(value) = self.recovery.as_ref().and_then(|r| r.get("paper_client_range")) {
            if value.as_bool() != Some(false) && !client_session::applies(self) {
                return Err(EconError::Unsupported("paper_client_range requires a closed local PAPER Spot writer"));
            }
        }
        let path = self.status_file.with_extension("epoch");
        if !path.try_exists().map_err(|e| EconError::InvalidInput(e.to_string()))? {
            if self.status_file.try_exists().unwrap_or(true)
                || self.status_file.with_extension("strategy-stops.json").try_exists().unwrap_or(true)
            {
                return Err(EconError::Conflict { what: "prior Service epoch unavailable" });
            }
            return Ok(0);
        }
        let prior = jsonutil::load(&path)?;
        if prior.as_i64().is_some() {
            return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: legacy Service epoch"));
        }
        let epoch = prior.uint_field::<u64>("epoch")?;
        let expected = self.epoch_record(epoch);
        let expected = if prior.get(paper_namespace::FIELD).is_some() {
            expected.set(paper_namespace::FIELD, client_session::identity(self)?.pin())
        } else { expected };
        // A previous local reservation must not disappear by disabling the
        // restart policy. The writer verifies its contents against replay.
        let expected = match prior.get(client_session::FIELD) {
            Some(pin) if client_session::applies(self) || client_session::native::enabled(self) => expected.set(client_session::FIELD, pin.clone()),
            _ => expected,
        };
        // Older records still support normal replay. Only the two-feature static
        // Spot lane can carry the extra lease binding used for a zero-event cut.
        #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
        let expected = match prior.get("controlled_spot_owner") {
            Some(raw) if self.controlled_spot_approval().is_some() => {
                let digest = Digest::parse_hex(raw.as_str().unwrap_or(""))?;
                expected.set("controlled_spot_owner", Json::str(digest.hex()))
            }
            _ => expected,
        };
        if epoch == 0 || prior != expected {
            return Err(EconError::Conflict { what: "invalid prior Service epoch or opening identity" });
        }
        Ok(epoch)
    }

    pub(crate) fn controlled_fixture(&self) -> bool {
        #[cfg(feature = "capital-controlled-fixtures")]
        { self.opening_book == Some(OpeningBook::ControlledFixture) }
        #[cfg(not(feature = "capital-controlled-fixtures"))]
        { false }
    }

    fn verify_venue_binding(&self, binding: &Json) -> Result<()> {
        let bases = jsonutil::object(binding, "base_by_instrument")?;
        if binding.str_field("venue")? != self.venue_name
            || binding.str_field("account")? != self.account
            || binding.str_field("product")? != self.product.as_str()
            || binding.str_field("quote")? != self.quote
            || bases.str_field(&self.instrument)? != self.base
        {
            return Err(EconError::InvalidInput("simulated venue settlement binding disagrees with service".into()));
        }
        for (instrument, (base, _)) in &self.spot_instruments {
            if bases.str_field(instrument)? != base {
                return Err(EconError::InvalidInput(format!("simulated venue asset differs for {instrument}")));
            }
        }
        Ok(())
    }

    // Resolve the immutable owner once, without constructing a strategy.
    // A static strategy remains pinned to its original operator.
    fn desktop_opening(&self) -> Option<OpeningBook> {
        let enabled = self.mode == Mode::Live || self.controlled_spot_digest.is_some()
            || self.controlled_prediction_manual();
        #[cfg(feature="capital-controlled-fixtures")]
        let enabled = enabled || (self.mode == Mode::LiveControlled && self.capital_fixture.is_some());
        if !enabled || self.recovery.is_none() { return None; }
        let risk = self.execution_risk.as_ref()?;
        let operator = risk.str_field("manual_operator").ok()?;
        let watched = risk.bool_field("account_watch") == Ok(true);
        match self.execution_authorizations.as_slice() {
            [] if operator == "private-operator"
                && watched && risk.get("manual_exit").is_none()
                && self.single_contract.is_none() && !self.perp_hedge_mode
                && matches!(self.allocations.as_slice(), [(name, _, _)] if name == "desk-tickets")
                => Some(OpeningBook::DeskTickets),
            [grant] if operator == grant.authorization_ref && (risk.get("manual_exit").is_none() || watched)
                && (self.product != Product::Perpetual || !self.perp_hedge_mode &&
                    (!self.spot_instruments.is_empty() || self.fixed_usdm_books && watched))
                => Some(OpeningBook::Static(grant.strategy_id.clone())),
            _ => None,
        }
    }

    pub(crate) fn has_manual_book(&self) -> bool {
        self.opening_book == Some(OpeningBook::DeskTickets)
    }

    fn manual_orders_authorized(&self) -> bool {
        self.has_manual_book() && self.manual_operator().is_some()
    }

    fn principal_desk_owner(&self) -> bool {
        self.has_manual_book()
            && self.spot_fees == myrmeon_core::event::SpotFeePolicy::Quote
            && match self.product {
                Product::Spot => self.binance.is_some() && self.venue_name == "binance" && self.polymarket.is_none(),
                Product::PredictionClaim => self.venue_name == "polymarket" && self.quote == "pUSD"
                    && self.polymarket.is_some() && self.binance.is_none()
                    && matches!(self.allocations.as_slice(), [(_, asset, _)] if asset == &self.quote),
                _ => false,
            }
    }

    // Configuration scope only. The authenticated owner and each submission
    // must independently match the approved credential revision and service.
    pub(crate) fn live_desk_owner(&self) -> bool {
        self.mode == Mode::Live && self.principal_desk_owner()
            && self.live_config_digest.is_some() && self.live_opening_digest.is_some()
            && self.live_credential_ref().is_some()
    }

    pub(crate) fn controlled_desk_digest(&self) -> Option<Digest> {
        if self.mode != Mode::LiveControlled || !self.principal_desk_owner() {
            return None;
        }
        match self.product {
            Product::Spot => self.controlled_spot_digest,
            Product::PredictionClaim if self.controlled_prediction_manual() => self.controlled_prediction_digest,
            _ => None,
        }
    }

    pub(crate) fn accepts_principal_grant(&self, grant: &myrmeon_core::capital::CapitalGrant) -> bool {
        (self.mode == Mode::LiveControlled && self.principal_desk_owner()
            || self.live_desk_owner())
            && grant.principal == "private-operator"
            && (!grant.has_disabled_limit() || self.mode == Mode::LiveControlled
                && self.product == Product::Spot
                && grant.account_liability == myrmeon_core::capital::CapitalAccountLiability::AllocatedCapital)
            && grant.desk_source.as_ref().is_some_and(|source|
                source.matches_account(self.mode, &self.venue_name, self.product, &self.account, &self.quote))
    }

    // Both authenticated clients must see the same replayed instruments.
    // Adding a read route does not establish authority to trade it.
    pub(crate) fn binance_routes(&self, core: &EconomicCore) -> Result<Self> {
        let domain = &core.config().descriptor;
        if domain.mode != self.mode || domain.account.as_str() != self.account
            || domain.venue.as_str() != self.venue_name || domain.product != self.product
            || domain.instrument.as_str() != self.instrument || core.config().base.as_str() != self.base
            || core.config().quote.as_str() != self.quote {
            return Err(EconError::Conflict { what: "Binance account binding differs from replay" });
        }
        let mut expanded = self.clone();
        for (id, row) in core.personal_markets() {
            capital::add_binance_route(&mut expanded, id, row)?;
        }
        Ok(expanded)
    }

    // Watch and recovery must select the same narrow resource policy. This is
    // evaluated at initialization, never on the order-writing hot path.
    pub(crate) fn supports_scoped_desk(&self) -> bool {
        let margin = self.product == Product::Perpetual && self.venue_name == "binance"
            && self.binance.is_some() && self.fixed_usdm_books && !self.perp_hedge_mode
            && self.polymarket.is_none();
        self.manual_orders_authorized() && (self.principal_desk_owner() || margin)
            && (self.mode == Mode::LiveControlled || (self.mode == Mode::Live
                && self.live_config_digest.is_some() && self.live_opening_digest.is_some()
                && self.live_credential_ref().is_some()))
            && self.managed_personal_without_whole_account_witness()
    }

    pub(crate) fn fixed_margin_books(&self) -> bool {
        self.product == Product::Perpetual && self.fixed_usdm_books && !self.perp_hedge_mode
            && self.binance.is_some() && self.polymarket.is_none()
            && self.mode.uses_native_venue() && matches!(self.opening_book, Some(OpeningBook::Static(_)))
    }

    pub(crate) fn managed_personal_resource_scope(&self) -> bool {
        self.has_manual_book()
            && self.product == Product::PredictionClaim
            && self.polymarket.is_some()
            && self.binance.is_none()
            && self.managed_personal_without_whole_account_witness()
    }

    /// A configured whole-account witness remains authoritative. In particular,
    /// a pinned file is never silently bypassed when it is stale, missing or
    /// corrupt. The absent optional path (no pin) is the R1 current-resource path.
    fn managed_personal_without_whole_account_witness(&self) -> bool {
        let Some(recovery) = self.recovery.as_ref() else { return false; };
        match recovery::WitnessFile::configured(recovery) {
            Ok(None) => true,
            Ok(Some(file)) => file.reserved_only(),
            Err(_) => false,
        }
    }

    fn sole_execution_grant(&self) -> Option<&myrmeon_core::strategy::ExecutionAuthorization> {
        match self.execution_authorizations.as_slice() {
            [grant] => Some(grant),
            _ => None,
        }
    }

    fn original_book_owner(&self) -> Result<&str> {
        match &self.opening_book {
            Some(OpeningBook::DeskTickets) => Ok("desk-tickets"),
            Some(OpeningBook::Static(id)) => Ok(id.as_str()),
            _ => Err(EconError::Unsupported("PERSONAL_OWNER_BINDING_MISMATCH")),
        }
    }

    pub(crate) fn personal_books(&self) -> bool {
        self.original_book_owner().is_ok()
    }

    pub(crate) fn manual_operator(&self) -> Option<&str> {
        let id = self.execution_risk.as_ref()?.str_field("manual_operator").ok()?;
        (self.has_manual_book() || self.sole_execution_grant()
            .is_some_and(|grant| id.starts_with("operator-") && grant.authorization_ref == id))
            .then_some(id)
    }

    pub(crate) fn required_components(&self) -> Vec<&'static str> {
        let mut components = vec!["journal", "service", "reader"];
        if !self.execution_authorizations.is_empty() {
            components.push("worker");
        }
        components
    }

    pub(crate) fn account_only_recovery(&self) -> bool {
        self.recovery.is_some() && (self.single_contract.is_some() || self.personal_books())
    }

    pub(crate) fn verify_original_worker(&self, path: &Path) -> Result<()> {
        let worker = crate::worker::WorkerConfig::load(path)?;
        worker.manifest.verify()?;
        worker.program.verify(&worker.manifest)?;
        if worker.mode != self.mode || worker.service_addr != self.bind || worker.token != self.token
            || worker.boot_file != self.boot_file || worker.logical_run != self.logical_run
            || worker.venue != self.venue_name || worker.product != self.product || worker.instrument != self.instrument
            || worker.strategy_id != worker.manifest.strategy_id.as_str()
            || worker.manifest.order_deadline_ns.is_none()
            || !worker.manifest.mode_compat.iter().any(|mode| mode == self.mode.as_str())
            || !self.execution_authorizations.iter().any(|grant| grant.validate(&worker.manifest).is_ok())
            || self.live_programs.get(&worker.manifest.strategy_id) != Some(&worker.program.digest())
        {
            return Err(EconError::Unsupported("original Worker differs from its reviewed grant"));
        }
        Ok(())
    }

    pub(crate) fn live_grant_details(&self) -> Json {
        Json::array(self.execution_authorizations.iter().map(|grant| {
            let mut details = grant.to_json();
            if let Some(program) = self.live_programs.get(&grant.strategy_id) {
                details = details.set("program_digest", Json::str(program.hex()));
            }
            if let Some(&expiry) = self.live_strategy_expiries.get(&grant.strategy_id) {
                details = details.set("expires_at_ns", Json::int(expiry));
            }
            if let Some(contract) = self.single_contract.as_ref().filter(|contract| contract.strategy == grant.strategy_id) {
                details = details.set("single_execution_id", Json::str(&contract.id));
            }
            details
        }).collect())
    }

    pub(crate) fn live_credential_ref(&self) -> Option<crate::credentials::Reference> {
        self.binance.as_ref().and_then(|c| c.credential.clone()).or_else(|| self.polymarket.as_ref().and_then(|v| crate::credentials::Reference::parse(v).ok().flatten()))
    }

    // Do not derive authority from a retired opening, even with an existing approval.
    pub(crate) fn require_current_opening(value: &Json) -> Result<()> {
        if value.get("capital_management").is_some()
            || value.get("account_schema").is_some() && value.str_field("account_schema") != Ok(ACCOUNT_SCHEMA)
            || value.str_field("mode") == Ok("LIVE") && (value.str_field("account_schema") != Ok(ACCOUNT_SCHEMA)
            || value.get("execution_authorizations").and_then(Json::as_array)
                .is_some_and(|grants| grants.iter().any(|g| g.get("single_execution").is_some()
                    || g.str_field("strategy_id") == Ok("desk-tickets"))))
            || value.get("execution_risk").is_some_and(|risk| risk.str_field("manual_operator") == Ok("personal-order-v1"))
        {
            return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: retired account configuration or approval"));
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<ServiceConfig> {
        let value = jsonutil::load(path)?;
        Self::require_current_opening(&value)?;
        // The authenticated operator document pins all parameters except
        // the identities derived by the Service from official public data.
        let lane_identity = Digest::of_json(&value);
        #[cfg(feature="interval")]
        let rolling_source = crate::interval_rollover::authority::rolling(&value).then(||value.clone());
        #[cfg(feature = "interval")]
        let rolling_opening=if let Some(src)=&rolling_source {
            let path=PathBuf::from(src.str_field("status_file")?);
            let sealed=if path.with_extension("epoch").try_exists().map_err(|e|EconError::InvalidInput(e.to_string()))?{
                jsonutil::load(&path.with_extension("opening.json"))?
            }else{
                let proof=crate::interval_rollover::authority::discover(src,0).map_err(|e|EconError::InvalidInput(e.to_string()))?;
                Json::object().set("authority",Json::str(lane_identity.hex())).set("proof",Json::str(proof))
            };
            if sealed.str_field("authority")?!=lane_identity.hex(){return Err(EconError::Unsupported("rolling authority changed"));}
            Some(sealed)
        }else{None};
        #[cfg(feature="interval")]
        let value=if let Some(opening)=&rolling_opening {
            crate::interval_rollover::authority::derive_window(&value,0,opening.str_field("proof")?).map_err(|e|EconError::InvalidInput(e.to_string()))?
        }else if value.get("series_authority").is_some() {
            crate::interval_rollover::authority::expand(&value).map_err(|e|EconError::InvalidInput(e.to_string()))?
        } else {value};
        #[cfg(not(feature = "interval"))]
        if value.get("interval_paper").is_some() || value.get("series_authority").is_some() {
            return Err(EconError::Unsupported("interval Paper feature required"));
        }
        let domain = jsonutil::object(&value, "domain")?;
        let limits = jsonutil::object(&value, "limits")?;
        let max_open_orders = limits.uint_field::<usize>("max_open_orders")?;
        let capital = jsonutil::object(&value, "capital")?;
        let venue = jsonutil::object(&value, "venue")?;
        let requested_mode = value.str_field("mode")?;
        let requested_adapter = venue.config_str("adapter")?;
        let official = if requested_mode == "LIVE" {
            let site = crate::native_http::ProductionVenue::from_product(
                domain.str_field("venue")?, domain.config_str("product")?.unwrap_or("SPOT"),
            ).ok_or(EconError::Unsupported("unknown official venue/product"))?;
            // The local IPC currently authenticates with bearer tokens and carries no TLS.
            if !value.str_field("bind")?.parse::<std::net::SocketAddr>().is_ok_and(|a|a.ip().is_loopback())
                || !jsonutil::object(&value, "journal")?.str_field("addr")?.parse::<std::net::SocketAddr>().is_ok_and(|a|a.ip().is_loopback())
                || value.str_field("control_token")?.is_empty() || value.str_field("token")?.is_empty()
                || value.str_field("control_token")? == value.str_field("token")? {
                return Err(EconError::Unsupported("LIVE requires local authenticated IPC and separate control credentials"));
            }
            site.validate_config(venue)?;
            Some(site)
        } else {
            if matches!(requested_adapter, Some("BINANCE_NATIVE_LIVE" | "POLYMARKET_NATIVE_LIVE")) {
                return Err(EconError::Unsupported("official adapter requires explicitly authorized LIVE mode"));
            }
            None
        };
        if requested_mode == "TESTNET"
            || matches!(requested_adapter, Some("BINANCE_NATIVE_TESTNET" | "POLYMARKET_NATIVE_TESTNET")) {
            return Err(EconError::Unsupported("PRIVATE_VENUE_REQUEST_NOT_AUTHORIZED"));
        }
        let polymarket=match venue.config_str("adapter")? {
            Some("POLYMARKET_NATIVE_LOOPBACK" | "POLYMARKET_NATIVE_LIVE")=>{
                if !cfg!(feature="polymarket-native"){return Err(EconError::Unsupported("enable polymarket-native for the loopback execution adapter"));}
                Some(venue.clone())
            }
            _=>None,
        };
        let binance = if polymarket.is_none(){crate::binance::NativeConfig::from_target(venue, official)?}else{None};
        let mode = Mode::parse(requested_mode)?;
        if (binance.is_some() || polymarket.is_some()) && !mode.uses_native_venue() {
            return Err(EconError::Unsupported("native peer requires LIVE_CONTROLLED"));
        }
        let journal = jsonutil::object(&value, "journal")?;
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
        let venue_name = jsonutil::string(domain, "venue")?;
        let instrument = jsonutil::string(domain, "instrument")?;
        let scope = ScopeId::new(format!("{venue_name}-{instrument}"))?;
        let recovery = value.config_object("recovery")?.cloned();
        #[cfg(not(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures")))]
        if recovery.as_ref().is_some_and(|r|r.get("controlled_spot_archive_sha256").is_some()
            || r.get("controlled_spot_receipts").is_some()) {
            return Err(EconError::Unsupported("controlled Spot archive requires both fixture features"));
        }
        if let Some(block) = &recovery {
            recovery::WitnessFile::configured(block)?;
        }
        let recovery_approval_file = recovery.as_ref().map(|block| block.config_str("approval_file")).transpose()?.flatten().map(PathBuf::from);
        let product = Product::parse(domain.config_str("product")?.unwrap_or("SPOT"))?;
        if let Some(declared) = value.get("product") {
            if declared.as_str().map(Product::parse).transpose()? != Some(product) {
                return Err(EconError::InvalidInput("domain and service execution products disagree".into()));
            }
        }
        myrmeon_core::core::validate_instrument_assets(&venue_name, product, &instrument, value.str_field("base")?, value.str_field("quote")?)?;
        validate_margin_account(product, domain)?;
        if (limits.config_str("max_position_notional")?.map(Cash::parse).transpose()?.unwrap_or_default().is_positive() && product!=Product::Perpetual)
            || limits.config_str("max_account_position_notional")?.map(Cash::parse).transpose()?.unwrap_or_default().is_positive() {
            let basis=match product {Product::Spot=>"SPOT_REFERENCE",Product::PredictionClaim=>"OUTCOME_FIFO_PUSD",Product::Perpetual=>"GROSS_PERP"};
            if value.str_field("risk_contract_version")?!=myrmeon_core::core::POSITION_RISK_VERSION
                || limits.config_str("confirmed_position_basis")?!=Some(basis) {
                return Err(EconError::InvalidInput(format!("POSITION_LIMIT_RECONFIRM_REQUIRED: previous Spot caps did not apply and prediction buys were refused. Review both limits and explicitly authorize myrmeon-risk/2 with limits.confirmed_position_basis={basis}")));
            }
        }
        let perp_hedge_mode = match domain.config_str("position_mode")? {
            None | Some("ONE_WAY") => false,
            Some("HEDGE") if product == Product::Perpetual && mode.uses_native_venue() => true,
            _ => return Err(EconError::Unsupported("unsupported account position_mode")),
        };
        let perp_execution_policies = domain.config_array("perp_execution_policies")?.into_iter().flatten()
            .map(myrmeon_core::perp_execution::PerpExecutionPolicy::from_json).collect::<Result<Vec<_>>>()?;
        if !perp_execution_policies.is_empty() && (product != Product::Perpetual
            || perp_execution_policies.iter().any(|policy| policy.instrument.as_str() != instrument
                || !allocations.iter().any(|(strategy, _, _)| strategy == policy.strategy.as_str()))
            || !mode.uses_native_venue() && perp_execution_policies.iter().any(|policy| !policy.close_sides.is_empty()))
        {
            return Err(EconError::InvalidInput("USD-M execution policy disagrees with the installed account, strategy or mode".into()));
        }
        let perp_margin = crate::perp_config::margin(product, &value, domain)?;
        let market_sources =
            parse_market_sources(&value, &venue_name, product, &instrument)?;
        let mut spot_instruments = BTreeMap::new();
        if let Some(instruments) = domain.get("spot_instruments") {
            for row in instruments.as_array().ok_or_else(|| EconError::InvalidInput("spot_instruments array".into()))? {
                let symbol = row.str_field("instrument")?;
                let base = row.str_field("base")?;
                myrmeon_core::core::validate_instrument_assets(&venue_name, product, symbol, base, row.str_field("quote")?)?;
                if (product == Product::Perpetual && (perp_hedge_mode || !matches!(mode,Mode::Live|Mode::LiveControlled)
                    || domain.config_str("margin_policy")? != Some("FIXED_USDM_BOOKS_V1"))) || row.str_field("quote")? != value.str_field("quote")? || symbol == instrument {
                    return Err(EconError::InvalidInput("spot market settlement scope".into()));
                }
                let mut members = BTreeSet::new();
                for tag in row.config_array("strategies")?.ok_or_else(||EconError::InvalidInput("spot market strategy authorization required".into()))? {
                    members.insert(StrategyId::new(tag.as_str().ok_or_else(|| EconError::InvalidInput("strategy authorization".into()))?)?.as_str().to_owned());
                }
                if product == Product::Perpetual && (members.len()!=1 || spot_instruments.len()>=63
                    || spot_instruments.values().any(|(_,existing): &(String,BTreeSet<String>)| existing==&members)
                    || allocations.iter().any(|(s,_,_)|members.contains(s))) {
                    return Err(EconError::Unsupported("duplicate or ambiguous USD-M book"));
                }
                if spot_instruments.insert(symbol.into(),(base.to_owned(), members)).is_some() {return Err(EconError::InvalidInput("duplicate spot instrument".into()));}
            }
        }
        let mut execution_authorizations=Vec::new();
        let mut live_programs = BTreeMap::new();
        let mut live_strategy_expiries = BTreeMap::new();
        let mut single_contract = None;
        if let Some(grants)=value.get("execution_authorizations") {
            for grant in grants.as_array().ok_or_else(||EconError::InvalidInput("execution_authorizations must be an array".into()))? {
                if mode == Mode::Live || recovery.as_ref().is_some_and(|r| r.bool_field("native_client_range") == Ok(true)) {
                    live_programs.insert(StrategyId::new(grant.str_field("strategy_id")?)?, Digest::parse_hex(grant.str_field("program_digest")?)?);
                }
                if let Some(expiry) = grant.get("expires_at_ns") {
                    let expiry = expiry.as_i64().filter(|expiry| *expiry > 0)
                        .ok_or_else(|| EconError::InvalidInput("execution authorization expires_at_ns must be a positive UTC Unix nanosecond timestamp".into()))?;
                    if mode != Mode::Live {
                        return Err(EconError::InvalidInput("configured execution authorization expiry requires Live".into()));
                    }
                    live_strategy_expiries.insert(StrategyId::new(grant.str_field("strategy_id")?)?, expiry);
                }
                if let Some(execution) = grant.get("single_execution") {
                    if !matches!(mode, Mode::LiveControlled | Mode::Paper) || single_contract.is_some()
                        || (mode == Mode::Paper) != execution.get("paper_program").is_some() {
                        return Err(EconError::InvalidInput("one single-execution contract per eligible lane is supported".into()));
                    }
                    let id = execution.str_field("id")?;
                    let principal = execution.str_field("principal")?;
                    if id.is_empty() || id.len() > 96 || !id.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
                        || principal.is_empty() || principal.len() > 128 {
                        return Err(EconError::InvalidInput("invalid single-execution identity or principal".into()));
                    }
                    single_contract = Some(SingleContract {
                        paper_qty: if mode == Mode::Paper {
                            Some(paper_single_quantity(execution, Digest::parse_hex(grant.str_field("program_digest")?)?)?)
                        } else { None },
                        id: id.into(), principal: principal.into(),
                        strategy: StrategyId::new(grant.str_field("strategy_id")?)?,
                        version: grant.str_field("strategy_version")?.into(),
                        manifest: Digest::parse_hex(grant.str_field("manifest_digest")?)?,
                        program: Digest::parse_hex(grant.str_field("program_digest")?)?,
                    });
                }
                let grant=myrmeon_core::strategy::ExecutionAuthorization::from_json(grant)?;
                if execution_authorizations.iter().any(|other:&myrmeon_core::strategy::ExecutionAuthorization|other.strategy_id==grant.strategy_id) {
                    return Err(EconError::InvalidInput("duplicate strategy execution authorization".into()));
                }
                execution_authorizations.push(grant);
            }
        }
        // Validate optional managed recovery memory budgets at startup, before a
        // strategy is allowed to accumulate a recovery suffix.
        worker_history_limits(value.config_object("strategy_management")?)?;
        #[cfg(feature = "capital-controlled-fixtures")]
        let capital_fixture = if value.get("capital_fixture_authority_dir").is_some() && mode == Mode::LiveControlled {
            let loopback = |addr: &str| addr.parse::<std::net::SocketAddr>().is_ok_and(|addr| addr.ip().is_loopback());
            if !matches!(requested_adapter, Some("BINANCE_NATIVE_LOOPBACK" | "POLYMARKET_NATIVE_LOOPBACK"))
                || !loopback(value.str_field("bind")?) || !loopback(journal.str_field("addr")?)
                || !loopback(venue.str_field("addr")?) || value.str_field("token")?.is_empty()
                || value.str_field("control_token")?.is_empty() || value.str_field("control_token")? == value.str_field("token")?
            {
                return Err(EconError::Unsupported("controlled capital requires separate authenticated loopback transport"));
            }
            let witness_dir = PathBuf::from(value.str_field("capital_fixture_authority_dir")?);
            if !witness_dir.is_absolute() {
                return Err(EconError::Unsupported("controlled capital authority directory must be absolute"));
            }
            Some((Digest::of_json(&value), witness_dir))
        } else { None };
        let loopback = |addr: &str| addr.parse::<std::net::SocketAddr>()
            .is_ok_and(|a| a.ip().is_loopback());
        let controlled_spot_digest = (mode == Mode::LiveControlled && product == Product::Spot
            && requested_adapter == Some("BINANCE_NATIVE_LOOPBACK")
            && venue_name == "binance" && venue.get("credential_ref").is_some()
            && venue.get("fixture_credentials").is_none()
            && value.get("capital_fixture_authority_dir").is_none()
            && loopback(value.str_field("bind")?) && loopback(journal.str_field("addr")?)
            && loopback(venue.str_field("addr")?) && !value.str_field("token")?.is_empty()
            && !value.str_field("control_token")?.is_empty()
            && value.str_field("token")? != value.str_field("control_token")?)
            .then(|| Digest::of_json(&value));
        let capital_allowed = mode == Mode::Live || controlled_spot_digest.is_some();
        #[cfg(feature = "capital-controlled-fixtures")]
        let capital_allowed = capital_allowed || capital_fixture.is_some();
        let account_origin = Digest::of_json(&Json::array(
            ["account_schema","logical_run","timeline","domain","base","quote","balances","allocations","inventory","client_namespace"]
                .iter().map(|key| value.get(key).cloned().unwrap_or(Json::Null)).collect()));
        let mut parsed = ServiceConfig {
            #[cfg(feature = "interval")]
            interval_paper: value.get("interval_paper").cloned(),
            #[cfg(feature="interval")]
            rolling_source,
            #[cfg(feature="interval")]
            rolling_opening,
            perp_margin,
            perp_hedge_mode,
            perp_execution_policies,
            cut_deadline_ns: if mode == Mode::Paper && product == Product::Perpetual { jsonutil::cut_deadline(&value)? } else { 0 },
            execution_authorizations,
            fixed_usdm_books: domain.config_str("margin_policy")? == Some("FIXED_USDM_BOOKS_V1"),
            spot_instruments,
            spot_fees: myrmeon_core::event::SpotFeePolicy::from_config(&value)?,
            mode,
            bind: jsonutil::string(&value, "bind")?,
            token: jsonutil::string(&value, "token")?,
            control_token: jsonutil::string(&value, "control_token")?,
            boot_file: PathBuf::from(jsonutil::string(&value, "boot_file")?),
            logical_run: jsonutil::string(&value, "logical_run")?,
            timeline: jsonutil::string(&value, "timeline")?,
            domain_id: jsonutil::string(domain, "domain_id")?,
            risk_domain: jsonutil::string(domain, "risk_domain")?,
            venue_name,
            account: jsonutil::string(domain, "account")?,
            instrument,
            product,
            base: jsonutil::string(&value, "base")?,
            quote: jsonutil::string(&value, "quote")?,
            fee_bps: Bps::new(jsonutil::int(&value, "fee_bps")?)?,
            limits: RiskLimits {
                max_order_notional: Cash::parse(jsonutil::string(limits, "max_order_notional")?.as_str())?,
                min_order_notional: Cash::parse(jsonutil::string(limits, "min_order_notional")?.as_str())?,
                max_in_flight_notional: Cash::parse(jsonutil::string(limits, "max_in_flight_notional")?.as_str())?,
                max_open_orders,
                max_account_position_notional: limits.config_str("max_account_position_notional")?
                    .map(Cash::parse).transpose()?.unwrap_or_default(),
                max_position_notional: limits.config_str("max_position_notional")?
                    .map(|v| Cash::parse(&v))
                    .transpose()?
                    .unwrap_or(Cash::ZERO),
                price_band_bps: match limits.get("price_band_bps") { Some(Json::Null) => None, _ => Some(Bps::new(jsonutil::int(limits, "price_band_bps")?)?) },
            },
            capital: myrmeon_core::state::capital_from_json(capital)?,
            opening_book: None,
            controlled_spot_digest,
            controlled_prediction_digest: None,
            #[cfg(feature = "capital-controlled-fixtures")]
            capital_fixture,
            client_namespace: jsonutil::string(&value, "client_namespace")?,
            order_deadline_ns: jsonutil::int(&value, "order_deadline_ns")?,
            risk_contract_version: jsonutil::string(&value, "risk_contract_version")?,
            split_buy_fee: value.get("paper_fee_policy").is_some(),
            execution_risk:value.config_object("execution_risk")?.cloned(),
            balances: cash_map(jsonutil::object(&value, "balances")?)?,
            allocations,
            inventory,
            venue_addr: match official { Some(site) => site.host().to_owned(), None => jsonutil::string(venue, "addr")? },
            live_programs,
            live_strategy_expiries,
            single_contract,
            live_config_digest: official.map(|_| lane_identity),
            paper_service_digest: None,
            account_origin,
            live_opening_digest: official.map(|_| account_origin),
            venue_token: if binance.is_some() || polymarket.is_some() { String::new() } else { jsonutil::string(venue, "token")? },
            binance,polymarket,
            journal_addr: jsonutil::string(journal, "addr")?,
            journal_token: jsonutil::string(journal, "token")?,
            ready_file: PathBuf::from(jsonutil::string(&value, "ready_file")?),
            status_file: PathBuf::from(jsonutil::string(&value, "status_file")?),
            stop_file: PathBuf::from(jsonutil::string(&value, "stop_file")?),
            allow_auto_recovery: value.config_bool("allow_auto_recovery")?.unwrap_or(false),
            rate_capacity: value.config_integer_in("rate_capacity", 0, i64::MAX)?.unwrap_or(50) as u64,
            rate_refill_per_second: value.config_integer_in("rate_refill_per_second", 0, i64::MAX)?.unwrap_or(50) as u64,
            scope,
            recovery,
            recovery_approval_file,
            strategy_management: value.config_object("strategy_management")?.cloned(),
            market_sources,
            personal_wallet_cash: false,
        };
        if parsed.split_buy_fee {
            let recovery = jsonutil::object(&value, "recovery")?;
            if value.str_field("paper_fee_policy")? != "SPLIT_BUY_TERMINAL_V1"
                || mode != Mode::Paper || product != Product::Spot
                || parsed.spot_fees != myrmeon_core::event::SpotFeePolicy::Quote
                || requested_adapter.is_some() || parsed.single_contract.is_some()
                || parsed.strategy_management.is_none()
                || !loopback(&parsed.bind) || !loopback(&parsed.venue_addr) || !loopback(&parsed.journal_addr)
                || !jsonutil::object(recovery, "pg")?.str_field("host")?.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
                || recovery.str_field("venue_tape")?.trim().is_empty()
                || recovery.config_bool("ordinary_paper_restart")? != Some(true)
                || recovery.config_bool("economic_checkpoint")?.unwrap_or(false)
                || parsed.allow_auto_recovery
                || value.get("interval_paper").is_some() || value.get("series_authority").is_some()
            {
                return Err(EconError::Unsupported("split buy fees require managed loopback PAPER Spot and full restart"));
            }
        }
        // Only the bounded stdin simulation constructs this local fee profile.
        // A configured Service cannot opt a gateway or an existing account into it.
        if parsed.risk_contract_version == "local-paper-quote/1" {
            return Err(EconError::Unsupported("local quote settlement requires isolated PAPER input"));
        }
        if capital::paper::eligible(&parsed) && requested_adapter.is_none()
            && value.get("interval_paper").is_none() && value.get("series_authority").is_none()
        {
            parsed.paper_service_digest = Some(lane_identity);
        }
        parsed.opening_book = parsed.desktop_opening();
        if parsed.controlled_prediction_manual() && (value.get("capital_fixture_authority_dir").is_some()
            || value.get("interval_paper").is_some() || value.get("series_authority").is_some())
        {
            return Err(EconError::Unsupported("controlled prediction Manual requires a dedicated local owner"));
        }
        #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
        spot_receipts::validate(&parsed)?;
        // Explicit loopback fixtures may test delegated authority with an empty
        // synthetic account. This is never a production funding source.
        #[cfg(feature = "capital-controlled-fixtures")]
        if parsed.capital_fixture.is_some() && parsed.recovery.is_some()
            && parsed.allocations.is_empty() && parsed.inventory.is_empty()
            && parsed.execution_authorizations.is_empty() && parsed.strategy_management.is_none()
            && value.get("interval_paper").is_none() && value.get("series_authority").is_none()
            && !parsed.execution_risk.as_ref().is_some_and(|r| r.get("manual_operator").is_some() || r.get("manual_exit").is_some())
        {
            parsed.opening_book = Some(OpeningBook::ControlledFixture);
        }
        if parsed.archive_only() {
            if !capital_allowed || parsed.mode != Mode::LiveControlled || parsed.product != Product::Spot
                || parsed.binance.is_none() || parsed.opening_book.is_some() || parsed.allocations.is_empty()
                || !parsed.execution_authorizations.is_empty() || parsed.execution_risk.is_some()
                || parsed.strategy_management.is_some() || parsed.single_contract.is_some()
                || value.get("interval_paper").is_some() || value.get("series_authority").is_some() {
                return Err(EconError::Unsupported("controlled Spot archive requires a read-only opening"));
            }
        } else if capital_allowed && parsed.execution_authorizations.is_empty() && parsed.opening_book.is_none() {
            return Err(EconError::Unsupported("empty grants require an approved account owner"));
        }
        if parsed.mode == Mode::Live && parsed.execution_risk.as_ref()
            .is_some_and(|r| r.get("manual_operator").is_some()) && parsed.manual_operator().is_none() {
            return Err(EconError::Unsupported("manual operator does not match the original grant"));
        }
        let policy = value.get("account_policy")
            .filter(|p| p.str_field("schema") == Ok("personal-policy/1"));
        let sources = policy.and_then(|p| p.get("sources"));
        // The service digest covers the complete policy and opening. A principal
        // alone cannot turn a static strategy or controlled fixture into Manual.
        let private = parsed.execution_risk.as_ref()
            .is_some_and(|r| r.str_field("manual_operator") == Ok("private-operator"));
        if private {
            let known = |key: &str| sources.is_some_and(|s|
                matches!(s.str_field(key), Ok("DEFAULT" | "EXPLICIT" | "UNKNOWN")));
            // USD-M uses the same account identity but never a cash principal grant.
            let margin = parsed.product == Product::Perpetual && parsed.venue_name == "binance"
                && parsed.binance.is_some() && parsed.fixed_usdm_books && parsed.has_manual_book();
            if !(margin || parsed.principal_desk_owner())
                || value.get("execution_authorizations").is_none()
                || !known("capital.cap") || !limits.as_object().is_some_and(|fields| fields.keys().all(|k| known(k)))
                || !matches!(parsed.allocations.as_slice(), [(_, asset, amount)] if asset == &parsed.quote
                    && *amount >= Cash::ZERO && *amount <= parsed.capital.cap
                    && *amount <= parsed.balances.iter().find(|(a, _)| a == asset).map_or(Cash::ZERO, |(_, q)| *q))
                || parsed.inventory.iter().any(|(owner, _, _, _)| owner != "desk-tickets")
            {
                return Err(EconError::Unsupported("private operator requires a reviewed Manual opening and account policy"));
            }
            // The reviewed opening identifies the wallet independently of its
            // financial limits. Legacy openings without scope remain restricted.
            // Each observed change still needs a unique Manual owner and a
            // fresh finalized cut at application time.
            // Only a fully validated private opening can identify the prediction
            // peer for a bounded operator grant. Never reuse a Spot or LIVE pin.
            if parsed.controlled_prediction_manual() && parsed.principal_desk_owner() {
                parsed.controlled_prediction_digest = Some(lane_identity);
            }
            parsed.personal_wallet_cash = parsed.managed_personal_resource_scope()
                && policy.is_some_and(|p| p.str_field("wallet_scope") == Ok("PERSONAL"));
        }
        if let Some(contract) = parsed.single_contract.as_ref().filter(|c| c.paper_qty.is_some()) {
            let local = |addr: &str| addr.parse::<std::net::SocketAddr>().is_ok_and(|s| s.ip().is_loopback());
            let recovery = jsonutil::object(&value, "recovery")?;
            let management = jsonutil::object(&value, "strategy_management")?;
            if parsed.product != Product::Spot || requested_adapter.is_some() || parsed.execution_risk.is_some()
                || !local(&parsed.bind) || !local(&parsed.venue_addr) || !local(&parsed.journal_addr)
                || parsed.token.is_empty() || parsed.control_token.is_empty() || parsed.token == parsed.control_token
                || parsed.journal_token != parsed.token || parsed.venue_token != parsed.token
                || !jsonutil::object(recovery, "pg")?.str_field("host")?.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
                || recovery.str_field("venue_tape")?.is_empty() || recovery.get("account_witness").is_some()
                || recovery.get("account_witness_sha256").is_some()
                || recovery.config_str("account_authority")?.is_some_and(|a| a != "CLOSED_LOCAL_SIMULATOR")
                || value.get("interval_paper").is_some() || value.get("series_authority").is_some()
                || parsed.logical_run.is_empty() || parsed.logical_run != parsed.timeline || !parsed.spot_instruments.is_empty()
                || !parsed.inventory.is_empty() || parsed.balances.iter().any(|(a, q)| a == &parsed.base && *q != Cash::ZERO)
                || !matches!(parsed.allocations.as_slice(), [(id, asset, amount)]
                    if id == contract.strategy.as_str() && asset == &parsed.quote && amount.is_positive())
                || !parsed.sole_execution_grant().is_some_and(|g| g.auth_generation == 1 && g.max_order_deadline_ns <= parsed.order_deadline_ns)
                || management.str_field("principal")? != contract.principal
                || !matches!(jsonutil::array(management, "managed_strategies")?.as_slice(), [id] if id.as_str() == Some(contract.strategy.as_str()))
            {
                return Err(EconError::Unsupported("Paper single execution requires an exclusive managed local Spot simulator"));
            }
        }
        Ok(parsed)
    }
}

// -----------------------------------------------------------------------------------
// R04: durable STOP revoke
// -----------------------------------------------------------------------------------

/// Outcome of the durable management revoke performed by a STOP command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopRevokeOutcome {
    /// The STOP record is durably on disk (fsync + atomic rename + read-back verified).
    Durable { durable_ns: i64 },
    /// The in-memory gate is closed but the durable record failed. The acknowledgement
    /// must carry this named failure; the gate must stay closed.
    MemoryOnly { failure: String },
}

/// Perform the durable STOP revoke. Never reports success unless the record is really durable.
pub fn revoke_stop_durably(stop_file: &Path, record: &Json) -> StopRevokeOutcome {
    let started = std::time::Instant::now();
    match jsonutil::save_durable(stop_file, record) {
        Ok(()) => StopRevokeOutcome::Durable {
            durable_ns: started.elapsed().as_nanos().min(i64::MAX as u128) as i64,
        },
        Err(err) => StopRevokeOutcome::MemoryOnly {
            failure: format!("DURABLE_REVOKE_FAILED: {err}"),
        },
    }
}

// -----------------------------------------------------------------------------------
// R03: scope/tag binding of management commands
// -----------------------------------------------------------------------------------

/// A management command may only affect the lane it names: same mode and same scope/tag
/// (`<venue>-<instrument>`). A command for another scope is refused before any gate moves.
pub fn control_scope_allowed(
    service_scope: &ScopeId,
    service_mode: Mode,
    command: &ControlCommand,
) -> std::result::Result<(), &'static str> {
    if command.mode != service_mode {
        return Err("CONTROL_MODE_MISMATCH");
    }
    if command.scope.as_str() != service_scope.as_str() {
        return Err("CONTROL_SCOPE_MISMATCH");
    }
    match &command.action {
        ControlAction::Stop { scope, .. } | ControlAction::RequestRecovery { scope, .. } => {
            if scope.as_str() != service_scope.as_str() {
                return Err("CONTROL_SCOPE_MISMATCH");
            }
        }
        ControlAction::RequestModeStart { scope, .. } => {
            if scope.as_str() != service_scope.as_str() {
                return Err("CONTROL_SCOPE_MISMATCH");
            }
        }
        ControlAction::Status => {}
    }
    Ok(())
}

// -----------------------------------------------------------------------------------
// R04: trusted recovery approval store
// -----------------------------------------------------------------------------------

/// Named failures of the recovery-approval verification/consumption step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalFailure {
    /// The service has no configured approval store (restart recovery is impossible).
    StoreMissing,
    /// The store exists but is not a valid approval store document.
    StoreInvalid,
    /// No approval with this reference exists in the trusted store.
    Unknown,
    /// Several eligible economic approvals match this exact lane.
    Ambiguous,
    /// The approval was issued for a different execution scope/tag.
    ScopeMismatch,
    /// The approval was issued for a different execution mode.
    ModeMismatch,
    /// The approval was issued for a different risk domain / stream.
    DomainMismatch,
    /// The approval is past its `expires_at_ns`.
    Expired,
    /// The approval's use budget is exhausted (replayed approval).
    AlreadyUsed,
    /// The approval was verified but the durable consumption record failed.
    ConsumeFailed,
}

impl ApprovalFailure {
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalFailure::StoreMissing => "APPROVAL_STORE_MISSING",
            ApprovalFailure::StoreInvalid => "APPROVAL_STORE_INVALID",
            ApprovalFailure::Unknown => "APPROVAL_UNKNOWN",
            ApprovalFailure::Ambiguous => "APPROVAL_AMBIGUOUS",
            ApprovalFailure::ScopeMismatch => "APPROVAL_SCOPE_MISMATCH",
            ApprovalFailure::ModeMismatch => "APPROVAL_MODE_MISMATCH",
            ApprovalFailure::DomainMismatch => "APPROVAL_DOMAIN_MISMATCH",
            ApprovalFailure::Expired => "APPROVAL_EXPIRED",
            ApprovalFailure::AlreadyUsed => "APPROVAL_ALREADY_USED",
            ApprovalFailure::ConsumeFailed => "APPROVAL_CONSUME_FAILED",
        }
    }
}

/// Verify one recovery approval against the trusted store and durably consume it.
///
/// The store is the trust root: it is configured on the service (`recovery.approval_file`)
/// and is never taken from the control message, so possessing the control token is not
/// enough to fabricate an approval. The check binds the approval to this service's
/// scope/tag, mode, risk domain and Journal stream, enforces its expiry and its one-shot
/// use budget, and only reports success after the incremented `used` counter is durably
/// persisted (`save_durable`). On `Err` the caller must not reopen the lane.
pub fn verify_and_consume_approval(
    store_path: &Path,
    approval_ref: &str,
    scope: &ScopeId,
    mode: Mode,
    risk_domain: &str,
    stream_id: &str,
    command_id: &str,
    now_ns: i64,
) -> std::result::Result<Json, ApprovalFailure> {
    if approval_ref.trim().is_empty() {
        return Err(ApprovalFailure::Unknown);
    }
    consume_scoped_approval(store_path, approval_ref, scope, mode, risk_domain,
        stream_id, command_id, now_ns, None)
}

#[allow(clippy::too_many_arguments)]
fn consume_scoped_approval(
    store_path: &Path, approval_ref: &str, scope: &ScopeId, mode: Mode, risk_domain: &str,
    stream_id: &str, command_id: &str, now_ns: i64, restart_witness: Option<&Json>,
) -> std::result::Result<Json, ApprovalFailure> {
    // A stable sibling lock spans read / debit / durable replacement even when two
    // domain owners share the same operator approval file.
    if !store_path.try_exists().map_err(|_|ApprovalFailure::StoreMissing)? { return Err(ApprovalFailure::StoreMissing); }
    let guard = std::fs::OpenOptions::new().create(true).write(true)
        .open(store_path.with_added_extension("lock")).map_err(|_|ApprovalFailure::ConsumeFailed)?;
    guard.lock().map_err(|_|ApprovalFailure::ConsumeFailed)?;
    let store = jsonutil::load(store_path).map_err(|_| ApprovalFailure::StoreMissing)?;
    if store.str_field("schema").map_err(|_| ApprovalFailure::StoreInvalid)?
        != APPROVAL_STORE_SCHEMA
    {
        return Err(ApprovalFailure::StoreInvalid);
    }
    let Json::Object(mut map) = store else {
        return Err(ApprovalFailure::StoreInvalid);
    };
    let Some(Json::Array(approvals)) = map.get_mut("approvals") else {
        return Err(ApprovalFailure::StoreInvalid);
    };
    let approval_ref = if approval_ref.is_empty() && restart_witness.is_none() {
        let mut eligible = approvals.iter().filter(|entry| {
            let bound = |key, value| entry.get(key).is_none_or(|field| field.as_str() == Some(value));
            entry.str_field("scope") == Ok(scope.as_str())
                && entry.str_field("mode") == Ok(mode.as_str())
                && entry.str_field("risk_domain") == Ok(risk_domain)
                && entry.str_field("stream_id") == Ok(stream_id)
                && bound("purpose", "ECONOMIC_RECOVERY")
                && entry.get("expires_at_ns").is_none_or(|field| field.as_i64().is_some_and(|exp| exp > now_ns))
                && entry.get("used").map_or(Some(0), Json::as_i64)
                    .zip(entry.get("max_uses").map_or(Some(1), Json::as_i64))
                    .is_some_and(|(used, max)| used >= 0 && used < max)
        }).filter_map(|entry| entry.str_field("approval_ref").ok().filter(|reference| !reference.trim().is_empty()));
        let selected = eligible.next().ok_or(ApprovalFailure::Unknown)?;
        if eligible.next().is_some() {
            return Err(ApprovalFailure::Ambiguous);
        }
        selected.to_owned()
    } else {
        approval_ref.to_owned()
    };
    let approval_ref = approval_ref.as_str();
    let Some(index) = approvals.iter().position(|entry| {
        entry.get("approval_ref").and_then(Json::as_str) == Some(approval_ref)
    }) else {
        return Err(ApprovalFailure::Unknown);
    };
    let entry = &approvals[index];
    if let Some(expected) = restart_witness {
        let policy = expected.get("policy").ok_or(ApprovalFailure::StoreInvalid)?;
        let instance = entry.get("controller_instance").and_then(Json::as_str).filter(|s| !s.is_empty());
        let attested = entry.get("witness");
        let start = expected.get("recovery").and_then(|r| r.get("started_utc_ns")).and_then(Json::as_i64);
        let live = matches!(mode, Mode::Live | Mode::LiveControlled);
        let purpose = match mode {
            Mode::Live => "LIVE_SEND_REAUTHORIZATION",
            Mode::LiveControlled => "CONTROLLED_SEND_REAUTHORIZATION",
            _ => "PAPER_ORDINARY_RESTART",
        };
        if live && (entry.str_field("mode") != Ok(mode.as_str()) || entry.str_field("risk_domain") != Ok(risk_domain)
            || entry.str_field("stream_id") != Ok(stream_id)
            || attested.and_then(|w|w.get("parent_control")).and_then(Json::as_str) != Some("AUTHORIZED")) {
            return Err(ApprovalFailure::DomainMismatch);
        }
        if entry.get("purpose").and_then(Json::as_str) != Some(purpose)
            || entry.get("policy") != Some(policy) || instance.is_none()
            || attested.and_then(|w| w.get("controller_instance")).and_then(Json::as_str) != instance
            || attested.and_then(|w| w.get("recovery")) != expected.get("recovery")
            || attested.and_then(|w| w.get("previous_writer_exited")).and_then(Json::as_bool) != Some(true)
            || !entry.get("issued_at_ns").and_then(Json::as_i64).zip(start).is_some_and(|(issued,start)| if live { issued >= start && issued <= now_ns } else { issued > 0 && issued < start })
            || !attested.and_then(|w| w.get("observed_at_ns")).and_then(Json::as_i64).zip(start)
                .is_some_and(|(observed,start)| observed >= start && observed <= now_ns)
            || entry.get("max_uses").and_then(Json::as_i64) != Some(1)
            || entry.get("expires_at_ns").and_then(Json::as_i64).is_none() {
            return Err(ApprovalFailure::DomainMismatch);
        }
    } else if entry.get("purpose").is_some_and(|purpose| purpose.as_str() != Some("ECONOMIC_RECOVERY")) {
        return Err(ApprovalFailure::DomainMismatch);
    }
    if approvals.iter().skip(index+1).any(|row|row.get("approval_ref").and_then(Json::as_str)==Some(approval_ref)) {return Err(ApprovalFailure::StoreInvalid);}
    let scope_value=entry.str_field("scope").map_err(|_|ApprovalFailure::StoreInvalid)?;
    if scope_value!=scope.as_str() {return Err(ApprovalFailure::ScopeMismatch);}
    for (key,expected,reason) in [("mode",mode.as_str(),ApprovalFailure::ModeMismatch),("risk_domain",risk_domain,ApprovalFailure::DomainMismatch),("stream_id",stream_id,ApprovalFailure::DomainMismatch)] {
        if let Some(value)=entry.get(key) {
            let bound=value.as_str().ok_or(ApprovalFailure::StoreInvalid)?;
            if bound!=expected {return Err(reason);}
        }
    }
    if let Some(value)=entry.get("expires_at_ns") {
        if now_ns>=value.as_i64().ok_or(ApprovalFailure::StoreInvalid)? {return Err(ApprovalFailure::Expired);}
    }
    let quantity=|key:&str,default:i64| match entry.get(key) {
        None=>Ok(default), Some(v)=>v.as_i64().ok_or(ApprovalFailure::StoreInvalid)
    };
    let expires = entry.get("expires_at_ns").cloned().unwrap_or(Json::Null);
    let used=quantity("used",0)?;
    let max_uses=quantity("max_uses",1)?;
    if used<0 || max_uses<=0 {return Err(ApprovalFailure::StoreInvalid);}
    if used >= max_uses {
        return Err(ApprovalFailure::AlreadyUsed);
    }
    // Durable one-shot consumption BEFORE the caller may reopen the lane.
    approvals[index] = entry
        .clone()
        .set("used", Json::int(used + 1))
        .set("consumed_at_ns", Json::int(now_ns))
        .set("consumed_by_command", Json::str(command_id.to_string()));
    jsonutil::save_durable(store_path, &Json::Object(map))
        .map_err(|_| ApprovalFailure::ConsumeFailed)?;
    let result = if restart_witness.is_some() {
        Json::object().set("expires_at_ns", expires)
    } else { Json::object() };
    Ok(result
        .set("approval_ref", Json::str(approval_ref.to_string()))
        .set("scope", Json::str(scope.as_str().to_string()))
        .set("mode", Json::str(mode.as_str().to_string()))
        .set("risk_domain", Json::str(risk_domain.to_string()))
        .set("stream_id", Json::str(stream_id.to_string()))
        .set("used", Json::int(used + 1))
        .set("max_uses", Json::int(max_uses))
        .set("consumed_at_ns", Json::int(now_ns))
        .set("consumed_by_command", Json::str(command_id.to_string())))
}

// -----------------------------------------------------------------------------------
// Runtime
// -----------------------------------------------------------------------------------

/// A frame queued for one session's independent writer thread.
struct QueuedFrame {
    bytes: Arc<[u8]>,
    enqueued: Instant,
    worker_input: bool,
    assigned_input: Option<(u64, u64)>,
    // Local queue metadata only. No change to the recorded or wire frame.
    sync_before_send: bool,
}

const DEFAULT_WORKER_HISTORY_FRAMES: usize = 1024;
const DEFAULT_WORKER_HISTORY_BYTES: usize = 8 * 1024 * 1024;

fn worker_history_limits(policy: Option<&Json>) -> Result<(usize, usize)> {
    let Some(policy) = policy else { return Ok((DEFAULT_WORKER_HISTORY_FRAMES, DEFAULT_WORKER_HISTORY_BYTES)); };
    let frames = policy.config_integer_in("worker_recovery_max_frames", 1, 1_000_000)?
        .unwrap_or(DEFAULT_WORKER_HISTORY_FRAMES as i64) as usize;
    let bytes = policy.config_integer_in("worker_recovery_max_bytes", 1, 256 * 1024 * 1024)?
        .unwrap_or(DEFAULT_WORKER_HISTORY_BYTES as i64) as usize;
    Ok((frames, bytes))
}

/// A bounded copy of the actual ordered Worker input. For negotiated managed
/// recovery, frames are released only by an acknowledged durable checkpoint.
/// A missed frame permanently invalidates the current continuity, rather than
/// pretending that a shortened suffix still proves equivalent recovery.
struct WorkerInputHistory {
    // Same-owner evidence for local refusals with no economic decision
    // record. The payload comes from the proposal before queueing. The
    // frame digest binds it to the assigned ordered input, never to a name.
    pending_refusals: BTreeMap<u64, (Digest, Digest)>,
    // A verified pause can outlive the numbered receipt frames. Retain
    // exact Core rejection identities separately from accepted decisions.
    paper_rejections: BTreeMap<u64, Digest>,
    admitted_models: BTreeMap<String, (Json, u64)>,
    session: u64,
    cursor: u64,
    bytes: usize,
    frames: VecDeque<Arc<[u8]>>,
    require_durable: bool,
    durable_cursor: u64,
    exhausted: bool,
    max_frames: usize,
    max_bytes: usize,
}
impl Default for WorkerInputHistory {
    fn default() -> Self {
        Self { pending_refusals: BTreeMap::new(), paper_rejections: BTreeMap::new(), admitted_models: BTreeMap::new(), session: 0, cursor: 0, bytes: 0, frames: VecDeque::new(), require_durable: false,
            durable_cursor: 0, exhausted: false, max_frames: DEFAULT_WORKER_HISTORY_FRAMES,
            max_bytes: DEFAULT_WORKER_HISTORY_BYTES }
    }
}

impl WorkerInputHistory {
    fn record_model_confirmation(&mut self, facts: &[Json], cursor: u64) -> bool {
        let mut updates = BTreeMap::new();
        for fact in facts {
            let Ok(instance) = fact.str_field("instance") else { return false; };
            let Ok(incoming) = fact.uint_field::<u64>("version") else { return false; };
            if let Some((active, _)) = self.admitted_models.get(instance) {
                if active == fact { continue; }
                match active.uint_field::<u64>("version") {
                    Ok(current) if current > incoming => continue,
                    Ok(current) if current < incoming => (),
                    _ => return false,
                }
            }
            if updates.insert(instance, fact).is_some() { return false; }
        }
        for (instance, fact) in updates {
            self.admitted_models.insert(instance.to_owned(), (fact.clone(), cursor));
        }
        true
    }

    fn model_proposal_matches(&self, message: &Json) -> bool {
        if self.exhausted { return false; }
        let Ok(cursor) = message.uint_field::<u64>("model_input_cursor") else { return false; };
        let Some(rows) = message.get("model_adoptions").and_then(Json::as_array) else { return false; };
        if cursor == 0 || cursor > self.cursor || rows.len() != self.admitted_models.len() { return false; }
        self.admitted_models.iter().zip(rows).all(|((instance, (fact, d)), row)| {
            cursor > *d && row.str_field("instance") == Ok(instance.as_str())
                && row.uint_field::<u64>("confirmed_input_cursor") == Ok(*d)
                && ["adoption_id", "model_digest", "version", "adoption_cursor"].iter()
                    .all(|key| row.get(key) == fact.get(key))
        })
    }

    fn configure(&mut self, require_durable: bool, limits: (usize, usize)) -> bool {
        if self.cursor != 0 && (self.require_durable != require_durable
            || (self.max_frames, self.max_bytes) != limits) { return false; }
        self.require_durable = require_durable;
        (self.max_frames, self.max_bytes) = limits;
        true
    }

    fn record(&mut self, session: u64, bytes: &[u8]) -> Option<Arc<[u8]>> {
        if self.session != session || self.exhausted { return None; }
        let next = self.cursor.checked_add(1)?;
        let body = bytes.strip_prefix(b"{")?;
        let pressure = self.require_durable && (self.frames.len().saturating_add(1) >= self.max_frames / 2
            || self.bytes.saturating_add(bytes.len()) >= self.max_bytes / 2);
        let mut tagged = format!("{{\"worker_input_cursor\":{},", next).into_bytes();
        if pressure { tagged.extend_from_slice(b"\"worker_checkpoint_pressure\":true,"); }
        tagged.extend_from_slice(body);
        let total = self.bytes.checked_add(tagged.len())?;
        if self.require_durable && (self.frames.len() >= self.max_frames || total > self.max_bytes
            || tagged.len() > myrmeon_platform::ipc::MAX_FRAME_BYTES) {
            self.exhausted = true;
            return None;
        }
        let frame: Arc<[u8]> = tagged.into();
        self.cursor = next;
        self.bytes = total;
        self.frames.push_back(frame.clone());
        // Unmanaged/legacy clients keep their previous recent-history contract.
        while !self.require_durable && (self.frames.len() > self.max_frames || self.bytes > self.max_bytes) {
            self.bytes -= self.frames.pop_front()?.len();
        }
        Some(frame)
    }

    fn can_acknowledge(&self, session: u64, cursor: u64) -> bool {
        self.session == session && self.require_durable && !self.exhausted && cursor <= self.cursor
    }

    fn acknowledge(&mut self, session: u64, cursor: u64) -> bool {
        if !self.can_acknowledge(session, cursor) { return false; }
        if cursor <= self.durable_cursor { return true; }
        let floor = self.cursor.saturating_sub(self.frames.len() as u64);
        let count = cursor.saturating_sub(floor).min(self.frames.len() as u64);
        for _ in 0..count {
            let frame = self.frames.pop_front().expect("durable prefix length validated");
            self.bytes -= frame.len();
        }
        while self.pending_refusals.first_key_value().is_some_and(|(&at, _)| at <= cursor) {
            self.pending_refusals.pop_first();
        }
        self.durable_cursor = cursor;
        true
    }

    // The retained suffix alone cannot supply its own original. Restrict the
    // join to exact numbered inputs still covered by this Service's history.
    fn replay_refusals(
        &self, after: u64, frames: &[Arc<[u8]>], originals: &mut Vec<Json>, used: usize,
    ) -> Option<()> {
        if self.pending_refusals.is_empty() { return Some(()); }
        if !self.require_durable || self.exhausted || after < self.durable_cursor
            || after.checked_add(frames.len() as u64)? != self.cursor
        {
            return None;
        }
        let mut bytes = used;
        let mut extra = Vec::new();
        let mut seen = BTreeSet::new();
        for row in originals.iter() {
            seen.insert(row.get("receipt")?.str_field("decision_key").ok()?.to_owned());
        }
        for (&cursor, &(payload, digest)) in self.pending_refusals.range((std::ops::Bound::Excluded(after), std::ops::Bound::Unbounded)) {
            let raw = frames.get(usize::try_from(cursor.checked_sub(after)?.checked_sub(1)?).ok()?)?;
            if Digest::of(raw) != digest { return None; }
            let frame = Json::parse(std::str::from_utf8(raw).ok()?).ok()?;
            let receipt = protocol::receipt_from(&frame).ok()?;
            if frame.uint_field::<u64>("worker_input_cursor") != Ok(cursor)
                || !matches!(&receipt.disposition, Disposition::Rejected { code }
                    if code == lifecycle::resume::UNSENT_COMMIT_PENDING)
                || !receipt.order_refs.is_empty() || !seen.insert(receipt.decision_key.clone())
            {
                return None;
            }
            let row = Json::object().set("receipt", receipt.to_json())
                .set("payload_digest", Json::str(payload.hex()));
            bytes = bytes.checked_add(row.canonical_bytes().len())?;
            if bytes > 2 * 1024 * 1024 { return None; }
            extra.push(row);
        }
        originals.extend(extra);
        Some(())
    }

    fn after(&self, cursor: u64) -> Option<Vec<Arc<[u8]>>> {
        if self.exhausted || (self.require_durable && cursor < self.durable_cursor) { return None; }
        let count = usize::try_from(self.cursor.checked_sub(cursor)?).ok()?;
        let start = self.frames.len().checked_sub(count)?;
        Some(self.frames.iter().skip(start).cloned().collect())
    }
}

// =====================================================================================
// R9 task 02a/02b: Service-owned durable Worker watermark verification + bounded
// persisted ordered input suffix.
//
// Design authority: IMPLEMENTATION-CONTRACT v2 搂02 + v2.2 搂02/搂03; TARGETED-ACCEPTANCE
// T02/T03. The Worker's `worker_checkpoint` slice already produces an immutable
// generation, commits it with fsync + atomic rename + real read-back and emits a
// versioned `myrmeon-worker-checkpoint-committed/2` extension. This module is the Service
// side of that contract:
//
// * the Service derives the trusted local root itself (its own management registry),
//   never a Worker-supplied path, and accepts only the controlled relative locator;
// * a background verifier thread re-reads the real committed file, checks framing,
//   seal, scope/strategy/manifest/program/epoch/session/owner generation/checkpoint
//   generation/input cursor/accepted cursor/pending+receipt digests and the actual
//   file size + content digest; the Service event loop only consumes the result;
// * the durable input watermark advances only after that verification, is immutable
//   and monotonic (old/duplicate/stale/ahead/old-owner/conflict ACKs are observable
//   and never advance it), and a lost verification reply is retransmitted from one
//   single slot on a bounded maintenance tick;
// * the ordered Worker input suffix is persisted to real segmented files with real
//   bytes + digest, frame/byte/age/disk budgets and eviction only after the verified
//   watermark. A budget/gap condition fences only the affected strategy (explicit
//   recovery-required), never silently drops data or blocks unrelated strategies.
// =====================================================================================

/// Versioned on-disk schema of one persisted input-suffix segment line.
const SUFFIX_LINE_SCHEMA: &str = "myrmeon-worker-input-suffix-line/1";
const SUFFIX_SEGMENT_PREFIX: &str = "seg-";
const SUFFIX_SEGMENT_SUFFIX: &str = ".mws";
/// A persisted segment is rotated at this many frames / bytes. Both are hard caps.
const SUFFIX_SEGMENT_MAX_FRAMES: u64 = 512;
const SUFFIX_SEGMENT_MAX_BYTES: u64 = 1024 * 1024;
/// Flush the writer-side buffer once it reaches this size (on the per-session writer
/// thread, never on the Service event loop).
const SUFFIX_FLUSH_PENDING_BYTES: usize = 128 * 1024;
/// Total on-disk suffix budget. Bounded relative to the negotiated recovery cache and
/// capped; over-budget fences the affected strategy instead of overwriting data.
const SUFFIX_DISK_BUDGET_DEFAULT: u64 = 32 * 1024 * 1024;
const SUFFIX_DISK_BUDGET_MAX: u64 = 256 * 1024 * 1024;
/// An unflushed suffix older than this is an observable durability fault.
const SUFFIX_AGE_BUDGET: Duration = Duration::from_secs(30);
/// Service-side re-read of one committed checkpoint is bounded and retried from the
/// single pending slot, never queued per generation.
const CHECKPOINT_VERIFY_TIMEOUT: Duration = Duration::from_secs(5);
const CHECKPOINT_VERIFY_MAX_ATTEMPTS: u32 = 2;
const CHECKPOINT_VERIFY_RETRY_INTERVAL: Duration = Duration::from_millis(500);
/// Retransmission of the verified/rejected reply (the Worker clears its pending slot
/// on receipt; a lost reply is retransmitted a bounded number of times).
const CHECKPOINT_REPLY_INTERVAL: Duration = Duration::from_secs(1);
const CHECKPOINT_REPLY_MAX_ATTEMPTS: u32 = 3;

fn durable_hex_decode(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    let value = |byte: u8| -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(text.len() / 2);
    for pair in text.as_bytes().chunks_exact(2) {
        out.push((value(pair[0])? << 4) | value(pair[1])?);
    }
    Some(out)
}

fn suffix_segment_name(first_cursor: u64) -> String {
    format!("{SUFFIX_SEGMENT_PREFIX}{first_cursor:020}{SUFFIX_SEGMENT_SUFFIX}")
}

/// One complete persisted line: the exact recorded frame bytes plus their digest. The
/// bytes are stored verbatim (hex) so a cross-Service replay feeds the Worker exactly
/// the same ordered input it received on the wire.
fn suffix_line(cursor: u64, frame: &[u8]) -> Vec<u8> {
    let mut line = Json::object()
        .set("schema", Json::str(SUFFIX_LINE_SCHEMA))
        .set("cursor", Json::int(cursor as i64))
        .set("digest", Json::str(Digest::of(frame).hex()))
        .set("bytes", Json::str(recovery::encode_hex(frame)))
        .canonical_string()
        .into_bytes();
    line.push(b'\n');
    line
}

fn parse_suffix_line(line: &[u8]) -> Result<(u64, Vec<u8>)> {
    let text = std::str::from_utf8(line)
        .map_err(|_| EconError::InvalidJson("input suffix line is not UTF-8".into()))?;
    let value = Json::parse(text)?;
    if value.str_field("schema")? != SUFFIX_LINE_SCHEMA {
        return Err(EconError::InvalidJson("input suffix line schema mismatch".into()));
    }
    let cursor = value.uint_field::<u64>("cursor")?;
    let bytes = durable_hex_decode(value.str_field("bytes")?)
        .ok_or_else(|| EconError::InvalidJson("input suffix line frame is not hex".into()))?;
    let declared = Digest::parse_hex(value.str_field("digest")?)?;
    if Digest::of(&bytes) != declared {
        return Err(EconError::InvalidJson("input suffix line frame digest mismatch".into()));
    }
    if cursor == 0 || bytes.len() > myrmeon_platform::ipc::MAX_FRAME_BYTES
        || suffix_line(cursor, &bytes).strip_suffix(b"\n") != Some(line)
        || Json::parse(std::str::from_utf8(&bytes).map_err(|_| suffix_invalid())?)?
            .uint_field::<u64>("worker_input_cursor")? != cursor
    {
        return Err(suffix_invalid());
    }
    Ok((cursor, bytes))
}

#[derive(Clone)]
struct SuffixSegment {
    path: PathBuf,
    first_cursor: u64,
    last_cursor: u64,
    frames: u64,
    bytes: u64,
}

#[derive(Default)]
struct SuffixCounters {
    appended: u64,
    flushed: u64,
    evicted: u64,
    recovered: u64,
    flushed_batches: u64,
    fenced: u64,
}

/// Bounded, segmented, Service-owned persistence of the ordered Worker input suffix.
///
/// Frames are recorded under the same mutex as the in-memory recovery cache (the
/// per-session writer thread) and flushed there in bounded batches. Eviction happens
/// only through [`InputSuffixStore::evict_through`], which is called after a real-file
/// verified checkpoint watermark. Every segment line carries the exact frame bytes and
/// their SHA-256, and recovery re-reads the real files.
struct InputSuffixStore {
    root: PathBuf,
    recovery_frames: usize,
    recovery_bytes: usize,
    disk_budget_bytes: u64,
    segments: VecDeque<SuffixSegment>,
    active: Option<SuffixSegment>,
    pending: Vec<(u64, Vec<u8>)>,
    pending_bytes: usize,
    pending_since: Option<Instant>,
    writer_owner: u64,
    last_cursor: u64,
    flushed_cursor: u64,
    disk_bytes: u64,
    fenced: Option<&'static str>,
    counters: SuffixCounters,
}

#[derive(Debug)]
struct SuffixRecovery {
    frames: Vec<Arc<[u8]>>,
    first_available: u64,
    durable_end: u64,
    last_appended: u64,
}

fn suffix_gap(first_available: u64, durable_end: u64, after: u64) -> EconError {
    EconError::InvalidInput(format!(
        "worker input suffix does not cover the recovery boundary (first={first_available} durable_end={durable_end} after={after})"
    ))
}

fn suffix_invalid() -> EconError {
    EconError::InvalidInput("worker input suffix does not match its durable boundary".into())
}

// Bound reads by the writer's budget. A line with a terminator is a
// complete record, so a bad digest or cursor is never a crash repair.
fn read_suffix_bytes(path: &Path, limit: u64) -> Result<Vec<u8>> {
    use std::io::Read;
    let info = std::fs::symlink_metadata(path).map_err(|_| suffix_invalid())?;
    if !info.is_file() || info.len() > limit {
        return Err(suffix_invalid());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path).map_err(|_| suffix_invalid())?
        .take(info.len() + 1).read_to_end(&mut bytes).map_err(|_| suffix_invalid())?;
    if bytes.len() as u64 != info.len() { return Err(suffix_invalid()); }
    Ok(bytes)
}

impl InputSuffixStore {
    fn open(root: &Path, recovery_frames: usize, recovery_bytes: usize) -> Result<Self> {
        let disk_budget_bytes = SUFFIX_DISK_BUDGET_DEFAULT;
        Self::open_budgeted(root, recovery_frames, recovery_bytes, disk_budget_bytes)
    }

    fn meta_path(root: &Path) -> PathBuf {
        root.join("suffix-meta.json")
    }

    /// Durable cursor metadata survives segment eviction: without it an entirely
    /// verified+evicted suffix would be indistinguishable from "never recorded input".
    fn read_meta(root: &Path) -> Result<Option<(u64, u64)>> {
        let path = Self::meta_path(root);
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(suffix_invalid()),
            Ok(_) => (),
        }
        let bytes = read_suffix_bytes(&path, 4096)?;
        let value = Json::parse(std::str::from_utf8(&bytes).map_err(|_| suffix_invalid())?)?;
        if value.str_field("schema")? != "myrmeon-worker-input-suffix-meta/1" {
            return Err(EconError::InvalidJson("input suffix meta schema mismatch".into()));
        }
        let flushed = value.uint_field::<u64>("flushed_cursor")?;
        let last = value.uint_field::<u64>("last_cursor")?;
        if flushed != last { return Err(suffix_invalid()); }
        Ok(Some((flushed, last)))
    }

    fn write_meta(&self, durable_end: u64) -> Result<()> {
        jsonutil::save_durable(
            &Self::meta_path(&self.root),
            &Json::object()
                .set("schema", Json::str("myrmeon-worker-input-suffix-meta/1"))
                .set("flushed_cursor", Json::int(durable_end.min(i64::MAX as u64) as i64))
                .set("last_cursor", Json::int(self.last_cursor.min(i64::MAX as u64) as i64)),
        )
    }

    fn open_budgeted(
        root: &Path,
        recovery_frames: usize,
        recovery_bytes: usize,
        disk_budget_bytes: u64,
    ) -> Result<Self> {
        std::fs::create_dir_all(root)
            .map_err(|error| EconError::InvalidInput(format!("cannot create input suffix root: {error}")))?;
        let mut files: Vec<PathBuf> = std::fs::read_dir(root)
            .map_err(|error| EconError::InvalidInput(format!("cannot list input suffix root: {error}")))?
            .map(|entry| entry.map(|e| e.path()).map_err(|_| suffix_invalid()))
            .filter(|entry| entry.as_ref().map_or(true, |path| {
                path.file_name().and_then(|name| name.to_str()).is_some_and(|name| {
                    name.starts_with(SUFFIX_SEGMENT_PREFIX) && name.ends_with(SUFFIX_SEGMENT_SUFFIX)
                })
            }))
            .collect::<Result<_>>()?;
        files.sort();
        let meta = Self::read_meta(root)?;
        let mut store = Self {
            root: root.to_path_buf(),
            recovery_frames,
            recovery_bytes,
            disk_budget_bytes: disk_budget_bytes.min(SUFFIX_DISK_BUDGET_MAX).max(1),
            segments: VecDeque::new(),
            active: None,
            pending: Vec::new(),
            pending_bytes: 0,
            pending_since: None,
            writer_owner: 0,
            last_cursor: 0,
            flushed_cursor: 0,
            disk_bytes: 0,
            fenced: None,
            counters: SuffixCounters::default(),
        };
        let durable = meta.map_or(0, |(end, _)| end);
        for (index, path) in files.iter().enumerate() {
            let is_last = index + 1 == files.len();
            let bytes = read_suffix_bytes(path, store.disk_budget_bytes.saturating_sub(store.disk_bytes))?;
            let valid_end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |n| n + 1);
            if !is_last && (valid_end == 0 || valid_end != bytes.len()) {
                return Err(suffix_invalid());
            }
            let mut segment = SuffixSegment {
                path: path.clone(), first_cursor: 0, last_cursor: 0, frames: 0, bytes: valid_end as u64,
            };
            for line in bytes[..valid_end].split_inclusive(|b| *b == b'\n') {
                let (cursor, _) = parse_suffix_line(&line[..line.len() - 1])?;
                if segment.frames == 0 {
                    if *path != root.join(suffix_segment_name(cursor)) { return Err(suffix_invalid()); }
                    segment.first_cursor = cursor;
                }
                if cursor > durable || segment.frames >= SUFFIX_SEGMENT_MAX_FRAMES
                    || (store.flushed_cursor != 0 && store.flushed_cursor.checked_add(1) != Some(cursor))
                {
                    return Err(suffix_invalid());
                }
                segment.last_cursor = cursor;
                segment.frames += 1;
                store.flushed_cursor = cursor;
            }
            // All earlier segments may have been evicted at a verified
            // checkpoint. An empty next segment must start exactly after it.
            if segment.frames == 0 {
                if *path != root.join(suffix_segment_name(durable.checked_add(1).ok_or_else(suffix_invalid)?)) {
                    return Err(suffix_invalid());
                }
                if index == 0 { store.flushed_cursor = durable; }
            }
            if is_last && store.flushed_cursor != durable {
                return Err(suffix_invalid());
            }
            // Only an unterminated, unpublished tail beyond the proven end
            // can be repaired. Preserve the original on every other failure.
            if segment.frames == 0 {
                // Do not leave a phantom rotated segment if the replacement
                // can fit its first input into the preceding active segment.
                std::fs::remove_file(path).map_err(|_| suffix_invalid())?;
                continue;
            }
            if valid_end < bytes.len() {
                let file = std::fs::OpenOptions::new().write(true).open(path).map_err(|_| suffix_invalid())?;
                file.set_len(valid_end as u64).and_then(|_| file.sync_all()).map_err(|_| suffix_invalid())?;
            }
            store.disk_bytes += segment.bytes;
            store.segments.push_back(segment);
        }
        // Meta alone is a legitimate fully evicted prefix. Only its exact
        // checkpoint can resume when there are no retained frames.
        store.flushed_cursor = durable;
        store.last_cursor = durable;
        // The newest segment stays appendable until it reaches its rotation budget.
        let rotate_last = store
            .segments
            .back()
            .is_some_and(|segment| segment.frames >= SUFFIX_SEGMENT_MAX_FRAMES
                || segment.bytes >= SUFFIX_SEGMENT_MAX_BYTES);
        if !rotate_last {
            store.active = store.segments.pop_back();
        }
        Ok(store)
    }

    fn fence_reason(&self) -> Option<&'static str> {
        self.fenced
    }

    fn fence(&mut self, reason: &'static str) {
        if self.fenced.is_none() {
            self.fenced = Some(reason);
            self.counters.fenced += 1;
        }
    }

    fn pending_bytes_now(&self) -> usize {
        self.pending_bytes
    }

    fn age_over_budget(&self) -> bool {
        self.pending_since.is_some_and(|since| since.elapsed() >= SUFFIX_AGE_BUDGET)
    }

    /// Record one already-sequenced input frame. Returns `false` when the frame could
    /// not be accepted; the caller must retire only the affected session/strategy and
    /// mark recovery-required instead of silently dropping the frame.
    fn append(&mut self, cursor: u64, frame: &[u8]) -> bool {
        if self.fenced.is_some() {
            return false;
        }
        if self.last_cursor == 0 {
            if cursor != 1 {
                self.fence("SUFFIX_CURSOR_ORDER");
                return false;
            }
        } else if cursor != self.last_cursor + 1 {
            self.fence("SUFFIX_CURSOR_ORDER");
            return false;
        }
        let line = suffix_line(cursor, frame);
        let projected = self.disk_bytes.saturating_add(self.pending_bytes as u64).saturating_add(line.len() as u64);
        if projected > self.disk_budget_bytes {
            self.fence("SUFFIX_DISK_BUDGET_EXHAUSTED");
            return false;
        }
        if self.pending_since.is_none() {
            self.pending_since = Some(Instant::now());
        }
        self.pending_bytes = self.pending_bytes.saturating_add(line.len());
        self.pending.push((cursor, line));
        self.last_cursor = cursor;
        self.counters.appended += 1;
        true
    }

    fn rotate_active(&mut self) -> Result<()> {
        if let Some(active) = self.active.take() {
            self.segments.push_back(active);
        }
        Ok(())
    }

    /// Flush the real bytes in bounded batches. Called from the per-session writer
    /// thread (normal path) and from the bounded maintenance/teardown path, never from
    /// the Service ingress loop.
    fn flush(&mut self) -> Result<()> {
        if let Some(what) = self.fenced {
            return Err(EconError::Conflict { what });
        }
        let result = self.flush_pending();
        if result.is_err() {
            // Some bytes can already be on disk. Never retry this batch in place.
            self.fence("SUFFIX_FLUSH_FAILED");
        }
        result
    }

    fn flush_pending(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let mut file: Option<std::fs::File> = None;
        let mut index = 0usize;
        while index < self.pending.len() {
            let cursor = self.pending[index].0;
            let line_len = self.pending[index].1.len() as u64;
            let needs_rotation = self.active.as_ref().is_some_and(|active| {
                active.frames > 0
                    && (active.frames >= SUFFIX_SEGMENT_MAX_FRAMES
                        || active.bytes.saturating_add(line_len) > SUFFIX_SEGMENT_MAX_BYTES)
            });
            if needs_rotation {
                if let Some(open) = file.take() {
                    open.sync_all().map_err(|error| EconError::InvalidInput(format!("input suffix fsync: {error}")))?;
                }
                self.rotate_active()?;
            }
            if self.active.is_none() {
                self.active = Some(SuffixSegment {
                    path: self.root.join(suffix_segment_name(cursor)),
                    first_cursor: cursor,
                    last_cursor: cursor - 1,
                    frames: 0,
                    bytes: 0,
                });
            }
            if file.is_none() {
                let path = self.active.as_ref().unwrap().path.clone();
                file = Some(
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&path)
                        .map_err(|error| EconError::InvalidInput(format!("cannot open input suffix segment: {error}")))?,
                );
            }
            let line = &self.pending[index].1;
            let open = file.as_mut().unwrap();
            open.write_all(line)
                .and_then(|_| open.flush())
                .map_err(|error| EconError::InvalidInput(format!("cannot append input suffix segment: {error}")))?;
            let active = self.active.as_mut().unwrap();
            active.frames += 1;
            active.bytes = active.bytes.saturating_add(line.len() as u64);
            active.last_cursor = cursor;
            self.disk_bytes = self.disk_bytes.saturating_add(line.len() as u64);
            index += 1;
        }
        if let Some(open) = file.take() {
            open.sync_all()
                .map_err(|error| EconError::InvalidInput(format!("input suffix fsync: {error}")))?;
        }
        // Publish the cursor only after both the segment and its metadata are
        // durable. The metadata also survives eviction of the last segment.
        self.write_meta(self.last_cursor)?;
        self.flushed_cursor = self.last_cursor;
        self.counters.flushed += self.pending.len() as u64;
        self.pending.clear();
        self.pending_bytes = 0;
        self.pending_since = None;
        self.counters.flushed_batches += 1;
        Ok(())
    }

    /// Evict persisted data at or below the verified checkpoint watermark. Only the
    /// complete durable prefix may be removed; a partially written active segment is
    /// kept once it contains data above the watermark.
    fn evict_through(&mut self, cursor: u64) -> Result<()> {
        if cursor == 0 {
            return Ok(());
        }
        self.flush()?;
        if cursor > self.flushed_cursor {
            return Err(EconError::Conflict { what: "checkpoint exceeds the durable input suffix" });
        }
        let mut changed = false;
        while self
            .segments
            .front()
            .is_some_and(|segment| segment.last_cursor <= cursor)
        {
            std::fs::remove_file(&self.segments.front().expect("front checked").path)
                .map_err(|error| EconError::InvalidInput(format!("cannot evict input suffix segment: {error}")))?;
            let segment = self.segments.pop_front().expect("front checked");
            self.disk_bytes = self.disk_bytes.saturating_sub(segment.bytes);
            self.counters.evicted += 1;
            changed = true;
        }
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.frames > 0 && active.last_cursor <= cursor)
        {
            std::fs::remove_file(&self.active.as_ref().expect("active checked").path)
                .map_err(|error| EconError::InvalidInput(format!("cannot evict active input suffix: {error}")))?;
            let active = self.active.take().expect("active checked");
            self.disk_bytes = self.disk_bytes.saturating_sub(active.bytes);
            self.counters.evicted += 1;
            changed = true;
        }
        if changed {
            self.write_meta(self.flushed_cursor)?;
        }
        Ok(())
    }

    /// Re-read the durable suffix and return every frame after `after_cursor` in exact
    /// recorded order, bounded by the negotiated recovery cache. The full durable
    /// prefix (not just the requested tail) is re-read so corruption before the tail
    /// cannot silently masquerade as a shorter deterministic history.
    fn recover_after(&mut self, after_cursor: u64) -> Result<SuffixRecovery> {
        let durable = Self::read_meta(&self.root)?.map_or(0, |(end, _)| end);
        if self.fenced.is_some() || durable != self.flushed_cursor { return Err(suffix_invalid()); }
        let last_appended = self.last_cursor.max(self.flushed_cursor);
        let Some(first) = self
            .segments
            .front()
            .or(self.active.as_ref())
            .map(|segment| segment.first_cursor)
        else {
            // Everything up to the last verified watermark was evicted. The only valid
            // empty recovery is a boundary exactly at the recorded durable end; any other
            // cursor is a real continuity gap and must fail closed.
            if after_cursor == self.flushed_cursor && after_cursor == last_appended {
                return Ok(SuffixRecovery {
                    frames: Vec::new(),
                    first_available: after_cursor.saturating_add(1),
                    durable_end: self.flushed_cursor,
                    last_appended,
                });
            }
            return Err(suffix_gap(self.flushed_cursor.saturating_add(1), self.flushed_cursor, after_cursor));
        };
        if after_cursor.saturating_add(1) < first {
            return Err(suffix_gap(first, self.flushed_cursor, after_cursor));
        }
        if after_cursor > self.flushed_cursor {
            return Err(suffix_gap(first, self.flushed_cursor, after_cursor));
        }
        let mut frames: Vec<Arc<[u8]>> = Vec::new();
        let mut bytes = 0usize;
        let mut expected = after_cursor.saturating_add(1);
        for segment in self.segments.iter().chain(self.active.iter()) {
            let raw = read_suffix_bytes(&segment.path, segment.bytes)?;
            if raw.len() as u64 != segment.bytes || !raw.ends_with(b"\n") {
                return Err(suffix_invalid());
            }
            let mut count = 0u64;
            for line in raw.split_inclusive(|byte| *byte == b'\n') {
                let (cursor, frame) = parse_suffix_line(&line[..line.len() - 1])?;
                if cursor != segment.first_cursor + count || cursor > segment.last_cursor
                    || cursor > self.flushed_cursor
                {
                    return Err(suffix_invalid());
                }
                count += 1;
                if cursor <= after_cursor {
                    continue;
                }
                if cursor != expected {
                    return Err(suffix_gap(first, self.flushed_cursor, after_cursor));
                }
                expected += 1;
                bytes = bytes.saturating_add(frame.len());
                if frames.len() >= self.recovery_frames
                    || bytes > self.recovery_bytes
                    || frame.len() > myrmeon_platform::ipc::MAX_FRAME_BYTES
                {
                    return Err(EconError::LimitExceeded {
                        rule: "worker_input_suffix_recovery",
                        limit: format!("{} frames / {} bytes", self.recovery_frames, self.recovery_bytes),
                        observed: format!("{} frames / {} bytes", frames.len() + 1, bytes),
                    });
                }
                frames.push(Arc::from(frame));
            }
            if count != segment.frames { return Err(suffix_invalid()); }
        }
        if expected != self.flushed_cursor.saturating_add(1) {
            return Err(suffix_gap(first, self.flushed_cursor, after_cursor));
        }
        self.counters.recovered += 1;
        Ok(SuffixRecovery { frames, first_available: first, durable_end: self.flushed_cursor, last_appended })
    }

    /// Clean STOP boundary: make every recorded frame durable before the final
    /// checkpoint is accepted, so a later Service instance can prove continuity.
    fn flush_for_clean_boundary(&mut self) -> Result<(u64, u64)> {
        self.flush()?;
        if let Some(active) = self.active.take() {
            self.segments.push_back(active);
        }
        Ok((self.flushed_cursor, self.last_cursor))
    }

    fn status_json(&self) -> Json {
        let pending_age_ns = self
            .pending_since
            .map(|since| since.elapsed().as_nanos().min(i64::MAX as u128) as i64)
            .unwrap_or(0);
        let first = self
            .segments
            .front()
            .or(self.active.as_ref())
            .map(|segment| segment.first_cursor)
            .unwrap_or(0);
        Json::object()
            .set("appended", Json::int(self.counters.appended as i64))
            .set("flushed", Json::int(self.counters.flushed as i64))
            .set("flushed_batches", Json::int(self.counters.flushed_batches as i64))
            .set("evicted", Json::int(self.counters.evicted as i64))
            .set("recovered", Json::int(self.counters.recovered as i64))
            .set("fenced", self.fenced.map(Json::str).unwrap_or(Json::Null))
            .set("fence_count", Json::int(self.counters.fenced as i64))
            .set("segments", Json::int((self.segments.len() + usize::from(self.active.is_some())) as i64))
            .set("disk_bytes", Json::int(self.disk_bytes.min(i64::MAX as u64) as i64))
            .set("disk_budget_bytes", Json::int(self.disk_budget_bytes.min(i64::MAX as u64) as i64))
            .set("pending_frames", Json::int(self.pending.len() as i64))
            .set("pending_bytes", Json::int(self.pending_bytes.min(i64::MAX as usize) as i64))
            .set("pending_age_ns", Json::int(pending_age_ns))
            .set("first_cursor", Json::int(first as i64))
            .set("flushed_cursor", Json::int(self.flushed_cursor as i64))
            .set("last_cursor", Json::int(self.last_cursor as i64))
    }
}

/// Identity of one managed durable Worker installation. The Service derives every
/// field itself from its own registry/session/Core state; an ACK can only confirm or
/// conflict with it.
#[derive(Clone)]
struct DurableWorkerIdentity {
    scope: String,
    strategy: String,
    manifest: String,
    program: Option<String>,
    service_epoch: u64,
    owner_session: u64,
    auth_generation: u64,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct DurableWorkerKey {
    strategy: String,
    manifest: String,
    scope: String,
}

#[derive(Clone)]
struct DurablePendingVerification {
    generation: u64,
    ack: Json,
    expected: Json,
    input_cursor: u64,
    accepted_cursor: u64,
    clean_close: bool,
    submitted_at: Instant,
    attempts: u32,
}

#[derive(Clone)]
struct DurableDelivery {
    message: Json,
    attempts: u32,
    next_at: Instant,
    generation: u64,
}

/// Service-side final STOP boundary facts (`FINAL_INPUT_BOUNDARY` encoding).
#[derive(Clone)]
struct DurableFinalBoundary {
    message: Json,
    input_cursor: u64,
    accepted_cursor: u64,
    acknowledgements: u32,
}

/// A real-file verified final checkpoint proof for one clean STOP.
#[derive(Clone)]
struct DurableFinalCheckpoint {
    boundary: Json,
    verified: Json,
    clean_close: bool,
    committed_at_ns: i64,
}

#[derive(Default)]
struct DurableCounters {
    ack_received: u64,
    ack_duplicate: u64,
    ack_stale: u64,
    ack_ahead: u64,
    ack_old_owner: u64,
    ack_identity_mismatch: u64,
    ack_conflict: u64,
    ack_accepted_cursor_ahead: u64,
    verify_queued: u64,
    verify_retried: u64,
    verify_timeout: u64,
    verify_ok: u64,
    verify_failed: u64,
    watermark_advanced: u64,
    reply_sent: u64,
    reply_retried: u64,
    reply_exhausted: u64,
    final_boundary_sent: u64,
    final_acked: u64,
    final_checkpoint: u64,
    clean_restore: u64,
}

enum AckDecision {
    Verify(Box<CheckpointVerificationJob>),
    /// A duplicate of the already verified generation: resend the verified reply.
    Duplicate(Json),
    /// A stale generation below the immutable watermark: rejected, observable.
    Stale(Json),
    Rejected(Json),
}

/// One bounded background re-read of a real committed checkpoint file.
struct CheckpointVerificationJob {
    key: DurableWorkerKey,
    owner_session: u64,
    path: PathBuf,
    expected: Json,
}

struct CheckpointVerificationResult {
    key: DurableWorkerKey,
    owner_session: u64,
    generation: u64,
    // Carry the verifier's own request across the asynchronous boundary.
    // Only catch-up requires a second comparison with a live report.
    catch_up_expected: Option<Json>,
    outcome: std::result::Result<Json, String>,
}

/// The Service's trusted-root, real-file verification of one committed checkpoint.
/// Shared by the background verifier thread and the targeted tests.
fn verify_worker_checkpoint_file(path: &Path, expected: &Json) -> std::result::Result<Json, String> {
    let verified = crate::worker_checkpoint::verify_committed_file(path, expected)
        .map_err(|error| error.to_string())?;
    if verified.str_field("schema") != Ok(crate::worker_checkpoint::VERIFIED_SCHEMA) {
        return Err("worker checkpoint verifier returned an unexpected schema".into());
    }
    Ok(verified)
}

/// Convert a real-file verified document plus the versioned commit extension into the
/// durable state facts. The claimed ACK fields are only used after the real file has
/// been re-read and matched by [`verify_worker_checkpoint_file`].
fn verified_watermark_facts(verified: &Json, ack: &Json) -> Result<Json> {
    let field_int = |key: &str| -> Result<i64> { verified.int_field(key) };
    let clean_close = ack.get("clean_close").and_then(Json::as_bool).unwrap_or(false);
    Ok(Json::object()
        .set("schema", Json::str(crate::worker_checkpoint::VERIFIED_SCHEMA))
        .set("scope", Json::str(verified.str_field("scope")?))
        .set("strategy", Json::str(verified.str_field("strategy")?))
        .set("manifest_digest", Json::str(verified.str_field("manifest_digest")?))
        .set("program_digest", ack.get("program_digest").cloned().unwrap_or(Json::Null))
        .set("service_epoch", Json::int(ack.int_field("service_epoch")?))
        .set("owner_session", Json::int(ack.int_field("owner_session")?))
        .set("auth_generation", Json::int(ack.int_field("auth_generation")?))
        .set("checkpoint_generation", Json::int(field_int("checkpoint_generation")?))
        .set("input_cursor", Json::int(field_int("input_cursor")?))
        .set("accepted_cursor", Json::int(ack.int_field("accepted_cursor")?))
        .set("pending_digest", ack.get("pending_digest").cloned().unwrap_or(Json::Null))
        .set("receipt_digest", ack.get("receipt_digest").cloned().unwrap_or(Json::Null))
        .set("payload_seal", Json::str(verified.str_field("payload_seal")?))
        .set("file_name", Json::str(verified.str_field("file_name")?))
        .set("file_size", Json::int(field_int("file_size")?))
        .set("file_digest", Json::str(verified.str_field("file_digest")?))
        .set("clean_close", Json::Bool(clean_close))
        .set("trusted_root", Json::str("SERVICE_MANAGEMENT_REGISTRY"))
        .set("worker_counters", ack.get("worker_counters").cloned().unwrap_or(Json::Null))
        .set("model_adoptions", verified.get("model_adoptions").cloned().unwrap_or(Json::Null))
        .set("adoption_confirmations", verified.get("adoption_confirmations").cloned().unwrap_or(Json::Null))
        .set("model_candidates_digest", verified.get("model_candidates_digest").cloned().unwrap_or(Json::Null)))
}

pub(crate) fn checkpoint_reply_verified(facts: &Json) -> Json {
    let pending: Vec<_> = facts.get("model_adoptions").and_then(Json::as_array).into_iter().flatten()
        .filter(|fact| !facts.get("adoption_confirmations").and_then(Json::as_array).into_iter().flatten()
            .any(|confirmation| confirmation.get("adoption_id") == fact.get("adoption_id")))
        .cloned().collect();
    let reply = protocol::message("WORKER_CHECKPOINT_VERIFIED");
    let reply = if pending.is_empty() || facts.get("clean_close").and_then(Json::as_bool) == Some(true) {
        reply.set("schema", Json::str(crate::worker_checkpoint::VERIFIED_SCHEMA))
    } else {
        reply.set("schema", Json::str("myrmeon-worker-checkpoint-verified/2")).set("model_adoptions", Json::array(pending))
    };
    reply
        .set("scope", facts.get("scope").cloned().unwrap_or(Json::Null))
        .set("strategy", facts.get("strategy").cloned().unwrap_or(Json::Null))
        .set("manifest_digest", facts.get("manifest_digest").cloned().unwrap_or(Json::Null))
        .set("program_digest", facts.get("program_digest").cloned().unwrap_or(Json::Null))
        .set("service_epoch", facts.get("service_epoch").cloned().unwrap_or(Json::Null))
        .set("owner_session", facts.get("owner_session").cloned().unwrap_or(Json::Null))
        .set("auth_generation", facts.get("auth_generation").cloned().unwrap_or(Json::Null))
        .set("checkpoint_generation", facts.get("checkpoint_generation").cloned().unwrap_or(Json::Null))
        .set("input_cursor", facts.get("input_cursor").cloned().unwrap_or(Json::Null))
        .set("accepted_cursor", facts.get("accepted_cursor").cloned().unwrap_or(Json::Null))
        .set("payload_seal", facts.get("payload_seal").cloned().unwrap_or(Json::Null))
        .set("file_size", facts.get("file_size").cloned().unwrap_or(Json::Null))
        .set("file_digest", facts.get("file_digest").cloned().unwrap_or(Json::Null))
        .set("file_name", facts.get("file_name").cloned().unwrap_or(Json::Null))
        .set("pending_digest", facts.get("pending_digest").cloned().unwrap_or(Json::Null))
        .set("receipt_digest", facts.get("receipt_digest").cloned().unwrap_or(Json::Null))
        .set("clean_close", facts.get("clean_close").cloned().unwrap_or(Json::Bool(false)))
        .set("verified_by", Json::str("SERVICE_TRUSTED_ROOT_REAL_FILE_READBACK"))
}

fn checkpoint_reply_rejected(generation: u64, reason: &str) -> Json {
    protocol::message("WORKER_CHECKPOINT_REJECTED")
        .set("checkpoint_generation", Json::int(generation.min(i64::MAX as u64) as i64))
        .set("reason", Json::str(reason.to_string()))
        .set("durable_watermark_advanced", Json::Bool(false))
}

// Deterministic replacement and paused PAPER use the same report gate.
// A paused installation must first receive the Service's account barrier.
#[derive(Clone, Copy)]
enum CatchUpCheckpoint {
    AwaitingReady,
    AwaitingReport,
    Failed,
    Reported { input: u64, accepted: u64, digest: Digest },
}

/// Per-installation Service-side durable watermark state machine. One instance per
/// managed durable Worker installation; a new installation/manifest/epoch gets a new
/// instance so a previous installation's state can never be advanced by new ACKs.
struct DurableWorkerSupervisor {
    key: DurableWorkerKey,
    identity: DurableWorkerIdentity,
    trusted_root: PathBuf,
    state_file: PathBuf,
    history: Arc<Mutex<WorkerInputHistory>>,
    suffix: Arc<Mutex<InputSuffixStore>>,
    verified_generation: u64,
    verified_input_cursor: u64,
    verified_accepted_cursor: u64,
    verified_facts: Option<Json>,
    pending: Option<DurablePendingVerification>,
    catch_up: Option<CatchUpCheckpoint>,
    catch_up_anchor: Option<String>,
    paused_account: Option<Json>,
    // Taken from the sealed pre-pause file, never from a candidate ACK.
    paused_continuity: Option<Digest>,
    #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    paused_observer: Option<Json>,
    delivery: Option<DurableDelivery>,
    final_boundary: Option<DurableFinalBoundary>,
    final_checkpoint: Option<DurableFinalCheckpoint>,
    clean_restore_facts: Option<Json>,
    fence: Option<&'static str>,
    fence_reported: bool,
    last_reject: Option<Json>,
    worker_counters: Option<Json>,
    counters: DurableCounters,
}

impl DurableWorkerSupervisor {
    fn new(
        identity: DurableWorkerIdentity,
        trusted_root: PathBuf,
        history: Arc<Mutex<WorkerInputHistory>>,
        recovery_frames: usize,
        recovery_bytes: usize,
    ) -> Result<Self> {
        let mut store = InputSuffixStore::open(&trusted_root.join("input-suffix"), recovery_frames, recovery_bytes)?;
        store.writer_owner = identity.owner_session;
        Ok(Self::with_suffix(identity, trusted_root, history, Arc::new(Mutex::new(store))))
    }

    fn with_suffix(
        identity: DurableWorkerIdentity,
        trusted_root: PathBuf,
        history: Arc<Mutex<WorkerInputHistory>>,
        suffix: Arc<Mutex<InputSuffixStore>>,
    ) -> Self {
        let state_file = trusted_root.join(crate::worker_checkpoint::MANAGED_PRIVATE_STATE_FILE);
        let key = DurableWorkerKey {
            strategy: identity.strategy.clone(),
            manifest: identity.manifest.clone(),
            scope: identity.scope.clone(),
        };
        Self {
            key,
            identity,
            trusted_root,
            state_file,
            history,
            suffix,
            verified_generation: 0,
            verified_input_cursor: 0,
            verified_accepted_cursor: 0,
            verified_facts: None,
            pending: None,
            catch_up: None,
            catch_up_anchor: None,
            paused_account: None,
            paused_continuity: None,
            #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
            paused_observer: None,
            delivery: None,
            final_boundary: None,
            final_checkpoint: None,
            clean_restore_facts: None,
            fence: None,
            fence_reported: false,
            last_reject: None,
            worker_counters: None,
            counters: DurableCounters::default(),
        }
    }

    // A same-Service replacement inherits the live suffix byte stream, including the
    // unflushed batch. Its checkpoint verification and reply state start with a new owner.
    fn replace_owner(
        &self,
        identity: DurableWorkerIdentity,
        trusted_root: PathBuf,
        history: Arc<Mutex<WorkerInputHistory>>,
        anchor: u64,
    ) -> Result<(Self, u64)> {
        let invalid = || EconError::InvalidInput("same-Service ordered suffix handoff is unproven".into());
        if self.fence.is_some() || self.trusted_root != trusted_root
            || self.identity.scope != identity.scope || self.identity.strategy != identity.strategy
            || self.identity.manifest != identity.manifest || self.identity.program != identity.program
            || self.identity.service_epoch != identity.service_epoch
            || self.identity.auth_generation != identity.auth_generation
            || self.identity.owner_session == identity.owner_session
            || !Arc::ptr_eq(&self.history, &history) {
            return Err(invalid());
        }
        let head = history.lock().map_err(|_| invalid())?.cursor;
        let mut suffix = self.suffix.lock().map_err(|_| invalid())?;
        if suffix.writer_owner != self.identity.owner_session || suffix.fence_reason().is_some()
            || suffix.age_over_budget() || suffix.last_cursor < anchor || suffix.last_cursor > head {
            return Err(invalid());
        }
        suffix.writer_owner = identity.owner_session;
        let already_appended = suffix.last_cursor;
        Ok((Self::with_suffix(identity, trusted_root, history, self.suffix.clone()), already_appended))
    }

    fn rejection(&self, generation: u64, reason: &str) -> Json {
        checkpoint_reply_rejected(generation, reason)
            .set("scope", Json::str(&self.identity.scope))
            .set("service_epoch", Json::int(self.identity.service_epoch as i64))
            .set("manifest_digest", Json::str(&self.identity.manifest))
    }

    fn suffix(&self) -> &Arc<Mutex<InputSuffixStore>> {
        &self.suffix
    }

    fn fence(&mut self, reason: &'static str) {
        if self.fence.is_none() {
            self.delivery = None;
            self.fence = Some(reason);
        }
    }

    /// Pull a persisted-suffix budget/flush fault into the observable supervisor fence.
    fn sync_suffix_fence(&mut self) {
        let reason = self.suffix.lock().ok().and_then(|suffix| {
            if suffix.age_over_budget() {
                Some("SUFFIX_AGE_BUDGET_EXHAUSTED")
            } else {
                suffix.fence_reason()
            }
        });
        if let Some(reason) = reason {
            self.fence(reason);
        }
    }

    /// Consume the fence once for the Service status/fault path.
    fn take_unreported_fence(&mut self) -> Option<&'static str> {
        let reason = self.fence.filter(|_| !self.fence_reported)?;
        self.fence_reported = true;
        Some(reason)
    }

    /// Drop the single pending verification (bounded verifier queue full or teardown) and
    /// answer the Worker explicitly: no watermark may advance from an unverified commit.
    fn fail_pending(&mut self, reason: &'static str) -> Option<Json> {
        if self.catch_up.is_some() { self.catch_up = Some(CatchUpCheckpoint::Failed); }
        let generation = self
            .pending
            .take()
            .map(|pending| pending.generation)
            .unwrap_or(self.verified_generation);
        let message = self.rejection(generation, reason);
        self.last_reject = Some(message.clone());
        Some(message)
    }

    /// Clean-STOP proof: flush the persisted suffix so a later Service instance can prove
    /// every recorded input is durable, then report the durable/last cursors.
    fn flush_for_final_boundary(&mut self) -> Result<(u64, u64)> {
        self.sync_suffix_fence();
        let reason = self.suffix.lock().ok().and_then(|suffix| suffix.fence_reason());
        if let Some(reason) = reason {
            self.fence(reason);
            return Err(EconError::InvalidInput(format!("input suffix fenced: {reason}")));
        }
        let mut suffix = self
            .suffix
            .lock()
            .map_err(|_| EconError::Conflict { what: "input suffix owner poisoned" })?;
        suffix.flush_for_clean_boundary()
    }

    /// Build the Service-trusted expectation document. Only the controlled relative
    /// locator and Service-derived identity fields are accepted; every claimed file
    /// fact must match the real committed file during verification.
    fn expected_document(&self, ack: &Json) -> Result<Json> {
        if ack.str_field("schema")? != crate::worker_checkpoint::COMMITTED_SCHEMA {
            return Err(EconError::InvalidJson("checkpoint commit schema mismatch".into()));
        }
        if ack.str_field("file_name")? != crate::worker_checkpoint::MANAGED_PRIVATE_STATE_FILE {
            return Err(EconError::InvalidInput(
                "checkpoint locator is not the controlled managed private-state file".into(),
            ));
        }
        let compare = |key: &str, expected: &str| -> Result<()> {
            if ack.str_field(key)? != expected {
                return Err(EconError::Conflict { what: "durable checkpoint identity mismatch" });
            }
            Ok(())
        };
        compare("scope", &self.identity.scope)?;
        compare("strategy", &self.identity.strategy)?;
        compare("manifest_digest", &self.identity.manifest)?;
        let program = ack.get("program_digest").and_then(Json::as_str);
        if program != self.identity.program.as_deref() {
            return Err(EconError::Conflict { what: "durable checkpoint program identity mismatch" });
        }
        if ack.int_field("service_epoch")? != self.identity.service_epoch as i64 {
            return Err(EconError::Conflict { what: "durable checkpoint epoch mismatch" });
        }
        if ack.int_field("owner_session")? != self.identity.owner_session as i64 {
            return Err(EconError::Conflict { what: "durable checkpoint owner session mismatch" });
        }
        if ack.int_field("auth_generation")? != self.identity.auth_generation as i64 {
            return Err(EconError::Conflict { what: "durable checkpoint auth generation mismatch" });
        }
        Ok(Json::object()
            .set("file_name", Json::str(crate::worker_checkpoint::MANAGED_PRIVATE_STATE_FILE))
            .set("file_size", ack.get("file_size").cloned().unwrap_or(Json::Null))
            .set("file_digest", ack.get("file_digest").cloned().unwrap_or(Json::Null))
            .set("payload_seal", ack.get("payload_seal").cloned().unwrap_or(Json::Null))
            .set("scope", Json::str(self.identity.scope.clone()))
            .set("strategy", Json::str(self.identity.strategy.clone()))
            .set("manifest_digest", Json::str(self.identity.manifest.clone()))
            .set("program_digest", self.identity.program.clone().map(Json::str).unwrap_or(Json::Null))
            .set("service_epoch", Json::int(self.identity.service_epoch as i64))
            .set("owner_session", Json::int(self.identity.owner_session as i64))
            .set("auth_generation", Json::int(self.identity.auth_generation as i64))
            .set("checkpoint_generation", ack.get("checkpoint_generation").cloned().unwrap_or(Json::Null))
            .set("input_cursor", ack.get("input_cursor").cloned().unwrap_or(Json::Null))
            .set("accepted_cursor", ack.get("accepted_cursor").cloned().unwrap_or(Json::Null))
            .set("pending_digest", ack.get("pending_digest").cloned().unwrap_or(Json::Null))
            .set("receipt_digest", ack.get("receipt_digest").cloned().unwrap_or(Json::Null))
            .set("clean_close", ack.get("clean_close").cloned().unwrap_or(Json::Bool(false)))
            .set("model_adoptions_digest", ack.get("model_adoptions_digest").cloned().unwrap_or(Json::Null))
            .set("model_candidates_digest", ack.get("model_candidates_digest").cloned().unwrap_or(Json::Null)))
    }

    /// Cheap identity/ordering validation on the Service event loop. No disk I/O is
    /// performed here; the returned job is handed to the background verifier thread.
    fn submit_checkpoint_ack(
        &mut self,
        ack: &Json,
        service_accepted_cursor: u64,
        maintenance: bool,
    ) -> AckDecision {
        self.counters.ack_received += 1;
        if self.fence.is_some() {
            return AckDecision::Rejected(self.rejection(self.verified_generation, "CHECKPOINT_OWNER_FENCED"));
        }
        if ack.str_field("schema") != Ok(crate::worker_checkpoint::COMMITTED_SCHEMA) {
            self.counters.ack_identity_mismatch += 1;
            self.last_reject = Some(self.rejection(0, "CHECKPOINT_COMMIT_SCHEMA_UNVERIFIED"));
            return AckDecision::Rejected(self.rejection(0, "CHECKPOINT_COMMIT_SCHEMA_UNVERIFIED"));
        }
        let generation = ack
            .get("checkpoint_generation")
            .and_then(Json::as_i64)
            .and_then(|value| u64::try_from(value).ok())
            .unwrap_or(0);
        let reject = |supervisor: &mut Self, code: &str, counter: fn(&mut DurableCounters) -> &mut u64| -> AckDecision {
            *counter(&mut supervisor.counters) += 1;
            let message = supervisor.rejection(generation, code);
            supervisor.last_reject = Some(message.clone());
            AckDecision::Rejected(message)
        };
        if generation == 0 {
            return reject(self, "CHECKPOINT_GENERATION_NOT_POSITIVE", |counters| &mut counters.ack_identity_mismatch);
        }
        let input_cursor = ack.get("input_cursor").and_then(Json::as_i64).and_then(|value| u64::try_from(value).ok());
        let accepted_cursor = ack.get("accepted_cursor").and_then(Json::as_i64).and_then(|value| u64::try_from(value).ok());
        let (Some(input_cursor), Some(accepted_cursor)) = (input_cursor, accepted_cursor) else {
            return reject(self, "CHECKPOINT_CURSOR_INVALID", |counters| &mut counters.ack_identity_mismatch);
        };
        if ack.str_field("scope").ok() != Some(self.identity.scope.as_str())
            || ack.str_field("strategy").ok() != Some(self.identity.strategy.as_str())
            || ack.str_field("manifest_digest").ok() != Some(self.identity.manifest.as_str())
        {
            return reject(self, "CHECKPOINT_IDENTITY_MISMATCH", |counters| &mut counters.ack_identity_mismatch);
        }
        if ack.int_field("service_epoch").ok() != Some(self.identity.service_epoch as i64) {
            return reject(self, "CHECKPOINT_EPOCH_MISMATCH", |counters| &mut counters.ack_identity_mismatch);
        }
        if ack.int_field("owner_session").ok() != Some(self.identity.owner_session as i64) {
            return reject(self, "CHECKPOINT_OLD_OWNER", |counters| &mut counters.ack_old_owner);
        }
        if ack.int_field("auth_generation").ok() != Some(self.identity.auth_generation as i64) {
            return reject(self, "CHECKPOINT_AUTH_GENERATION_MISMATCH", |counters| &mut counters.ack_identity_mismatch);
        }
        if ack.get("program_digest").and_then(Json::as_str) != self.identity.program.as_deref() {
            return reject(self, "CHECKPOINT_PROGRAM_MISMATCH", |counters| &mut counters.ack_identity_mismatch);
        }
        let committed_cursor = self.history.lock().map(|history| history.cursor).unwrap_or(0);
        if input_cursor > committed_cursor {
            return reject(self, "CHECKPOINT_INPUT_CURSOR_AHEAD", |counters| &mut counters.ack_ahead);
        }
        if accepted_cursor > service_accepted_cursor {
            return reject(self, "CHECKPOINT_ACCEPTED_CURSOR_AHEAD", |counters| &mut counters.ack_accepted_cursor_ahead);
        }
        if accepted_cursor < self.verified_accepted_cursor && generation > self.verified_generation {
            return reject(self, "CHECKPOINT_ACCEPTED_CURSOR_STALE", |counters| &mut counters.ack_stale);
        }
        // Do this before duplicate classification. Even an old matching
        // digest cannot publish an ACK ahead of the account barrier.
        if self.catch_up.is_some_and(|gate| !matches!(gate, CatchUpCheckpoint::Reported { .. })) {
            return AckDecision::Rejected(self.rejection(generation, "CATCH_UP_REPORT_REQUIRED"));
        }
        let ack_digest = ack.get("file_digest").and_then(Json::as_str).map(str::to_owned);
        // ABA / stale / duplicate classification against the immutable watermark.
        if generation <= self.verified_generation {
            let same_digest = self
                .verified_facts
                .as_ref()
                .and_then(|facts| facts.get("file_digest").and_then(Json::as_str))
                == ack_digest.as_deref();
            if generation == self.verified_generation && same_digest {
                if self.paused_account.is_some() {
                    return AckDecision::Rejected(self.rejection(generation, "PAUSED_CHECKPOINT_NOT_PUBLISHED"));
                }
                self.counters.ack_duplicate += 1;
                let message = self
                    .verified_facts
                    .as_ref()
                    .map(checkpoint_reply_verified)
                    .unwrap_or_else(|| self.rejection(generation, "CHECKPOINT_DUPLICATE_UNPROVEN"));
                return AckDecision::Duplicate(message);
            }
            if generation == self.verified_generation {
                self.counters.ack_conflict += 1;
                let message = self.rejection(generation, "CHECKPOINT_GENERATION_CONTENT_CONFLICT");
                self.last_reject = Some(message.clone());
                return AckDecision::Rejected(message);
            }
            self.counters.ack_stale += 1;
            let message = self.rejection(generation, "CHECKPOINT_GENERATION_STALE");
            self.last_reject = Some(message.clone());
            return AckDecision::Stale(message);
        }
        // A verified generation may raise the immutable watermark only once. The last
        // confirmed readable generation is retained until the next one is verified.
        let mut expected = match self.expected_document(ack) {
            Ok(expected) => expected,
            Err(error) => {
                self.counters.ack_identity_mismatch += 1;
                let message = self.rejection(generation, &format!("CHECKPOINT_COMMIT_UNVERIFIED: {error}"));
                self.last_reject = Some(message.clone());
                return AckDecision::Rejected(message);
            }
        };
        if let Some(CatchUpCheckpoint::Reported { input, accepted, digest }) = self.catch_up {
            if (input_cursor, accepted_cursor) != (input, accepted)
                || ack.bool_field("clean_close") != Ok(false)
                || self.pending.as_ref().is_some_and(|pending| pending.ack != *ack)
            {
                return AckDecision::Rejected(self.rejection(generation, "CATCH_UP_CHECKPOINT_MISMATCH"));
            }
            expected = expected.set("catch_up_state_digest", Json::str(digest.hex()))
                .set("catch_up_anchor", self.catch_up_anchor.as_ref().map(Json::str).unwrap_or(Json::Null));
            if let Some(account) = &self.paused_account {
                let Some(pin) = self.paused_continuity else {
                    return AckDecision::Rejected(self.rejection(generation, "PAUSED_INPUT_HISTORY_UNVERIFIED"));
                };
                expected = expected.set("paused_account", account.clone())
                    .set("paused_continuity_digest", Json::str(pin.hex()));
                #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
                if let Some(observer) = &self.paused_observer {
                    expected = expected.set("paused_observer", observer.clone());
                }
            }
        }
        if let Some(pending) = &self.pending {
            if pending.generation == generation {
                self.counters.ack_duplicate += 1;
                // The Service already queued exactly this generation. Do not enqueue a
                // second verification; the pending slot is bounded and single.
                return AckDecision::Duplicate(self.rejection(generation, "CHECKPOINT_VERIFICATION_PENDING"));
            }
            if pending.generation > generation {
                self.counters.ack_stale += 1;
                let message = self.rejection(generation, "CHECKPOINT_SUPERSEDED_GENERATION");
                self.last_reject = Some(message.clone());
                return AckDecision::Stale(message);
            }
        }
        let clean_close = ack.get("clean_close").and_then(Json::as_bool).unwrap_or(false);
        let job = CheckpointVerificationJob {
            key: self.key.clone(),
            owner_session: self.identity.owner_session,
            path: self.state_file.clone(),
            expected,
        };
        let _ = maintenance;
        self.pending = Some(DurablePendingVerification {
            generation,
            ack: ack.clone(),
            expected: job.expected.clone(),
            input_cursor,
            accepted_cursor,
            clean_close,
            submitted_at: Instant::now(),
            attempts: 0,
        });
        self.counters.verify_queued += 1;
        AckDecision::Verify(Box::new(job))
    }

    /// Consume one background verification result. Only a successful real-file read of
    /// the exact pending generation may advance the durable watermark.
    fn acknowledge_verified_input(&self, cursor: u64) -> Result<bool> {
        let session = self.identity.owner_session;
        let unavailable = || EconError::Conflict { what: "worker input unavailable" };
        // Match the writer's history-before-suffix lock order. No socket I/O or
        // callbacks occur under these locks. A queued cursor alone proves nothing.
        let mut history = self.history.lock().map_err(|_| unavailable())?;
        if !history.can_acknowledge(session, cursor) { return Ok(false); }
        let mut suffix = self.suffix.lock().map_err(|_| unavailable())?;
        if self.fence.is_some() || suffix.writer_owner != session || suffix.fence_reason().is_some() {
            return Err(unavailable());
        }
        if let Err(error) = suffix.evict_through(cursor) {
            suffix.fence("SUFFIX_EVICTION_FAILED");
            return Err(error);
        }
        Ok(history.acknowledge(session, cursor))
    }

    fn on_verification_result(
        &mut self,
        result: &CheckpointVerificationResult,
        now: Instant,
    ) -> Option<Json> {
        if result.owner_session != self.identity.owner_session {
            self.counters.ack_old_owner += 1;
            return None;
        }
        let Some(pending) = self.pending.clone() else {
            self.counters.verify_failed += 1;
            return None;
        };
        if pending.generation != result.generation {
            // A late result for a superseded generation can never advance anything.
            self.counters.ack_stale += 1;
            return None;
        }
        // The same owner and generation do not establish which account
        // and replay boundary the background reader actually verified.
        #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
        let observer_bound = pending.expected.get("paused_observer") == self.paused_observer.as_ref();
        #[cfg(not(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures")))]
        let observer_bound = true;
        let bound = match self.catch_up {
            Some(CatchUpCheckpoint::Reported { input, accepted, digest }) => {
                result.catch_up_expected.as_ref() == Some(&pending.expected)
                    && (pending.input_cursor, pending.accepted_cursor) == (input, accepted)
                    && !pending.clean_close
                    && pending.expected.get("paused_account") == self.paused_account.as_ref()
                    && observer_bound
                    && (self.paused_account.is_none() || self.paused_continuity.is_some_and(|pin|
                        pending.expected.str_field("paused_continuity_digest") == Ok(pin.hex().as_str())))
                    && pending.expected.get("catch_up_state_digest") == Some(&Json::str(digest.hex()))
                    && pending.expected.get("catch_up_anchor")
                        == Some(&self.catch_up_anchor.as_ref().map(Json::str).unwrap_or(Json::Null))
            }
            Some(_) => false,
            None => self.paused_account.is_none() && result.catch_up_expected.is_none()
                && pending.expected.get("catch_up_state_digest").is_none(),
        };
        if !bound {
            self.counters.verify_failed += 1;
            return self.fail_pending("CATCH_UP_CHECKPOINT_BINDING_CHANGED");
        }
        self.pending = None;
        match &result.outcome {
            Err(reason) => {
                self.counters.verify_failed += 1;
                let message = self.rejection(result.generation, &format!("CHECKPOINT_FILE_UNVERIFIED: {reason}"));
                self.last_reject = Some(message.clone());
                self.delivery = Some(DurableDelivery {
                    message: message.clone(),
                    attempts: 1,
                    next_at: now + CHECKPOINT_REPLY_INTERVAL,
                    generation: result.generation,
                });
                Some(message)
            }
            Ok(verified) => {
                let facts = match verified_watermark_facts(verified, &pending.ack) {
                    Ok(facts) => facts,
                    Err(error) => {
                        self.counters.verify_failed += 1;
                        let message = self.rejection(result.generation, &format!("CHECKPOINT_FACTS_INVALID: {error}"));
                        self.last_reject = Some(message.clone());
                        return Some(message);
                    }
                };
                let generation_ok = facts
                    .get("checkpoint_generation")
                    .and_then(Json::as_i64)
                    .is_some_and(|generation| generation == result.generation as i64);
                let cursor_ok = facts.get("input_cursor").and_then(Json::as_i64)
                    == Some(pending.input_cursor as i64);
                if !generation_ok || !cursor_ok {
                    self.counters.verify_failed += 1;
                    let message = self.rejection(result.generation, "CHECKPOINT_VERIFIED_FACTS_MISMATCH");
                    self.last_reject = Some(message.clone());
                    return Some(message);
                }
                // Re-check the cursor against the actual current input head: the file may
                // be valid but an ACK must never move the watermark past sent inputs.
                let head = self.history.lock().map(|history| history.cursor).unwrap_or(0);
                if pending.input_cursor > head {
                    self.counters.ack_ahead += 1;
                    let message = self.rejection(result.generation, "CHECKPOINT_VERIFIED_CURSOR_AHEAD");
                    self.last_reject = Some(message.clone());
                    return Some(message);
                }
                if self.verified_generation > 0 && result.generation <= self.verified_generation {
                    self.counters.ack_stale += 1;
                    return Some(self.rejection(result.generation, "CHECKPOINT_VERIFIED_GENERATION_STALE"));
                }
                let Ok(acknowledged) = self.acknowledge_verified_input(pending.input_cursor) else {
                    self.counters.verify_failed += 1;
                    self.fence("CHECKPOINT_SUFFIX_UNAVAILABLE");
                    return Some(self.rejection(result.generation, "CHECKPOINT_SUFFIX_UNAVAILABLE"));
                };
                if !acknowledged {
                    self.counters.verify_failed += 1;
                    let message = self.rejection(result.generation, "CHECKPOINT_VERIFIED_CURSOR_REJECTED");
                    self.last_reject = Some(message.clone());
                    return Some(message);
                }
                self.verified_generation = result.generation;
                self.verified_input_cursor = pending.input_cursor;
                self.verified_accepted_cursor = pending.accepted_cursor;
                self.verified_facts = Some(facts.clone());
                self.counters.watermark_advanced += 1;
                self.counters.verify_ok += 1;
                self.worker_counters = facts.get("worker_counters").filter(|value| value.as_object().is_some()).cloned();
                if pending.clean_close && self.final_boundary.as_ref().is_some_and(|boundary| {
                    boundary.input_cursor == pending.input_cursor
                        && boundary.accepted_cursor == pending.accepted_cursor
                }) {
                    let boundary = self.final_boundary.as_ref().expect("final boundary checked").message.clone();
                    self.counters.final_checkpoint += 1;
                    self.final_checkpoint = Some(DurableFinalCheckpoint {
                        boundary,
                        verified: facts.clone(),
                        clean_close: true,
                        committed_at_ns: jsonutil::now_ns(),
                    });
                }
                let message = checkpoint_reply_verified(&facts);
                if self.paused_account.is_some() {
                    // A verified file alone does not bind the consumed PAPER
                    // account boundary. Do not arm a success retry before the
                    // owner has persisted and rechecked the combined record.
                    self.delivery = None;
                } else {
                    self.schedule_verified(&message, now);
                }
                Some(message)
            }
        }
    }

    fn schedule_verified(&mut self, message: &Json, now: Instant) {
        self.delivery = Some(DurableDelivery {
            message: message.clone(),
            attempts: 1,
            next_at: now + CHECKPOINT_REPLY_INTERVAL,
            generation: self.verified_generation,
        });
        self.counters.reply_sent += 1;
    }

    /// Bounded maintenance: retransmit the latest reply from one slot, and retry one
    /// timed-out verification from the same single pending slot (never a queue).
    fn tick(&mut self, now: Instant) -> (Vec<Json>, Option<CheckpointVerificationJob>) {
        if self.fence.is_some() { return (Vec::new(), None); }
        let mut jobs = None;
        let mut messages = Vec::new();
        if let Some(pending) = self.pending.as_mut() {
            if now.duration_since(pending.submitted_at)
                >= CHECKPOINT_VERIFY_TIMEOUT + CHECKPOINT_VERIFY_RETRY_INTERVAL * pending.attempts
            {
                if pending.attempts >= CHECKPOINT_VERIFY_MAX_ATTEMPTS {
                    let generation = pending.generation;
                    let message = self.rejection(generation, "CHECKPOINT_VERIFICATION_TIMEOUT");
                    self.last_reject = Some(message.clone());
                    self.counters.verify_timeout += 1;
                    self.pending = None;
                    if self.catch_up.is_some() { self.catch_up = Some(CatchUpCheckpoint::Failed); }
                    // The explicit timeout rejection is delivered immediately from the same
                    // single reply slot; a missed reply is retransmitted, never queued.
                    messages.push(message.clone());
                    self.delivery = Some(DurableDelivery {
                        message,
                        attempts: 1,
                        next_at: now + CHECKPOINT_REPLY_INTERVAL,
                        generation,
                    });
                } else {
                    pending.attempts += 1;
                    pending.submitted_at = now;
                    self.counters.verify_retried += 1;
                    jobs = Some(CheckpointVerificationJob {
                        key: self.key.clone(),
                        owner_session: self.identity.owner_session,
                        path: self.state_file.clone(),
                        expected: pending.expected.clone(),
                    });
                }
            }
        }
        if let Some(delivery) = self.delivery.as_mut() {
            if now >= delivery.next_at {
                if delivery.attempts >= CHECKPOINT_REPLY_MAX_ATTEMPTS {
                    self.counters.reply_exhausted += 1;
                    self.delivery = None;
                } else {
                    delivery.attempts += 1;
                    delivery.next_at = now + CHECKPOINT_REPLY_INTERVAL;
                    self.counters.reply_retried += 1;
                    messages.push(delivery.message.clone());
                }
            }
        }
        (messages, jobs)
    }

    /// Register the Service-sourced FINAL_INPUT_BOUNDARY for a normal managed STOP.
    fn begin_final_boundary(&mut self, message: Json, input_cursor: u64, accepted_cursor: u64) -> bool {
        if self.final_boundary.is_some() || self.final_checkpoint.is_some() {
            return false;
        }
        self.final_boundary = Some(DurableFinalBoundary {
            message: message.clone(),
            input_cursor,
            accepted_cursor,
            acknowledgements: 1,
        });
        self.counters.final_boundary_sent += 1;
        true
    }

    fn note_final_acknowledged(&mut self) {
        if let Some(boundary) = self.final_boundary.as_mut() {
            boundary.acknowledgements = boundary.acknowledgements.saturating_add(1);
        }
        self.counters.final_acked += 1;
    }

    /// Build the Service-side final proof file body (sealed by the caller) once the
    /// checkpoint is verified and the real Worker process exit is known.
    /// Cross-Service clean restore: after a normal STOP that produced a sealed final
    /// proof (final input boundary + real-file verified final checkpoint + flushed
    /// suffix + real process exit), a *different* Service instance may re-verify the
    /// real final checkpoint file and the durable suffix instead of trusting any old
    /// in-memory watermark. Any missing/incomplete evidence returns an error (fail-closed).
    fn cross_service_clean_restore(
        &mut self,
        saved: &Json,
    ) -> Result<Option<(Json, Vec<Arc<[u8]>>)>> {
        if saved.get("clean_close").and_then(Json::as_bool) != Some(true) {
            return Ok(None);
        }
        let saved_scope = saved.str_field("scope")?;
        let saved_manifest = saved
            .get("manifest_digest")
            .and_then(Json::as_str)
            .unwrap_or(self.identity.manifest.as_str());
        if saved_scope != self.identity.scope.as_str() || saved_manifest != self.identity.manifest.as_str() {
            return Ok(None);
        }
        let Some(proof) = load_final_stop_proof(&self.trusted_root)? else { return Ok(None); };
        let states = proof.get("states").cloned().unwrap_or(Json::Null);
        let all_states = ["stop_effective", "durable_stop_ack", "worker_final_completion", "process_exit"]
            .iter()
            .all(|key| states.get(key).and_then(Json::as_bool) == Some(true));
        if !all_states {
            return Err(EconError::InvalidInput(
                "final-stop proof does not carry all four completion states".into(),
            ));
        }
        if proof.str_field("scope")? != self.identity.scope.as_str()
            || proof.str_field("manifest_digest")? != self.identity.manifest.as_str()
        {
            return Ok(None);
        }
        let boundary_cursor = proof.uint_field::<u64>("input_cursor")?;
        if saved.uint_field::<u64>("input_cursor")? != boundary_cursor {
            return Ok(None);
        }
        // The Worker's claimed resume facts must exactly match the sealed final proof;
        // otherwise a different installation could be smuggled into a clean restore.
        let saved_epoch = saved.uint_field::<u64>("service_epoch")?;
        if proof.uint_field::<u64>("service_epoch")? != saved_epoch {
            return Ok(None);
        }
        for (saved_key, proof_key) in [
            ("owner_session", "owner_session"),
            ("auth_generation", "auth_generation"),
            ("accepted_cursor", "accepted_cursor"),
            ("pending_digest", "pending_digest"),
            ("receipt_digest", "receipt_digest"),
        ] {
            let saved_value = saved.get(saved_key).cloned().unwrap_or(Json::Null);
            let proof_value = proof.get(proof_key).cloned().unwrap_or(Json::Null);
            if saved_value != proof_value {
                return Ok(None);
            }
        }
        // Re-read the real final checkpoint file under the proof's own (old Service)
        // identity instead of trusting the proof text or an old memory watermark.
        let expected = Json::object().set("clean_close", Json::Bool(true))
            .set("file_name", proof.get("checkpoint_file_name").cloned().unwrap_or(Json::Null))
            .set("file_size", proof.get("checkpoint_file_size").cloned().unwrap_or(Json::Null))
            .set("file_digest", proof.get("checkpoint_file_digest").cloned().unwrap_or(Json::Null))
            .set("payload_seal", proof.get("checkpoint_payload_seal").cloned().unwrap_or(Json::Null))
            .set("scope", proof.get("scope").cloned().unwrap_or(Json::Null))
            .set("strategy", proof.get("strategy").cloned().unwrap_or(Json::Null))
            .set("manifest_digest", proof.get("manifest_digest").cloned().unwrap_or(Json::Null))
            .set("program_digest", proof.get("program_digest").cloned().unwrap_or(Json::Null))
            .set("service_epoch", proof.get("service_epoch").cloned().unwrap_or(Json::Null))
            .set("owner_session", proof.get("owner_session").cloned().unwrap_or(Json::Null))
            .set("auth_generation", proof.get("auth_generation").cloned().unwrap_or(Json::Null))
            .set("checkpoint_generation", proof.get("checkpoint_generation").cloned().unwrap_or(Json::Null))
            .set("input_cursor", proof.get("checkpoint_input_cursor").cloned().unwrap_or(Json::Null))
            .set("accepted_cursor", proof.get("checkpoint_accepted_cursor").cloned().unwrap_or(Json::Null))
            .set("pending_digest", proof.get("pending_digest").cloned().unwrap_or(Json::Null))
            .set("receipt_digest", proof.get("receipt_digest").cloned().unwrap_or(Json::Null));
        let verified = crate::worker_checkpoint::verify_committed_file(&self.state_file, &expected).map_err(|error| {
            EconError::InvalidInput(format!("cross-Service final checkpoint is not re-readable: {error}"))
        })?;
        // The persisted suffix must be fully flushed to the boundary: frames that were
        // only sent to a dead Worker can never be replayed on another Service instance.
        let recovery = {
            let mut suffix = self
                .suffix
                .lock()
                .map_err(|_| EconError::Conflict { what: "input suffix owner poisoned" })?;
            suffix.recover_after(boundary_cursor)?
        };
        if recovery.last_appended > recovery.durable_end {
            return Err(EconError::InvalidInput(
                "cross-Service clean restore refused: final input suffix was not fully durable".into(),
            ));
        }
        if let Some(confirmations) = verified.get("adoption_confirmations").and_then(Json::as_array) {
            let mut history = self.history.lock().map_err(|_| crate::worker_adoption::conflict())?;
            for confirmation in confirmations {
                let fact = verified.get("model_adoptions").and_then(Json::as_array).into_iter().flatten()
                    .find(|fact| fact.get("adoption_id") == confirmation.get("adoption_id"))
                    .ok_or_else(crate::worker_adoption::conflict)?;
                if !history.record_model_confirmation(std::slice::from_ref(fact), confirmation.uint_field("confirmed_input_cursor")?) {
                    return Err(crate::worker_adoption::conflict());
                }
            }
        }
        self.paused_continuity = verified.str_field("paused_continuity_digest").ok()
            .and_then(|pin| Digest::parse_hex(pin).ok()).filter(|pin| *pin != Digest::ZERO);
        self.clean_restore_facts = Some(Json::object()
            .set("input_cursor", proof.get("input_cursor").cloned().unwrap_or(Json::Null))
            .set("accepted_cursor", proof.get("accepted_cursor").cloned().unwrap_or(Json::Null))
            .set("pending_digest", proof.get("pending_digest").cloned().unwrap_or(Json::Null))
            .set("receipt_digest", proof.get("receipt_digest").cloned().unwrap_or(Json::Null))
            .set("state_digest", verified.get("state_digest").cloned().unwrap_or(Json::Null))
            .set("model_adoptions_digest", Json::str(Digest::of_json(verified.get("model_adoptions").unwrap_or(&Json::Null)).hex()))
            .set("adoption_confirmations_digest", Json::str(Digest::of_json(verified.get("adoption_confirmations").unwrap_or(&Json::Null)).hex())));
        self.counters.clean_restore += 1;
        Ok(Some((proof, recovery.frames)))
    }

    fn final_proof_document(&self, process: &Json) -> Option<Json> {
        let checkpoint = self.final_checkpoint.as_ref()?;
        let boundary = &checkpoint.boundary;
        let verified = &checkpoint.verified;
        Some(Json::object()
            .set("schema", Json::str("myrmeon-worker-final-stop-proof/1"))
            .set("scope", Json::str(self.identity.scope.clone()))
            .set("strategy", Json::str(self.identity.strategy.clone()))
            .set("manifest_digest", Json::str(self.identity.manifest.clone()))
            .set("program_digest", self.identity.program.clone().map(Json::str).unwrap_or(Json::Null))
            .set("service_epoch", Json::int(self.identity.service_epoch as i64))
            .set("owner_session", Json::int(self.identity.owner_session as i64))
            .set("auth_generation", Json::int(self.identity.auth_generation as i64))
            .set("input_cursor", boundary.get("input_cursor").cloned().unwrap_or(Json::Null))
            .set("accepted_cursor", boundary.get("accepted_cursor").cloned().unwrap_or(Json::Null))
            .set("checkpoint_generation", verified.get("checkpoint_generation").cloned().unwrap_or(Json::Null))
            .set("checkpoint_input_cursor", verified.get("input_cursor").cloned().unwrap_or(Json::Null))
            .set("checkpoint_accepted_cursor", verified.get("accepted_cursor").cloned().unwrap_or(Json::Null))
            .set("checkpoint_payload_seal", verified.get("payload_seal").cloned().unwrap_or(Json::Null))
            .set("checkpoint_file_digest", verified.get("file_digest").cloned().unwrap_or(Json::Null))
            .set("checkpoint_file_size", verified.get("file_size").cloned().unwrap_or(Json::Null))
            .set("checkpoint_file_name", verified.get("file_name").cloned().unwrap_or(Json::Null))
            .set("pending_digest", verified.get("pending_digest").cloned().unwrap_or(Json::Null))
            .set("receipt_digest", verified.get("receipt_digest").cloned().unwrap_or(Json::Null))
            .set("clean_close", Json::Bool(checkpoint.clean_close))
            .set("final_input_boundary", boundary.clone())
            .set("states", Json::object()
                .set("stop_effective", Json::Bool(true))
                .set("durable_stop_ack", Json::Bool(process.get("durable_stop_ack").and_then(Json::as_bool).unwrap_or(false)))
                .set("worker_final_completion", Json::Bool(true))
                .set("process_exit", Json::Bool(process.get("process_exit").and_then(Json::as_bool).unwrap_or(false))))
            .set("process", process.clone())
            .set("committed_ns", Json::int(checkpoint.committed_at_ns))
            .set("completed_ns", Json::int(jsonutil::now_ns()))
            .set("verified_by", Json::str("SERVICE_TRUSTED_ROOT_REAL_FILE_READBACK")))
    }

    fn status_json(&self) -> Json {
        let pending = self.pending.as_ref().map(|pending| Json::object()
            .set("checkpoint_generation", Json::int(pending.generation.min(i64::MAX as u64) as i64))
            .set("input_cursor", Json::int(pending.input_cursor.min(i64::MAX as u64) as i64))
            .set("clean_close", Json::Bool(pending.clean_close))
            .set("attempts", Json::int(pending.attempts as i64))
            .set("age_ns", Json::int(pending.submitted_at.elapsed().as_nanos().min(i64::MAX as u128) as i64)))
            .unwrap_or(Json::Null);
        let delivery = self.delivery.as_ref().map(|delivery| Json::object()
            .set("type", Json::str(delivery.message.get("type").and_then(Json::as_str).unwrap_or("")))
            .set("checkpoint_generation", Json::int(delivery.generation.min(i64::MAX as u64) as i64))
            .set("attempts", Json::int(delivery.attempts as i64)))
            .unwrap_or(Json::Null);
        let suffix = self.suffix.lock().map(|suffix| suffix.status_json()).unwrap_or(Json::object());
        let counters = &self.counters;
        Json::object()
            .set("scope", Json::str(self.identity.scope.clone()))
            .set("strategy", Json::str(self.identity.strategy.clone()))
            .set("manifest_digest", Json::str(self.identity.manifest.clone()))
            .set("program_digest", self.identity.program.clone().map(Json::str).unwrap_or(Json::Null))
            .set("service_epoch", Json::int(self.identity.service_epoch as i64))
            .set("owner_session", Json::int(self.identity.owner_session as i64))
            .set("auth_generation", Json::int(self.identity.auth_generation as i64))
            .set("trusted_root", Json::str(self.trusted_root.to_string_lossy().to_string()))
            .set("state_file", Json::str(self.state_file.to_string_lossy().to_string()))
            .set("verified", Json::object()
                .set("generation", Json::int(self.verified_generation.min(i64::MAX as u64) as i64))
                .set("input_cursor", Json::int(self.verified_input_cursor.min(i64::MAX as u64) as i64))
                .set("accepted_cursor", Json::int(self.verified_accepted_cursor.min(i64::MAX as u64) as i64))
                .set("file_digest", self.verified_facts.as_ref()
                    .and_then(|facts| facts.get("file_digest").cloned()).unwrap_or(Json::Null)))
            .set("pending_verification", pending)
            .set("delivery", delivery)
            .set("worker_counters", self.worker_counters.clone().unwrap_or(Json::Null))
            .set("service_counters", Json::object()
                .set("ack_received", Json::int(counters.ack_received as i64))
                .set("ack_duplicate", Json::int(counters.ack_duplicate as i64))
                .set("ack_stale", Json::int(counters.ack_stale as i64))
                .set("ack_ahead", Json::int(counters.ack_ahead as i64))
                .set("ack_accepted_cursor_ahead", Json::int(counters.ack_accepted_cursor_ahead as i64))
                .set("ack_old_owner", Json::int(counters.ack_old_owner as i64))
                .set("ack_identity_mismatch", Json::int(counters.ack_identity_mismatch as i64))
                .set("ack_conflict", Json::int(counters.ack_conflict as i64))
                .set("verify_queued", Json::int(counters.verify_queued as i64))
                .set("verify_retried", Json::int(counters.verify_retried as i64))
                .set("verify_timeout", Json::int(counters.verify_timeout as i64))
                .set("verify_ok", Json::int(counters.verify_ok as i64))
                .set("verify_failed", Json::int(counters.verify_failed as i64))
                .set("watermark_advanced", Json::int(counters.watermark_advanced as i64))
                .set("reply_sent", Json::int(counters.reply_sent as i64))
                .set("reply_retried", Json::int(counters.reply_retried as i64))
                .set("reply_exhausted", Json::int(counters.reply_exhausted as i64))
                .set("final_boundary_sent", Json::int(counters.final_boundary_sent as i64))
                .set("final_acked", Json::int(counters.final_acked as i64))
                .set("final_checkpoint", Json::int(counters.final_checkpoint as i64))
                .set("clean_restore", Json::int(counters.clean_restore as i64)))
            .set("suffix", suffix)
            .set("fence", self.fence.map(Json::str).unwrap_or(Json::Null))
            .set("last_reject", self.last_reject.clone().unwrap_or(Json::Null))
            .set("final_boundary", self.final_boundary.as_ref().map(|boundary| boundary.message.clone()).unwrap_or(Json::Null))
            .set("final_checkpoint", self.final_checkpoint.as_ref().map(|checkpoint| Json::object()
                .set("input_cursor", checkpoint.verified.get("input_cursor").cloned().unwrap_or(Json::Null))
                .set("accepted_cursor", checkpoint.verified.get("accepted_cursor").cloned().unwrap_or(Json::Null))
                .set("checkpoint_generation", checkpoint.verified.get("checkpoint_generation").cloned().unwrap_or(Json::Null))
                .set("clean_close", Json::Bool(checkpoint.clean_close))).unwrap_or(Json::Null))
    }
}

/// Per-session outbox. Control frames (STOP/acks/receipts/reports/errors) are prioritized
/// over market frames so Core/STOP/management never wait behind a slow market consumer.
#[derive(Default)]
struct Outbox {
    control: VecDeque<QueuedFrame>,
    market: VecDeque<QueuedFrame>,
    // Count through the replay barrier. Later ordered frames retain the normal
    // queue and byte limits without filling the Worker's queue ahead of its ACK.
    market_until_checkpoint: Option<usize>,
    closed: bool,
    aborted: bool,
    close_reason: &'static str,
}

#[derive(Default)]
struct WriterMetrics {
    control_enqueued_total: AtomicU64,
    market_enqueued_total: AtomicU64,
    control_written: AtomicU64,
    market_written: AtomicU64,
    write_errors: AtomicU64,
    market_bytes_queued: AtomicU64,
    control_bytes_queued: AtomicU64,
    peak_market_events: AtomicU64,
    peak_market_bytes: AtomicU64,
    max_market_age_ns: AtomicU64,
    discarded_market_on_close: AtomicU64,
    discarded_control_on_close: AtomicU64,
    #[cfg(windows)]
    overlapped_pending_total: AtomicU64,
    #[cfg(windows)]
    overlapped_pending_now: std::sync::atomic::AtomicBool,
}

struct SharedOutbox {
    restart_input: std::sync::OnceLock<capital::restart::Input>,
    outbox: Mutex<Outbox>,
    cv: Condvar,
    metrics: WriterMetrics,
    worker_history: Mutex<Option<(u64, Arc<Mutex<WorkerInputHistory>>)>>,
    /// R9 02b: persisted ordered input suffix owner of the currently installed managed
    /// durable Worker session. Frames are appended on the per-session writer thread.
    durable_suffix: Mutex<Option<(u64, Arc<Mutex<InputSuffixStore>>)>>,
    finished: Mutex<bool>,
    finished_cv: Condvar,
    #[cfg(windows)]
    cancel: Option<winsock_send::CancelSignal>,
}

const WORKER_MARKET_QUEUE_FRAMES: usize = 4096;
const WORKER_MARKET_QUEUE_BYTES: u64 = 4 * myrmeon_platform::ipc::MAX_FRAME_BYTES as u64;

/// One session's independent writer, with a bounded market FIFO.
///
/// `send_market`/`send_control` only enqueue encoded frames; no socket write ever runs on
/// the shared service event loop, so the Reader never waits for a Worker, Worker A never
/// blocks Worker B, and Core/STOP/reports never wait on market delivery. In an active
/// session market frames retain FIFO order. An exhausted budget, STOP, transport
/// failure or shutdown deadline retires that session and accounts for its queue.
struct SessionWriter {
    shared: Arc<SharedOutbox>,
    /// Kept independently of the writer thread so close can interrupt a blocked write and
    /// the accept thread's read clone without waiting on either thread.
    socket: Option<Arc<TcpStream>>,
    transport_closed: bool,
    handle: Option<thread::JoinHandle<()>>,
    ordered_worker_inputs: bool,
    final_input_sent: std::sync::atomic::AtomicBool,
}

fn raise_peak(metric: &AtomicU64, observed: u64) {
    let mut current = metric.load(Ordering::Relaxed);
    while observed > current {
        match metric.compare_exchange_weak(
            current,
            observed,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => break,
            Err(actual) => current = actual,
        }
    }
}

fn encode_frame(value: &Json) -> Vec<u8> {
    value.canonical_bytes()
}

#[cfg(not(windows))]
fn write_encoded_frame(stream: &mut impl Write, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    if bytes.len() > myrmeon_platform::ipc::MAX_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    let header = (bytes.len() as u32).to_be_bytes();
    stream.write_all(&header)?;
    stream.write_all(bytes)?;
    stream.flush()
}

fn discard_session_outbox(shared: &SharedOutbox) {
    let retired = if let Ok(mut outbox) = shared.outbox.lock() {
        outbox.closed = true;
        shared.metrics.discarded_control_on_close.fetch_add(outbox.control.len() as u64, Ordering::Relaxed);
        shared.metrics.discarded_market_on_close.fetch_add(outbox.market.len() as u64, Ordering::Relaxed);
        shared.metrics.control_bytes_queued.store(0, Ordering::Relaxed);
        shared.metrics.market_bytes_queued.store(0, Ordering::Relaxed);
        Some((std::mem::take(&mut outbox.control), std::mem::take(&mut outbox.market)))
    } else { None };
    shared.cv.notify_all();
    // A retired session must stop appending to the durable input suffix immediately; the
    // supervisor keeps the persisted bytes for recovery/eviction decisions.
    if let Ok(mut slot) = shared.durable_suffix.lock() {
        *slot = None;
    }
    // Releasing a large retired backlog must neither hold the queue lock nor run on
    // the Service event loop. Completion performs this on the writer thread.
    drop(retired);
}

fn abort_session_outbox(shared: &SharedOutbox, reason: &'static str) {
    if let Ok(mut outbox) = shared.outbox.lock() {
        outbox.closed = true;
        if !outbox.aborted {
            outbox.close_reason = reason;
        }
        outbox.aborted = true;
    }
    #[cfg(windows)]
    if let Some(cancel) = &shared.cancel { cancel.request(); }
    shared.cv.notify_all();
}

fn shutdown_session_socket(socket: &TcpStream) -> bool {
    match socket.shutdown(std::net::Shutdown::Both) {
        Ok(()) => true,
        // A concurrent writer/reader may already have closed it. Windows reports this
        // for a repeated shutdown; it is still a closed transport, not an exit witness.
        Err(error) => error.kind() == std::io::ErrorKind::NotConnected,
    }
}

fn wait_session_writer(shared: &SharedOutbox, timeout: Duration) -> bool {
    let Ok(finished) = shared.finished.lock() else { return false; };
    let Ok((finished, _)) = shared.finished_cv.wait_timeout_while(finished, timeout, |done| !*done) else {
        return false;
    };
    *finished
}

/// All exits, including write failures and a superseded managed session, close every
/// socket clone and publish completion. A detached reader can no longer keep the peer
/// connected after this writer has returned.
struct SessionWriterCompletion {
    socket: Arc<TcpStream>,
    shared: Arc<SharedOutbox>,
    audit: Option<WriterRetirementAudit>,
}

impl Drop for SessionWriterCompletion {
    fn drop(&mut self) {
        shutdown_session_socket(&self.socket);
        discard_session_outbox(&self.shared);
        if let Some(audit) = &self.audit {
            audit.record(&self.shared);
        }
        if let Ok(mut finished) = self.shared.finished.lock() {
            *finished = true;
        }
        self.shared.finished_cv.notify_all();
    }
}

fn session_writer_loop(stream: Arc<TcpStream>, shared: Arc<SharedOutbox>, audit: Option<WriterRetirementAudit>) {
    let _completion = SessionWriterCompletion { socket: stream.clone(), shared: shared.clone(), audit };
    // Blocking writes are deliberate: this thread exists so a slow Worker can never block the
    // service loop, and a short write timeout would silently discard a valid backlog. A
    // genuinely gone peer surfaces as a socket error and only then closes its own queue.
    let _ = stream.set_write_timeout(None);
    #[cfg(windows)]
    let mut sender = match shared.cancel.as_ref() {
        Some(cancel) => match winsock_send::Sender::new(&stream, cancel, &shared.metrics.overlapped_pending_total, &shared.metrics.overlapped_pending_now) {
            Ok(sender) => sender,
            Err(err) => {
                eprintln!("session writer completion event: {err}");
                shared.metrics.write_errors.fetch_add(1, Ordering::Relaxed);
                abort_session_outbox(&shared, "WRITER_CANCEL_INIT_FAILED");
                return;
            }
        },
        None => {
            shared.metrics.write_errors.fetch_add(1, Ordering::Relaxed);
            abort_session_outbox(&shared, "WRITER_CANCEL_INIT_FAILED");
            return;
        }
    };
    loop {
        let next = {
            let mut outbox = match shared.outbox.lock() {
                Ok(guard) => guard,
                Err(_) => return,
            };
            if outbox.aborted || (outbox.closed && outbox.control.is_empty() && outbox.market.is_empty()) {
                return;
            }
            // Control first: STOP/ack/report frames overtake the market backlog.
            if let Some(frame) = outbox.control.pop_front() {
                shared.metrics.control_bytes_queued.fetch_sub(
                    frame.bytes.len().min(u64::MAX as usize) as u64,
                    Ordering::Relaxed,
                );
                Some((frame, false))
            } else if outbox.market_until_checkpoint == Some(0) && outbox.closed {
                return;
            } else if let Some(frame) = (outbox.market_until_checkpoint != Some(0))
                .then(|| outbox.market.pop_front()).flatten() {
                if let Some(remaining) = &mut outbox.market_until_checkpoint { *remaining -= 1; }
                shared.metrics.market_bytes_queued.fetch_sub(
                    frame.bytes.len().min(u64::MAX as usize) as u64,
                    Ordering::Relaxed,
                );
                Some((frame, true))
            } else {
                let (guard, _) = match shared
                    .cv
                    .wait_timeout(outbox, Duration::from_millis(50))
                {
                    Ok(value) => value,
                    Err(_) => return,
                };
                if guard.aborted || (guard.closed && guard.control.is_empty() && guard.market.is_empty()) {
                    return;
                }
                continue;
            }
        };
        let Some((frame, market)) = next else {
            continue;
        };
        let waited_ns = frame
            .enqueued
            .elapsed()
            .as_nanos()
            .min(u64::MAX as u128) as u64;
        if market {
            raise_peak(&shared.metrics.max_market_age_ns, waited_ns);
        }
        let mut assigned_input = frame.assigned_input;
        let recorded = if frame.worker_input {
            let history = shared.worker_history.lock().unwrap().clone();
            match history {
                Some((session, history)) => {
                    let (recorded, cursor) = {
                        let mut history = history.lock().unwrap();
                        let recorded = history.record(session, &frame.bytes);
                        (recorded, history.cursor)
                    };
                    match recorded {
                        Some(recorded) => {
                            assigned_input = Some((session, cursor));
                            Some(recorded)
                        },
                        None => {
                            if market { shared.metrics.discarded_market_on_close.fetch_add(1, Ordering::Relaxed); }
                            else { shared.metrics.discarded_control_on_close.fetch_add(1, Ordering::Relaxed); }
                            abort_session_outbox(&shared, "SUPERSEDED_WORKER_SESSION");
                            return;
                        }
                    }
                },
                None => None,
            }
        } else { None };
        let bytes = recorded.as_deref().unwrap_or(&frame.bytes);
        let mut synced = false;
        if let Some((owner, cursor)) = assigned_input {
            if shared.restart_input.get().is_some_and(|input| !input.advance(owner, cursor)) {
                abort_session_outbox(&shared, "CAPITAL_INPUT_HEAD_UNAVAILABLE");
                return;
            }
            let suffix = shared.durable_suffix.lock().unwrap().clone();
            if let Some((_, suffix)) = suffix.filter(|(session, _)| *session == owner) {
                let mut store = suffix.lock().unwrap();
                if store.writer_owner != owner {
                    return;
                }
                if !store.append(cursor, bytes)
                    || ((frame.sync_before_send || store.pending_bytes_now() >= SUFFIX_FLUSH_PENDING_BYTES)
                        && store.flush().is_err()) {
                    store.fence("SUFFIX_FLUSH_OR_BUDGET_FAILED");
                    drop(store);
                    abort_session_outbox(&shared, if frame.sync_before_send {
                        "WORKER_INPUT_SUFFIX_UNAVAILABLE"
                    } else {
                        "WORKER_INPUT_SUFFIX_BUDGET_EXHAUSTED"
                    });
                    return;
                }
                synced = store.flushed_cursor == cursor && store.fence_reason().is_none();
            }
        }
        if frame.sync_before_send && !synced {
            abort_session_outbox(&shared, "WORKER_INPUT_SUFFIX_UNAVAILABLE");
            return;
        }
        #[cfg(test)]
        if paper_recovery_cuts::interrupt_receipt(assigned_input, bytes) { return; }
        #[cfg(windows)]
        let result = sender.write_frame(bytes);
        #[cfg(not(windows))]
        let result = write_encoded_frame(&mut &*stream, bytes);
        if result.is_err() {
            shared.metrics.write_errors.fetch_add(1, Ordering::Relaxed);
            // The popped in-flight frame did not complete. Count it once, in
            // addition to the queued backlog discarded by Completion. It may
            // have written a prefix; this is not a claim of zero wire bytes.
            if market { shared.metrics.discarded_market_on_close.fetch_add(1, Ordering::Relaxed); }
            else { shared.metrics.discarded_control_on_close.fetch_add(1, Ordering::Relaxed); }
            abort_session_outbox(&shared, "FRAME_WRITE_FAILED");
            // Completion closes the stream and accounts for this retired session's queue.
            return;
        }
        if market {
            shared.metrics.market_written.fetch_add(1, Ordering::Relaxed);
        } else {
            shared.metrics.control_written.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl SessionWriter {
    fn spawn(stream: TcpStream, audit: Option<WriterRetirementAudit>) -> SessionWriter {
        let shared = Arc::new(SharedOutbox {
            restart_input: Default::default(),
            outbox: Mutex::new(Outbox::default()),
            cv: Condvar::new(),
            metrics: WriterMetrics::default(),
            worker_history: Mutex::new(None),
            durable_suffix: Mutex::new(None),
            finished: Mutex::new(false),
            finished_cv: Condvar::new(),
            #[cfg(windows)]
            cancel: match winsock_send::CancelSignal::new() {
                Ok(signal) => Some(signal),
                Err(err) => { eprintln!("session writer cancel event: {err}"); None }
            },
        });
        let thread_shared = shared.clone();
        let socket = Arc::new(stream);
        let thread_socket = socket.clone();
        let handle = thread::spawn(move || session_writer_loop(thread_socket, thread_shared, audit));
        SessionWriter {
            shared,
            socket: Some(socket),
            transport_closed: false,
            handle: Some(handle),
            ordered_worker_inputs: false,
            final_input_sent: Default::default(),
        }
    }

    fn enqueue(&self, bytes: Vec<u8>, market: bool, worker_input: bool) -> bool {
        // An owned Paper Worker retains one ordered input stream, including inputs
        // accepted while its socket is down. Receipts share this FIFO. STOP and
        // unrelated control messages retain their separate priority queue.
        self.enqueue_inner(bytes, market, worker_input, None, None)
    }

    fn enqueue_inner(&self, bytes: Vec<u8>, market: bool, worker_input: bool,
        confirmations: Option<&[Json]>, refusal_payload: Option<Digest>) -> bool {
        let sync_before_send = refusal_payload.is_some();
        let sequenced = self.ordered_worker_inputs && worker_input;
        if sync_before_send && !sequenced { return false; }
        if sequenced && self.final_input_sent.load(Ordering::Relaxed) {
            // The scoped send fence already rejected new proposals. Any pending
            // proposal without an admitted receipt remains in the final private image.
            return !sync_before_send;
        }
        let mut assigned_input = None;
        let bytes = if sequenced {
            let history = self.shared.worker_history.lock().unwrap().clone();
            let Some((session, history)) = history else { return false; };
            if sync_before_send && !self.shared.durable_suffix.lock().unwrap().as_ref()
                .is_some_and(|(owner, _)| *owner == session) {
                return false;
            }
            let (recorded, exhausted) = {
                let mut history = history.lock().unwrap();
                if refusal_payload.is_some() && !history.require_durable { return false; }
                let recorded = history.record(session, &bytes);
                let cursor = history.cursor;
                if let (Some(payload), Some(frame)) = (refusal_payload, recorded.as_ref()) {
                    history.pending_refusals.insert(cursor, (payload, Digest::of(frame)));
                }
                if recorded.is_some() && confirmations.is_some_and(|facts| !history.record_model_confirmation(facts, cursor)) {
                    history.exhausted = true;
                    return false;
                }
                assigned_input = Some((session, cursor));
                (recorded, history.exhausted)
            };
            let Some(bytes) = recorded else {
                if exhausted {
                    abort_session_outbox(&self.shared, "WORKER_RECOVERY_INPUT_BUDGET_EXHAUSTED");
                    if let Some(socket) = &self.socket { shutdown_session_socket(socket); }
                }
                return false;
            };
            bytes
        } else {
            bytes.into()
        };
        self.queue_frame(QueuedFrame {
            bytes, enqueued: Instant::now(), worker_input: worker_input && !sequenced,
            assigned_input, sync_before_send,
        }, market || sequenced, false)
    }

    fn release_catch_up(&self) {
        if let Ok(mut outbox) = self.shared.outbox.lock() {
            outbox.market_until_checkpoint = None;
            self.shared.cv.notify_one();
        }
    }

    fn enqueue_encoded(&self, bytes: Arc<[u8]>, market: bool, worker_input: bool,
        assigned_input: Option<(u64, u64)>, hold_after: bool) -> bool {
        // An inherited frame has its original cursor but no queue metadata.
        // Recover the delivery rule only for a replay that must append bytes.
        let mut sync_before_send = false;
        if let Some((_, cursor)) = assigned_input {
            let Some(value) = std::str::from_utf8(&bytes).ok().and_then(|s| Json::parse(s).ok())
                else { return false; };
            if value.uint_field::<u64>("worker_input_cursor") != Ok(cursor) { return false; }
            if value.str_field("type") == Ok(protocol::DECISION_RECEIPT) {
                let Ok(receipt) = protocol::receipt_from(&value) else { return false; };
                sync_before_send = matches!(receipt.disposition, Disposition::Rejected { code }
                    if code == lifecycle::resume::UNSENT_COMMIT_PENDING);
            }
        }
        self.queue_frame(QueuedFrame {
            bytes, enqueued: Instant::now(), worker_input, assigned_input, sync_before_send,
        }, market, hold_after)
    }

    fn queue_frame(&self, frame: QueuedFrame, market: bool, hold_after: bool) -> bool {
        let mut outbox = match self.shared.outbox.lock() {
            Ok(guard) => guard,
            Err(_) => return false,
        };
        if outbox.closed {
            return false;
        }
        let metrics = &self.shared.metrics;
        let len = frame.bytes.len() as u64;
        if market && (outbox.market.len() >= WORKER_MARKET_QUEUE_FRAMES
            || metrics.market_bytes_queued.load(Ordering::Relaxed).saturating_add(len) > WORKER_MARKET_QUEUE_BYTES)
        {
            // A managed frame has already entered the ordered history. Retire only the
            // affected connection so no shorter delivered suffix can look continuous.
            drop(outbox);
            abort_session_outbox(&self.shared, "WORKER_MARKET_QUEUE_CAPACITY");
            if let Some(socket) = &self.socket { shutdown_session_socket(socket); }
            return false;
        }
        if market {
            metrics.market_enqueued_total.fetch_add(1, Ordering::Relaxed);
            outbox.market.push_back(frame);
            if hold_after { outbox.market_until_checkpoint = Some(outbox.market.len()); }
            let queued = outbox.market.len() as u64;
            let queued_bytes = metrics
                .market_bytes_queued
                .fetch_add(len, Ordering::Relaxed)
                + len;
            raise_peak(&metrics.peak_market_events, queued);
            raise_peak(&metrics.peak_market_bytes, queued_bytes);
        } else {
            metrics
                .control_enqueued_total
                .fetch_add(1, Ordering::Relaxed);
            outbox.control.push_back(frame);
            metrics
                .control_bytes_queued
                .fetch_add(len, Ordering::Relaxed);
        }
        drop(outbox);
        self.shared.cv.notify_one();
        true
    }

    /// Priority (control) frame: STOP_ACK / CONTROL_RESULT / receipts / STATUS_REPORT.
    fn send_control(&self, value: &Json) -> bool {
        let kind = value.get("type").and_then(Json::as_str);
        if kind == Some("FINAL_INPUT_BOUNDARY") {
            self.final_input_sent.store(true, Ordering::Relaxed);
            return self.enqueue(encode_frame(value), true, false);
        }
        let adoption = kind == Some("WORKER_CHECKPOINT_VERIFIED") && value.get("model_adoptions").is_some();
        if adoption {
            let Some(facts) = value.get("model_adoptions").and_then(Json::as_array) else { return false; };
            self.enqueue_inner(encode_frame(value), false, true, Some(facts), None)
        } else { self.enqueue(encode_frame(value), false, kind == Some(protocol::DECISION_RECEIPT)) }
    }

    fn send_pending_refusal(&self, message: &Json, payload: Digest) -> bool {
        self.enqueue_inner(encode_frame(message), false, true, None, Some(payload))
    }

    /// Market frame: MARKET_CUT / MARKET_EVENT. Backlog overflow retires the session.
    fn send_market(&self, value: &Json) -> bool {
        self.enqueue(encode_frame(value), true, true)
    }

    /// Abort a stopped/failed session. Unlike graceful shutdown this does not send its
    /// remaining market backlog. Managed replay history is separately retained before
    /// enqueue; ordinary slow, healthy sessions never enter this path. Joining happens
    /// independently so the Service event loop never waits for a peer to read.
    fn close(&mut self) -> bool {
        self.close_with_reason("SESSION_ABORT")
    }

    fn close_with_reason(&mut self, reason: &'static str) -> bool {
        abort_session_outbox(&self.shared, reason);
        if let Some(socket) = self.socket.take() {
            self.transport_closed = shutdown_session_socket(&socket);
        }
        if let Some(handle) = self.handle.take() {
            thread::spawn(move || { let _ = handle.join(); });
        }
        self.transport_closed
    }

    /// Stop accepting frames, permit a bounded drain, then close the transport. Used only
    /// for Service shutdown; the returned reaper may be joined after the event loop has
    /// ended. It cancels blocked socket writes at the deadline instead of detaching them.
    fn drain_and_close(&mut self, timeout: Duration) -> Option<thread::JoinHandle<()>> {
        let handle = self.handle.take()?;
        if let Ok(mut outbox) = self.shared.outbox.lock() {
            outbox.closed = true;
            if !outbox.aborted {
                outbox.close_reason = "GRACEFUL_SERVICE_SHUTDOWN";
            }
        }
        self.shared.cv.notify_all();
        let shared = self.shared.clone();
        let socket = self.socket.take().expect("active writer owns its cancellation handle");
        Some(thread::spawn(move || {
            if !wait_session_writer(&shared, timeout) {
                abort_session_outbox(&shared, "SHUTDOWN_DRAIN_TIMEOUT");
                shutdown_session_socket(&socket);
            }
            let _ = handle.join();
        }))
    }

    /// Exact observable backlog: queued events/bytes, oldest queued age, lifetime peaks,
    /// saturation flag and (diagnotic, never silent) counters.
    fn backlog(&self) -> Json {
        let outbox = match self.shared.outbox.lock() {
            Ok(guard) => guard,
            Err(_) => {
                return Json::object().set("available", Json::Bool(false));
            }
        };
        let now = Instant::now();
        let age_ns = |frame: &QueuedFrame| {
            now.saturating_duration_since(frame.enqueued)
                .as_nanos()
                .min(i64::MAX as u128) as i64
        };
        let oldest_market_age = outbox.market.front().map(age_ns).unwrap_or(0);
        let oldest_control_age = outbox.control.front().map(age_ns).unwrap_or(0);
        let metrics = &self.shared.metrics;
        // Queue mutations and their byte accounting share this same lock.
        let market_bytes = metrics.market_bytes_queued.load(Ordering::Relaxed);
        let control_bytes = metrics.control_bytes_queued.load(Ordering::Relaxed);
        Json::object()
            .set("available", Json::Bool(true))
            .set("closed", Json::Bool(outbox.closed))
            .set("aborted", Json::Bool(outbox.aborted))
            .set("close_reason", Json::str(outbox.close_reason))
            .set("writer_exited", Json::Bool(self.shared.finished.lock().map(|done| *done).unwrap_or(false)))
            .set("discarded_market_on_close", Json::int(metrics.discarded_market_on_close.load(Ordering::Relaxed).min(i64::MAX as u64) as i64))
            .set("discarded_control_on_close", Json::int(metrics.discarded_control_on_close.load(Ordering::Relaxed).min(i64::MAX as u64) as i64))
            .set("market_queued", Json::int(outbox.market.len() as i64))
            .set("market_queued_bytes", Json::int(market_bytes.min(i64::MAX as u64) as i64))
            .set("oldest_market_age_ns", Json::int(oldest_market_age))
            .set(
                "max_market_age_ns",
                Json::int(metrics.max_market_age_ns.load(Ordering::Relaxed).min(i64::MAX as u64) as i64),
            )
            .set(
                "peak_market_queued",
                Json::int(metrics.peak_market_events.load(Ordering::Relaxed).min(i64::MAX as u64) as i64),
            )
            .set(
                "peak_market_bytes",
                Json::int(metrics.peak_market_bytes.load(Ordering::Relaxed).min(i64::MAX as u64) as i64),
            )
            .set(
                "market_enqueued_total",
                Json::int(metrics.market_enqueued_total.load(Ordering::Relaxed).min(i64::MAX as u64) as i64),
            )
            .set(
                "market_written",
                Json::int(metrics.market_written.load(Ordering::Relaxed).min(i64::MAX as u64) as i64),
            )
            .set("control_queued", Json::int(outbox.control.len() as i64))
            .set("control_queued_bytes", Json::int(control_bytes.min(i64::MAX as u64) as i64))
            .set("oldest_control_age_ns", Json::int(oldest_control_age))
            .set(
                "control_enqueued_total",
                Json::int(metrics.control_enqueued_total.load(Ordering::Relaxed).min(i64::MAX as u64) as i64),
            )
            .set(
                "control_written",
                Json::int(metrics.control_written.load(Ordering::Relaxed).min(i64::MAX as u64) as i64),
            )
            .set(
                "write_errors",
                Json::int(metrics.write_errors.load(Ordering::Relaxed).min(i64::MAX as u64) as i64),
            )
            // Healthy-session saturation does not discard or coalesce market frames.
            .set("market_frame_limit", Json::int(WORKER_MARKET_QUEUE_FRAMES as i64))
            .set("market_wire_byte_limit", Json::int(WORKER_MARKET_QUEUE_BYTES as i64))
            .set("saturated", Json::Bool(outbox.close_reason == "WORKER_MARKET_QUEUE_CAPACITY"
                || outbox.market.len() >= WORKER_MARKET_QUEUE_FRAMES
                || self.shared.metrics.market_bytes_queued.load(Ordering::Relaxed) >= WORKER_MARKET_QUEUE_BYTES))
    }
}

impl Drop for SessionWriter {
    fn drop(&mut self) {
        if self.handle.is_some() {
            self.close();
        }
    }
}

/// Command for the independent venue market-publication thread.
enum VenueMarketCommand {
    Publish {
        cut: MarketCut,
        reference: Digest,
        new_liquidity_baseline: bool,
        bytes: u64,
        completion: MarketWrite,
    },
    #[cfg(test)]
    Pause(mpsc::Sender<()>, mpsc::Receiver<()>),
    Drain(mpsc::SyncSender<std::io::Result<()>>),
    Shutdown,
}

/// Independent venue market-publication path.
///
/// `VenueAdapter::publish_market` shares the venue write stream with order sends. Running it
/// on the service event loop would let a blocked venue socket stall Core, STOP and reports.
/// A dedicated thread owns the adapter. The service loop offers an immutable snapshot
/// within a bounded FIFO and never waits for venue I/O. STOP/Core remain independent
/// because the Gateway lane gate closes in memory on the service thread.
struct VenueMarketWriter {
    session: Arc<str>,
    adapter_queue_metrics: Box<dyn Fn() -> Json + Send + Sync>,
    tx: Option<mpsc::Sender<VenueMarketCommand>>,
    handle: Option<thread::JoinHandle<()>>,
    queued: Arc<AtomicU64>,
    bytes: Arc<AtomicU64>,
    peak: AtomicU64,
    peak_bytes: AtomicU64,
    capacity_rejections: AtomicU64,
    baseline_rejections: AtomicU64,
    gaps: Mutex<adapter::MarketPublicationGaps>,
    written: Arc<AtomicU64>,
    errors: Arc<AtomicU64>,
    last_error: Arc<Mutex<Option<String>>>,
}

#[cfg(test)]
#[path = "service/simulated_publication_tests.rs"]
mod simulated_publication_tests;

impl VenueMarketWriter {
    fn spawn(venue: adapter::VenueAdapter) -> VenueMarketWriter {
        let session = Arc::from(venue.capability());
        let adapter_queue_metrics = Box::new(venue.market_queue_metrics());
        let (tx, rx) = mpsc::channel::<VenueMarketCommand>();
        let queued = Arc::new(AtomicU64::new(0));
        let bytes = Arc::new(AtomicU64::new(0));
        let written = Arc::new(AtomicU64::new(0));
        let errors = Arc::new(AtomicU64::new(0));
        let last_error = Arc::new(Mutex::new(None));
        let thread_queued = queued.clone();
        let thread_bytes = bytes.clone();
        let thread_written = written.clone();
        let thread_errors = errors.clone();
        let thread_last_error = last_error.clone();
        let handle = thread::spawn(move || {
            while let Ok(command) = rx.recv() {
                match command {
                    VenueMarketCommand::Publish {
                        cut,
                        reference,
                        new_liquidity_baseline,
                        bytes,
                        completion,
                    } => {
                        match venue.publish_execution_cut(&cut, reference, new_liquidity_baseline) {
                            Ok(()) => {
                                completion.written();
                                thread_written.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(error) => {
                                thread_errors.fetch_add(1, Ordering::Relaxed);
                                if let Ok(mut slot) = thread_last_error.lock() {
                                    *slot = Some(error.to_string());
                                }
                            }
                        }
                        thread_bytes.fetch_sub(bytes, Ordering::Relaxed);
                        thread_queued.fetch_sub(1, Ordering::Relaxed);
                    }
                    #[cfg(test)]
                    VenueMarketCommand::Pause(arrived, resume) => {
                        let _ = arrived.send(());
                        if resume.recv().is_err() {
                            break;
                        }
                    }
                    VenueMarketCommand::Drain(result) => {
                        let _ = result.send(venue.drain_reports());
                        return;
                    }
                    VenueMarketCommand::Shutdown => break,
                }
            }
        });
        VenueMarketWriter {
            session,
            adapter_queue_metrics,
            tx: Some(tx),
            handle: Some(handle),
            queued,
            bytes,
            peak: AtomicU64::new(0),
            peak_bytes: AtomicU64::new(0),
            capacity_rejections: AtomicU64::new(0),
            baseline_rejections: AtomicU64::new(0),
            gaps: Mutex::default(),
            written,
            errors,
            last_error,
        }
    }

    /// Enqueue one market publication. Never performs venue I/O and never blocks on it.
    fn publish(&self, cut: &MarketCut, reference: Digest, new_liquidity_baseline: bool) -> MarketTicket {
        let (ticket, completion) =
            MarketTicket::pending(self.session.clone(), cut.instrument.clone(), reference);
        // The producer is the Service event loop. Charge the cloned MarketCut and
        // its owned heap fields until the writer finishes or refuses it.
        let bytes = (std::mem::size_of::<VenueMarketCommand>()
            + (cut.bids.len() + cut.asks.len()) * std::mem::size_of::<myrmeon_core::event::Level>()
            + cut.instrument.as_str().len() * 2 + cut.venue.as_str().len()
            + cut.cut_ref.scope.as_str().len() + cut.cut_ref.source_identity.len()
            + cut.cut_ref.rules_version.len() + cut.cut_ref.logical_time.timeline_id.as_str().len()) as u64;
        let instrument = cut.instrument.as_str();
        let generation = cut.cut_ref.source_generation;
        let mut gaps = self.gaps.lock().unwrap_or_else(|error| error.into_inner());
        if !gaps.allows(instrument, generation, new_liquidity_baseline) {
            self.baseline_rejections.fetch_add(1, Ordering::Relaxed);
            return ticket;
        }
        if self.queued.load(Ordering::Relaxed) >= adapter::VENUE_MARKET_CAPACITY as u64
            || self.bytes.load(Ordering::Relaxed).saturating_add(bytes) > adapter::VENUE_MARKET_BYTES
        {
            gaps.refused(instrument, generation);
            self.capacity_rejections.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut slot) = self.last_error.lock() {
                *slot = Some("VENUE_MARKET_WRITER_CAPACITY".into());
            }
            return ticket;
        }
        let queued = self.queued.fetch_add(1, Ordering::Relaxed) + 1;
        let outstanding = self.bytes.fetch_add(bytes, Ordering::Relaxed) + bytes;
        raise_peak(&self.peak, queued);
        raise_peak(&self.peak_bytes, outstanding);
        let sent = self.tx.as_ref().is_some_and(|tx| tx.send(VenueMarketCommand::Publish {
            cut: cut.clone(), reference, new_liquidity_baseline, bytes, completion,
        }).is_ok());
        if sent {
            gaps.accepted(instrument);
        } else {
            self.queued.fetch_sub(1, Ordering::Relaxed);
            self.bytes.fetch_sub(bytes, Ordering::Relaxed);
            self.errors.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut slot) = self.last_error.lock() {
                *slot = Some("VENUE_MARKET_WRITER_GONE".into());
            }
        }
        ticket
    }

    fn status_json(&self) -> Json {
        Json::object()
            .set("writer", Json::str("independent-thread"))
            .set("adapter_pending", (self.adapter_queue_metrics)())
            .set("frame_capacity", Json::int(adapter::VENUE_MARKET_CAPACITY as i64))
            .set("retained_byte_capacity", Json::int(adapter::VENUE_MARKET_BYTES as i64))
            .set("retained_bytes", Json::int(self.bytes.load(Ordering::Relaxed) as i64))
            .set("peak_retained_bytes", Json::int(self.peak_bytes.load(Ordering::Relaxed) as i64))
            .set("capacity_rejections", Json::int(self.capacity_rejections.load(Ordering::Relaxed) as i64))
            .set("baseline_rejections", Json::int(self.baseline_rejections.load(Ordering::Relaxed) as i64))
            .set("gaps", self.gaps.lock().unwrap_or_else(|error| error.into_inner()).status_json())
            .set(
                "queued",
                Json::int(self.queued.load(Ordering::Relaxed).min(i64::MAX as u64) as i64),
            )
            .set(
                "peak_queued",
                Json::int(self.peak.load(Ordering::Relaxed).min(i64::MAX as u64) as i64),
            )
            .set(
                "written",
                Json::int(self.written.load(Ordering::Relaxed).min(i64::MAX as u64) as i64),
            )
            .set(
                "errors",
                Json::int(self.errors.load(Ordering::Relaxed).min(i64::MAX as u64) as i64),
            )
            .set(
                "last_error",
                self.last_error
                    .lock()
                    .ok()
                    .and_then(|slot| slot.clone())
                    .map(Json::str)
                    .unwrap_or(Json::Null),
            )
    }

    fn drain(mut self) -> std::io::Result<Vec<String>> {
        let failed = || std::io::Error::other("simulator producer failed");
        let (reply, received) = mpsc::sync_channel(1);
        self.tx.take().ok_or_else(failed)?.send(VenueMarketCommand::Drain(reply)).map_err(|_| failed())?;
        self.handle.take().ok_or_else(failed)?.join().map_err(|_| failed())?;
        received.recv().map_err(|_| failed())??;
        Ok(vec![])
    }

    fn shutdown(mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(VenueMarketCommand::Shutdown);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// One connected Reader's declared market capability and observed feed facts.
#[derive(Debug, Clone)]
struct ReaderSource {
    feed: String,
    capability: AdapterCapability,
    bindings: Vec<SourceBinding>,
    qualification: Json,
    session_id: u64,
    cuts: u64,
    typed_frames: u64,
    typed_events: u64,
    gaps: u64,
    last_gap: Option<Json>,
    book_gaps: std::collections::BTreeSet<(myrmeon_core::ids::VenueId, Product, InstrumentId, String, String)>,
    last_cut_sequence: u64,
    // Operational telemetry only. No freshness or execution authority.
    last_input: Option<(i64, Option<i64>)>,
    // Indexed by this session's immutable declaration. Never carry observations
    // to a replacement Reader, or across instruments reusing a channel alias.
    observations: Vec<Option<(i64, QualityStatus)>>,
}

impl ReaderSource {
    fn observed(&mut self, message: &Json, events: &[NormalizedMarketEvent], cut: Option<&MarketCut>) {
        use myrmeon_core::market::MarketPayload;
        let received = jsonutil::now_ns();
        let delay = message.get("published_utc_ns").and_then(Json::as_i64)
            .filter(|sent| *sent > 0 && *sent <= received)
            .map(|sent| (received - sent) / 1_000_000);
        self.last_input = Some((received, delay));
        for event in events {
            let Some(index) = self.bindings.iter().position(|b| b.matches_event_identity(event)) else {
                continue;
            };
            let complete = match &event.payload {
                MarketPayload::Quote { bid, ask } => matches!((bid, ask), (Some(b), Some(a)) if b < a),
                MarketPayload::Book { .. } => cut.is_some_and(|book| {
                    book.cut_ref.source_identity == event.native_occurrence_id
                        && book.cut_ref.received_at_ns == event.received_at_ns
                        && !book.bids.is_empty() && !book.asks.is_empty()
                        && book.bids[0].price < book.asks[0].price
                }),
                MarketPayload::Empty => false,
                _ => true,
            };
            let quality = match event.continuity.status {
                QualityStatus::Complete if !complete => QualityStatus::Partial,
                status => status,
            };
            self.observations[index] = Some((event.received_at_ns, quality));
        }
    }

    fn binding_status(&self, runtime: &Runtime, index: usize, b: &SourceBinding) -> Json {
        let book_gap = matches!(b.channel, ChannelKind::BookSnapshot | ChannelKind::BookDelta)
            && ((runtime.config.product == b.product && runtime.execution_gaps.blocked(&b.instrument))
                || self.book_gaps.iter().any(|(venue, product, instrument, scope, _)| {
                    *venue == b.venue && *product == b.product && *instrument == b.instrument
                        && *scope == b.authorized_scope
                }));
        let users = runtime.sessions.values().filter_map(|session| {
            let strategy = session.strategy.as_ref()?;
            session.subscriptions.iter().any(|s| {
                s.alias == b.alias && s.instrument == b.instrument && s.channel == b.channel
                    && s.venue == b.venue && s.product == b.product
                    && s.schema_version == b.schema_version && s.authorized_scope == b.authorized_scope
            }).then(|| Json::str(strategy.as_str()))
        }).collect();
        b.to_json()
            .set("subscribers", Json::array(users))
            .set("book_gap", Json::Bool(book_gap))
            .set("observation", self.observations[index].map_or(Json::Null, |(at, quality)| {
                Json::object()
                    .set("received_at_ns", Json::str(at.to_string()))
                    .set("quality", Json::str(quality.as_str()))
            }))
    }

    fn to_json(&self, status: Option<&Runtime>) -> Json {
        Json::object()
            .set("feed", Json::str(self.feed.clone()))
            .set("capability", self.capability.to_json())
            .set("qualification", self.qualification.clone())
            .set("session", Json::int(self.session_id as i64))
            .set("cuts", Json::int(self.cuts as i64))
            .set("typed_frames", Json::int(self.typed_frames as i64))
            .set("typed_events", Json::int(self.typed_events as i64))
            .set("gaps", Json::int(self.gaps as i64))
            .set(
                "last_gap",
                match &self.last_gap {
                    Some(value) => value.clone(),
                    None => Json::Null,
                },
            )
            .set("last_cut_sequence", Json::int(self.last_cut_sequence as i64))
            .set("last_input_ns", self.last_input.map_or(Json::Null, |(ns, _)| Json::str(ns.to_string())))
            .set("delivery_ms", self.last_input.and_then(|(_, ms)| ms).map_or(Json::Null, Json::int))
            .set("open_book_gaps", Json::int(self.book_gaps.len() as i64))
            .set(
                "bindings",
                Json::array(self.bindings.iter().enumerate()
                    .map(|(i, b)| status.map_or_else(|| b.to_json(), |rt| self.binding_status(rt, i, b))).collect()),
            )
    }
}

#[derive(Default)]
struct MarketStats {
    cuts_received: u64,
    typed_frames_received: u64,
    typed_events_received: u64,
    dispatched_frames: u64,
    dispatched_events: u64,
    undispatched_events: u64,
    gap_events: u64,
    duplicate_events: u64,
}

/// Optional diagnostics trace (MYRMEON_TRACE_DIR/service-trace.jsonl). Bounded background
/// writer; drops are counted and reported. Never economic data, never on the hot path.
struct ServiceTrace {
    tx: Option<mpsc::SyncSender<Json>>,
    handle: Option<thread::JoinHandle<()>>,
    dropped: Arc<AtomicU64>,
    written: Arc<AtomicU64>,
    path: PathBuf,
}

impl ServiceTrace {
    fn open(dir: Option<String>) -> Option<ServiceTrace> {
        let dir = dir.filter(|dir| !dir.trim().is_empty())?;
        let path = PathBuf::from(dir).join(TRACE_FILE);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let (tx, rx) = mpsc::sync_channel::<Json>(TRACE_QUEUE);
        let dropped = Arc::new(AtomicU64::new(0));
        let written = Arc::new(AtomicU64::new(0));
        let thread_written = written.clone();
        let thread_path = path.clone();
        let handle = thread::spawn(move || {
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
        Some(ServiceTrace {
            tx: Some(tx),
            handle: Some(handle),
            dropped,
            written,
            path,
        })
    }

    fn record(&self, value: Json) {
        if let Some(tx) = self.tx.as_ref() {
            if tx.try_send(value).is_err() {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn status_json(&self) -> Json {
        Json::object()
            .set("enabled", Json::Bool(true))
            .set("path", Json::str(self.path.display().to_string()))
            .set(
                "written",
                Json::int(self.written.load(Ordering::Relaxed).min(i64::MAX as u64) as i64),
            )
            .set(
                "dropped",
                Json::int(self.dropped.load(Ordering::Relaxed).min(i64::MAX as u64) as i64),
            )
            .set("bounded_queue", Json::int(TRACE_QUEUE as i64))
    }

    fn finish(mut self) -> Json {
        self.tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        Json::object()
            .set("enabled", Json::Bool(true))
            .set("path", Json::str(self.path.display().to_string()))
            .set(
                "written",
                Json::int(self.written.load(Ordering::Relaxed).min(i64::MAX as u64) as i64),
            )
            .set(
                "dropped",
                Json::int(self.dropped.load(Ordering::Relaxed).min(i64::MAX as u64) as i64),
            )
            .set("bounded_queue", Json::int(TRACE_QUEUE as i64))
    }
}

struct Session {
    reader_closed: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(feature="interval")]
    managed_reader:bool,
    capital_capability: Option<crate::credentials::capital_access::Capability>,
    /// Updated only by the authenticated owner's accepted Core receipts. The installation
    /// history scan already checks legacy rows; checkpoint ACKs need no new history scan.
    durable_accepted_cursor: Option<u64>,
    managed_adoption: bool,
    clean_restore_only: bool,
    buy_budget_authorized: bool,
    economic_inputs: bool,
    callback_events: bool,
    // Updated on the Service thread only. A different Worker never inherits this mark.
    economic_mark: std::cell::Cell<Option<(u64, myrmeon_core::fixed::Price, i64, i64)>>,
    native_rules: Vec<myrmeon_core::strategy::RuleAction>,
    ioc_authorized: bool,
    declared_window_ns:Option<i64>,
    execution_instrument: Option<InstrumentId>,
    id: u64,
    role: PeerRole,
    writer: SessionWriter,
    strategy: Option<StrategyId>,
    manifest_digest: Option<Digest>,
    strategy_version: Option<String>,
    program_digest: Option<Digest>,
    installed_auth_generation: Option<u64>,
    ready_generation: Option<u64>,
    /// Declared market subscriptions from the installed manifest; delivery is filtered by
    /// alias/channel exactly as declared (no full-fan-out of undeclared channels).
    subscriptions: Vec<SourceBinding>,
    subscription_aliases: BTreeSet<String>,
    subscription_channels: BTreeSet<ChannelKind>,
}

impl Session {
    /// Channels the compact cut frame can carry (book/quote/observation).
    fn is_book_transport_channel(channel: ChannelKind) -> bool {
        matches!(
            channel,
            ChannelKind::BookSnapshot
                | ChannelKind::BookDelta
                | ChannelKind::Quote
                | ChannelKind::Observation
        )
    }

    /// Legacy workers (no typed bindings) keep the historical cut-only transport.
    fn wants_cut(&self) -> bool {
        self.subscriptions.is_empty()
            || self
                .subscription_channels
                .iter()
                .any(|channel| Self::is_book_transport_channel(*channel))
    }

    fn matches_event(&self, event: &NormalizedMarketEvent, reader: Option<&ReaderSource>) -> bool {
        self.subscriptions
            .iter()
            .any(|binding| {
                subscription_matches_event(binding, event)
                    || reader.is_some_and(|reader| {
                        subscription_matches_repair_image(binding, event, &reader.bindings)
                    })
            })
    }
}

const READER_INGRESS_FRAMES: u64 = 512;
const READER_INGRESS_WIRE_BYTES: u64 = myrmeon_platform::ipc::MAX_FRAME_BYTES as u64 + 4;

#[derive(Default)]
struct ReaderIngressMetrics {
    frames: AtomicU64,
    bytes: AtomicU64,
    peak_frames: AtomicU64,
    peak_bytes: AtomicU64,
    dispatched: AtomicU64,
    max_wait_ns: AtomicU64,
    rejected: AtomicU64,
}

impl ReaderIngressMetrics {
    fn try_queued(self: &Arc<Self>, wire_bytes: usize) -> Option<ReaderIngressSample> {
        let wire_bytes = wire_bytes as u64;
        let frames = match self.frames.fetch_update(Ordering::Relaxed, Ordering::Relaxed,
            |frames| (frames < READER_INGRESS_FRAMES).then_some(frames + 1)) {
            Ok(frames) => frames + 1,
            Err(_) => {
                self.rejected.fetch_add(1, Ordering::Relaxed);
                return None;
            }
        };
        let bytes = match self.bytes.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |bytes| {
            bytes.checked_add(wire_bytes).filter(|total| *total <= READER_INGRESS_WIRE_BYTES)
        }) {
            Ok(bytes) => bytes + wire_bytes,
            Err(_) => {
                self.frames.fetch_sub(1, Ordering::Relaxed);
                self.rejected.fetch_add(1, Ordering::Relaxed);
                return None;
            }
        };
        self.peak_frames.fetch_max(frames, Ordering::Relaxed);
        self.peak_bytes.fetch_max(bytes, Ordering::Relaxed);
        Some(ReaderIngressSample { metrics: Arc::clone(self), wire_bytes, at: Instant::now() })
    }

    fn status(&self) -> Json {
        let read = |counter: &AtomicU64| Json::int(counter.load(Ordering::Relaxed) as i64);
        Json::object()
            .set("queued_frames", read(&self.frames))
            .set("queued_wire_bytes", read(&self.bytes))
            .set("peak_frames", read(&self.peak_frames))
            .set("peak_wire_bytes", read(&self.peak_bytes))
            .set("dispatched_frames", read(&self.dispatched))
            .set("max_dispatch_wait_ns", read(&self.max_wait_ns))
            .set("frame_capacity", Json::int(READER_INGRESS_FRAMES as i64))
            .set("wire_byte_capacity", Json::int(READER_INGRESS_WIRE_BYTES as i64))
            .set("capacity_rejections", read(&self.rejected))
    }
}

struct ReaderIngressSample {
    metrics: Arc<ReaderIngressMetrics>,
    wire_bytes: u64,
    at: Instant,
}

impl ReaderIngressSample {
    fn dispatched(self) {
        self.metrics.dispatched.fetch_add(1, Ordering::Relaxed);
        self.metrics.max_wait_ns.fetch_max(
            self.at.elapsed().as_nanos().min(i64::MAX as u128) as u64, Ordering::Relaxed,
        );
    }
}

impl Drop for ReaderIngressSample {
    fn drop(&mut self) {
        self.metrics.frames.fetch_sub(1, Ordering::Relaxed);
        self.metrics.bytes.fetch_sub(self.wire_bytes, Ordering::Relaxed);
    }
}

/// Urgent producers keep their own FIFO and use one coalesced wake on the
/// existing Service mailbox. Reader input and ordinary Worker messages stay
/// on their original path. No socket writer or additional thread is introduced.
#[derive(Clone)]
struct UrgentIngress {
    tx: mpsc::Sender<Event>,
    normal: mpsc::Sender<Event>,
    armed: Arc<std::sync::atomic::AtomicBool>,
}

impl UrgentIngress {
    fn send(&self, event: Event) -> bool {
        if self.tx.send(event).is_err() {
            return false;
        }
        if !self.armed.swap(true, Ordering::AcqRel) {
            let _ = self.normal.send(Event::UrgentIngressReady);
        }
        true
    }
}

enum Event {
    FinancialReady,
    HistoricalOrderLoaded(order_archive::LookupResult),
    UrgentIngressReady,
    SessionAccepted(u64, PeerRole, bool, TcpStream, Option<crate::credentials::capital_access::Capability>, Arc<std::sync::atomic::AtomicBool>),
    Session(u64, Json, Option<ReaderIngressSample>),
    SessionClosed(u64),
    ReaderIngressOverflow { session_id: u64, frame_kind: String, wire_bytes: usize },
    ManagedWorkerLaunched(StrategyId, String, std::io::Result<std::process::Child>),
    CapitalVerified(capital::Verified),
    CapitalExtensionVerified(capital::extension::Verified),
    CapitalUsdMWalletScopeChecked(capital::WalletScopeDeadline, std::result::Result<(), crate::binance::CapitalWalletEvidenceError>),
    CapitalUsdMFunding(u64, Result<Json>),
    CapitalWorkerLaunched(StrategyId, String, std::io::Result<std::process::Child>),
    VenueReport(VenueReport, MonoTime),
    RestoredPartialOpen(recovery::PartialOpen),
    /// An authenticated Journal session opened (WELCOME). The Runtime adopts its identity.
    JournalWelcome(Json),
    RiskRecorded(Result<u64>),
    /// A raw `JOURNAL_ACK` frame. ONLY the Runtime's trusted handler validates it.
    JournalAckFrame(Json),
    /// The Journal transport/session died; retained raw copies are kept for exact resend.
    JournalSessionLost,
    /// The Journal refused the append. A following ACK is never its receipt.
    JournalError(&'static str),
    GatewayFact(TransportFact),
    RefusedCancelOpen(gateway::RefusedCancelOpen),
    WritersDrained,
    ReportsDrained(std::io::Result<Vec<String>>),
    GatewayLink(bool),
    GatewayObservation(String),
    GatewayError(String),
    /// R9 02a: the background verifier finished a real-file checkpoint read-back. The
    /// Service event loop only consumes this result; it never performs the disk I/O.
    WorkerCheckpointVerified(CheckpointVerificationResult),
}

/// Commands for the independent Journal transport thread. The thread owns only the socket and
/// the reconnect loop: every accounting decision stays in the Runtime (single trusted owner).
enum JournalWire {
    /// Write exactly one already-built authoritative append frame.
    Append(Json),
    /// Drop the socket and re-authenticate; the next WELCOME retransmits D+1..=P.
    Reconnect,
}

/// Recovery/gate status snapshot written to the status file and the ready file.
#[derive(Debug, Clone, Default)]
struct RestoreState {
    epoch: u64,
    restore_complete: bool,
    personal_liability_only: bool,
    personal_review_ready: bool,
    held_orders: BTreeSet<String>,
    pending_cut: Option<recovery_review::Cut>,
    reason: String,
    durable_prefix: u64,
    durable_digest: Option<String>,
    correction_end: u64,
    reconciled_in_memory: bool,
    diagnostics: Option<Json>,
    previous_writer: Option<String>,
    current_writer: Option<String>,
}

const PERSONAL_RECOVERY_REASON: &str = "PERSONAL_LIABILITY_RECOVERED_CURRENT_RESOURCES_REQUIRED";

impl RestoreState {
    // Publish the basis selected at startup. Journal progress only confirms
    // durability and can never broaden the scope of that proof.
    fn with_proof(&self, mut value: Json) -> Json {
        if let Some(proof) = self.diagnostics.as_ref().and_then(|d| d.get("recovery_proof")) {
            value = value.set("recovery_proof", proof.clone());
        }
        value = value.set("personal_review_ready", Json::Bool(self.personal_review_ready));
        if self.personal_review_ready {
            value = value.set("recovery_basis", Json::str("ORDER_RESERVES_RETAINED"))
                .set("current_resources_required", Json::Bool(true));
        } else if self.personal_liability_only {
            value = value.set("recovery_basis", Json::str("PERSONAL_LIABILITY_ONLY"))
                .set("current_resources_required", Json::Bool(true));
        }
        value
    }

    fn progress_reason(&self, normal: &'static str) -> &'static str {
        if self.personal_liability_only { PERSONAL_RECOVERY_REASON } else { normal }
    }

    fn recovery_status(&self) -> &'static str {
        if self.personal_review_ready { "ORDER_RESERVES_RETAINED" } else if self.restore_complete {
            if self.personal_liability_only { "LIABILITY_RECOVERED" } else { "RESTORED" }
        } else if self.reconciled_in_memory { "AWAITING_JOURNAL" } else { "BLOCKED" }
    }
}

#[derive(Clone)]
struct LiveGroup {
    rules: Vec<CrossDomainRule>,
    shared: Arc<Mutex<GroupState>>,
}

struct GroupState {
    owner: SharedBehaviorOwner,
    pending: BTreeSet<RiskDomainId>,
}

#[derive(Clone)]
struct ExecutionPrice {
    instrument: InstrumentId,
    price: Price,
    paper_best_ask: Option<Price>,
    cut: myrmeon_core::event::ExactCutRef,
    market: Option<MarketTicket>,
    book: Option<MarketCut>,
}

/// Price evidence remains addressable by its exact digest. The secondary index
/// permits expiration only for the instrument whose authority has advanced.
#[derive(Default)]
struct ExecutionPriceCache {
    prices: BTreeMap<Digest, ExecutionPrice>,
    expiry: BTreeMap<InstrumentId, BTreeSet<(i64, Digest)>>,
}

impl ExecutionPriceCache {
    fn get(&self, id: &Digest) -> Option<&ExecutionPrice> { self.prices.get(id) }

    fn insert(&mut self, id: Digest, value: ExecutionPrice) {
        if let Some(old) = self.prices.get(&id) {
            if let Some(rows) = self.expiry.get_mut(&old.instrument) {
                rows.remove(&(old.cut.original_deadline_ns, id));
                if rows.is_empty() { self.expiry.remove(&old.instrument); }
            }
        }
        self.expiry.entry(value.instrument.clone()).or_default()
            .insert((value.cut.original_deadline_ns, id));
        self.prices.insert(id, value);
    }

    fn expire_before(&mut self, instrument: &InstrumentId, at: i64) {
        if let Some(rows) = self.expiry.get_mut(instrument) {
            // Equality remains valid. No scans of unrelated instruments or
            // not-yet-expired entries are performed.
            while rows.first().is_some_and(|(deadline, _)| *deadline < at) {
                let (_, id) = rows.pop_first().expect("nonempty expiration index");
                self.prices.remove(&id);
            }
            if rows.is_empty() { self.expiry.remove(instrument); }
        }
    }

    fn invalidate_instrument(&mut self, instrument: &InstrumentId) {
        if let Some(rows) = self.expiry.remove(instrument) {
            for (_, id) in rows { self.prices.remove(&id); }
        }
    }
}

#[derive(Clone, Debug)]
struct SingleContract {
    paper_qty: Option<Qty>,
    id: String,
    principal: String,
    strategy: StrategyId,
    version: String,
    manifest: Digest,
    program: Digest,
}

struct SingleExecution {
    armed_until_ns: Option<i64>,
    paper_deadline_mono_ns: Option<i64>,
    receipt: Option<DecisionReceipt>,
    pending: Option<(myrmeon_core::event::ApprovedOrderRef, Option<MarketTicket>, Option<gateway::PersonalFence>)>,
}

fn paper_single_quantity(execution: &Json, pin: Digest) -> Result<Qty> {
    execution.config_fields("Paper single execution", &["id", "principal", "paper_program"])?;
    paper_single_target(jsonutil::object(execution, "paper_program")?, pin)
}

fn paper_single_target(raw: &Json, pin: Digest) -> Result<Qty> {
    use myrmeon_core::strategy::{Expr, Operand, Program, RuleAction};
    let invalid = || EconError::Unsupported("Paper single execution requires one pinned positive constant Spot IOC target at best ask");
    let program = Program::from_json(raw)?;
    let [rule] = program.rules.as_slice() else { return Err(invalid()); };
    let RuleAction::TargetPosition { quantity: Operand::Const(raw), price_offset_bps: 0 } = &rule.action
        else { return Err(invalid()); };
    let qty = myrmeon_core::ledger::cash_to_qty(Cash(*raw))?;
    if !qty.is_positive() || rule.when != Expr::Always || program.digest() != pin {
        return Err(invalid());
    }
    Ok(qty)
}

// A static Paper pin never replaces lifecycle approval. A restarted writer
// can report an existing decision, but cannot arm a new placement.
fn paper_single_ready(rt: &Runtime, contract: &SingleContract) -> bool {
    let id = &contract.strategy;
    rt.restore.epoch == 1 && rt.economic_restore_complete && !rt.stopped && !rt.core().is_stopped()
        && rt.send_control == "AUTHORIZED" && !rt.stopped_strategies.contains(id)
        && !rt.backpressure && !rt.gateway_disconnected && !rt.gateway.is_stopped()
        && !rt.gateway.is_strategy_stopped(id) && !rt.gateway.identity_conflicted(id)
        && lifecycle::managed(rt, id.as_str())
        && rt.worker_by_strategy.get(id).is_some_and(|sid| lifecycle::admit(rt, id, *sid)
            && rt.sessions.get(sid).is_some_and(|s| s.manifest_digest == Some(contract.manifest)
                && s.program_digest == Some(contract.program)))
}

fn arm_single_execution(runtime: &mut Runtime, message: &Json) -> Result<Json> {
    let deny = |reason: &str| EconError::InvalidInput(reason.into());
    let contract = runtime.config.single_contract.as_ref().ok_or_else(|| deny("SINGLE_CONTRACT_UNAVAILABLE"))?;
    let request = message.get("request").ok_or_else(|| deny("SINGLE_CONTRACT_IDENTITY_REQUIRED"))?;
    if contract.paper_qty.is_some() {
        request.config_fields("prepared Paper request", &["execution_id", "manifest_digest", "program_digest", "expires_at_ns"])?;
    }
    if message.str_field("principal")? != contract.principal || request.str_field("execution_id")? != contract.id
        || Digest::parse_hex(request.str_field("manifest_digest")?)? != contract.manifest
        || Digest::parse_hex(request.str_field("program_digest")?)? != contract.program {
        return Err(deny("SINGLE_CONTRACT_IDENTITY_MISMATCH"));
    }
    let can_arm = (contract.paper_qty.is_none() || paper_single_ready(runtime, contract))
        && runtime.economic_restore_complete && !runtime.stopped && !runtime.core().is_stopped()
        && !runtime.stopped_strategies.contains(&contract.strategy)
        && matches!(runtime.send_control, "AUTHORIZED" | "SCOPED_RESTART_AUTHORIZED")
        && (!runtime.config.live_strategy_expiries.contains_key(&contract.strategy)
            || runtime.gateway.strategy_lease_active(&contract.strategy));
    let state = runtime.single_execution.as_mut().expect("configured single contract");
    if state.receipt.is_none() && !can_arm {
        return Err(deny("SINGLE_CONTRACT_SEND_GATE_CLOSED"));
    }
    if state.receipt.is_none() && state.armed_until_ns.is_none() {
        let authority_end = request.int_field("expires_at_ns")?;
        let until = runtime.config.live_strategy_expiries.get(&contract.strategy)
            .map_or(authority_end, |&expiry| authority_end.min(expiry));
        if until <= jsonutil::now_ns() {
            return Err(deny("SINGLE_CONTRACT_AUTHORIZATION_EXPIRED"));
        }
        if contract.paper_qty.is_some() {
            // Never rebind or extend the managed installation's lease. The
            // one-shot authority independently caps the sealed order deadline.
            state.paper_deadline_mono_ns = Some(runtime.authority.now().ticks_ns
                .saturating_add(until.saturating_sub(jsonutil::now_ns())));
        } else {
            let lease = Digest::of_json(&Json::object().set("id", Json::str(&contract.id))
                .set("manifest", Json::str(contract.manifest.hex())).set("expires_at_ns", Json::int(until)));
            runtime.gateway.bind_strategy_lease(&contract.strategy, lease, until);
        }
        state.armed_until_ns = Some(until);
    }
    Ok(single_execution_view(contract, state, runtime.journal.durable_prefix()))
}

fn single_execution_view(contract: &SingleContract, state: &SingleExecution, durable: u64) -> Json {
    let status = if state.pending.is_some() { "AWAITING_JOURNAL" }
        else if contract.paper_qty.is_some() && state.receipt.as_ref().is_some_and(|r| r.accepted_cursor > durable) { "AWAITING_JOURNAL" }
        else if state.receipt.is_some() { "DECIDED" }
        else if state.armed_until_ns.is_none() { "PREPARED" }
        else { "ARMED" };
    Json::object().set("status", Json::str("OK"))
        .set("state", Json::str(status)).set("execution_id", Json::str(&contract.id))
        .set("strategy_id", Json::str(contract.strategy.as_str()))
        .set("manifest_digest", Json::str(contract.manifest.hex()))
        .set("program_digest", Json::str(contract.program.hex()))
        .set("armed_until_ns", state.armed_until_ns.map_or(Json::Null, Json::int))
        .set("receipt", state.receipt.as_ref().map_or(Json::Null, DecisionReceipt::to_json))
}

mod operator;
#[cfg(all(test, feature = "capital-controlled-fixtures"))]
mod rv5_paused_fills;
mod personal;
pub(crate) mod personal_gateway;
mod order_isolation;
mod controlled_prediction_manual;
pub(crate) mod recovery_review;
mod shutdown;
mod exit_journal;
#[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
mod spot_receipts;
mod risk_dispatch;
mod exit_guard;
mod client_session;

struct Runtime {
    client_session: client_session::Session,
    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    spot_opening_pin: Option<Digest>,
    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    spot_capital_head: Option<Digest>,
    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    spot_admissions: BTreeMap<Digest, (Digest, u64)>,
    recovery_review: recovery_review::Review,
    #[cfg(feature = "polymarket-native")]
    prediction_transport: Option<Arc<crate::polymarket::transport::Transport>>,
    #[cfg(feature = "interval")]
    interval_paper: Option<crate::interval_paper::Pin>,
    #[cfg(feature="interval")]
    series_worker: Option<controlled_series::WorkerOwner>,
    #[cfg(all(feature="interval",feature="polymarket-native"))]
    rolling:Option<controlled_series::rolling::State>,
    protection: protection::Protection,
    stop_durability:Option<bool>,
    shutdown: shutdown::State,
    faults: faults::Context,
    journal_incident: Option<String>,
    journal_wait_since: Option<Instant>,
    margin_read_only: bool,
    lifecycle: Option<lifecycle::Manager>,
    capital_owner: Option<capital::Owner>,
    // Outlives a capital owner. Never carries a permit or an order mapping.
    spot_history_pin: Option<Digest>,
    diagnostics:Diagnostics,
    groups: Vec<LiveGroup>,
    config: ServiceConfig,
    domains: MultiDomain,
    risk_domain: RiskDomainId,
    sessions: BTreeMap<u64, Session>,
    worker_by_strategy: BTreeMap<StrategyId, u64>,
    worker_inputs: BTreeMap<(StrategyId, Digest), Arc<Mutex<WorkerInputHistory>>>,
    /// R9 02a/02b: Service-owned durable verification + persisted suffix, one instance
    /// per managed durable Worker installation.
    durable_workers: BTreeMap<DurableWorkerKey, Arc<Mutex<DurableWorkerSupervisor>>>,
    /// Bounded hand-off to the background real-file verifier thread.
    checkpoint_verify_tx: mpsc::SyncSender<CheckpointVerificationJob>,
    /// R9 03: normal-STOP finalisation in flight, keyed by strategy. The four states are
    /// tracked independently (STOP effective, durable STOP ACK, Worker final completion,
    /// process exit); only all four together permit a clean completion claim.
    final_stops: BTreeMap<StrategyId, FinalStopState>,
    /// Fenced durable strategies and their explicit recovery-required reason.
    durable_fences: BTreeMap<StrategyId, &'static str>,
    restart_grants: BTreeMap<StrategyId, (Digest, Digest)>,
    single_execution: Option<SingleExecution>,
    idle_revisions: Option<(u64,u64)>,
    // Transient only. A restart must reconcile a durable pending cancel, never resend it.
    personal: personal::Queue,
    personal_gateway: personal_gateway::Pending,
    operator_cancel: Option<(u64, myrmeon_core::cancel::CancelIntent, bool)>,
    // Only controlled rolling series. Never replay this transient send queue.
    #[cfg(feature = "interval")]
    pending_series: VecDeque<(u64, (myrmeon_core::event::ApprovedOrderRef, Option<MarketTicket>, Option<Digest>, Option<gateway::PersonalFence>))>,
    execution_books: BTreeMap<InstrumentId,MarketCut>,
    execution_gaps: execution_gaps::ExecutionGaps,
    paper_mark: Option<paper_margin::ReaderMark>,
    paper_stop_witness: Option<Json>,
    execution_book_sources: BTreeMap<InstrumentId,(u64,Instant)>,
    execution_prices: ExecutionPriceCache,
    last_cut_seq: u64,
    /// Per-source last accepted cut sequence (typed relay keeps source continuity).
    last_cut_seq_by_scope: BTreeMap<String, u64>,
    /// Per-source last accepted exact cut reference (the real boundary typed frames and
    /// history use; never a fabricated cut).
    last_cut_ref_by_scope: BTreeMap<String, myrmeon_core::event::ExactCutRef>,
    /// Data-authorized public market sources for this lane.
    authorized_sources: Vec<MarketSource>,
    /// Reader-declared capability/binding facts, keyed by reader session.
    reader_sources: BTreeMap<u64, ReaderSource>,
    /// Alias -> declared binding across all announced readers (delivery matching).
    source_bindings: BTreeMap<String, BTreeMap<InstrumentId, SourceBinding>>,
    market_stats: MarketStats,
    reader_ingress: Arc<ReaderIngressMetrics>,
    economic_publisher: Option<crate::economic_checkpoint::Publisher>,
    authority: AuthorityClockHandle,
    timeline: TimelineId,
    /// The single trusted producer-side P/R/D + retained raw-copy owner of this economic
    /// stream. Produced events enter only here; only a validated ACK releases raw copies.
    journal: JournalOutbox,
    /// Transport commands to the independent Journal socket thread.
    journal_tx: mpsc::SyncSender<JournalWire>,
    /// Last sequence in the single outstanding append. P can advance independently.
    journal_awaiting_ack: Option<u64>,
    /// The Journal contract is fail-closed (transport/session/ACK fault): new risk is refused,
    /// already-retained raw copies are kept and retransmitted.
    journal_blocked: bool,
    local_risk: risk_dispatch::LocalRisk,
    /// Produced events the bounded retained outbox refused (a real resource fault). They are
    /// NOT retained raw copies (`P` did not advance); they are retried after an ACK frees
    /// capacity. The admission reserve keeps this path unreachable in normal operation.
    journal_deferred: Vec<Vec<DomainEvent>>,
    journal_invalid_batch: bool,
    /// A proven divergence survives every reconnect of this writer. Clearing it
    /// requires cold, verified recovery. No ACK can repair a disputed interior row.
    journal_integrity_fault: Option<&'static str>,
    /// Earliest instant the next ACK-driven retransmission attempt may run (never hot-loop).
    journal_retry_after: Option<Instant>,
    /// Rejected ACK frames by stable code; a rejected ACK never moves a watermark.
    journal_ack_rejections: BTreeMap<&'static str, u64>,
    /// The only send-capable component. Owned here so STOP/recovery transitions are
    /// linearised on the same service thread that owns the Economic Core.
    gateway: gateway::GatewayWriter,
    /// Independent venue market-publication writer (owns the venue adapter). The service
    /// event loop never performs venue I/O; it only enqueues immutable market snapshots.
    venue_market: Option<VenueMarketWriter>,
    /// Management STOP gate: the Gateway lane is closed and proposals are refused.
    /// Clearly distinct from a durable, replayed `STOP_EFFECTIVE` economic fact.
    stopped: bool,
    send_control: &'static str,
    /// Per-strategy management STOP set. A strategy tag here cannot get new orders
    /// approved or sent, while other strategies on the same account keep trading.
    stopped_strategies: BTreeSet<StrategyId>,
    scoped_stops: ScopedStops,
    gateway_reconciled_prefix: Option<u64>,
    gateway_disconnected: bool,
    historical_read_pending: bool,
    backpressure: bool,
    next_session: u64,
    start_mono: i64,
    start_wall: i64,
    logical_horizon: i64,
    pending_events: usize,
    admission_rejects: BTreeMap<String, u64>,
    // Count actual decisions separately from admission errors and wire attempts.
    decision_refusals: DecisionRefusals,
    last_status_write: std::time::Instant,
    economic_restore_complete: bool,
    restore: RestoreState,
    trace: Option<ServiceTrace>,
    max_book_age_ns: Option<i64>,
    run_id: String,
    writer_instance_id: String,
}

// Valuation is an owner-side risk check. A newer book received while a
// decision was in flight may reprice inventory, never the decision itself.
fn valuation_time(cut: &myrmeon_core::event::ExactCutRef, timeline: &TimelineId, horizon: i64, observed: i64) -> Option<i64> {
    // A venue clock ahead of us can expire a quote, never publish it early.
    let expiry_clock = horizon.max(observed);
    (&cut.logical_time.timeline_id == timeline && cut.logical_time.ticks_ns <= observed
        && cut.available_at_ns <= observed && expiry_clock <= cut.original_deadline_ns)
        .then_some(expiry_clock)
}

// Only the active writer records a span of accepted NoOrder decisions.
// A gap, a financial change or a new writer requires the current revision.
fn review_revision_current(reviewed: u64, current: u64, idle: Option<(u64, u64)>) -> bool {
    reviewed == current || idle.is_some_and(|(from, end)| end == current && (from..end).contains(&reviewed))
}

impl Runtime {
    fn risk_time(&self, cut: &myrmeon_core::event::ExactCutRef, mono: i64) -> Option<i64> {
        let observed = self.start_wall.saturating_add(mono.saturating_sub(self.start_mono));
        valuation_time(cut, &self.timeline, self.logical_horizon, observed)
    }

    fn projected_ticks(&self, at: &MonoTime) -> i64 {
        let observed=self.start_wall.saturating_add(at.ticks_ns.saturating_sub(self.start_mono));
        self.logical_horizon.max(observed)
    }

    /// The domain sees financial facts in its single-writer order; venue occurrence
    /// and the actual writer/receipt monotonic stamps remain in the event envelope.
    fn visible_time(&mut self, at:&MonoTime, venue:Option<&LogicalTime>)->LogicalTime {
        self.logical_horizon=self.projected_ticks(at);
        if let Some(t)=venue.filter(|t|t.timeline_id==self.timeline) {self.logical_horizon=self.logical_horizon.max(t.ticks_ns);}
        LogicalTime::new(self.timeline.clone(),self.logical_horizon)
    }
    fn admit_scoped(&mut self, session: &AuthenticatedSession, proposal: &DecisionProposal, logical: &LogicalTime, mono: &MonoTime, reference: &BTreeMap<InstrumentId, Price>, books: &BTreeMap<InstrumentId, MarketCut>, deadline:Option<i64>) -> Result<DomainAdmission> {
        if let Some(prior) = self.core().decision(&proposal.decision_key.as_string()) {
            if proposal.auth_generation == self.core().auth_generation()
                && prior.payload_digest != proposal.payload_digest()
            {
                // The authenticated original owns an identity conflict. A
                // legacy decision without an owner cannot be narrowed safely.
                self.domains.route_authenticated(session, proposal)?;
                self.gateway.review_placements(|order, _| prior.strategy.as_ref()
                    .is_some_and(|id| id != &order.strategy_instance));
            }
        }
        order_isolation::update(self, |rt|
            rt.admit_order_turn(session, proposal, logical, mono, reference, books, deadline))
    }

    fn admit_order_turn(&mut self, session: &AuthenticatedSession, proposal: &DecisionProposal, logical: &LogicalTime, mono: &MonoTime, reference: &BTreeMap<InstrumentId, Price>, books: &BTreeMap<InstrumentId, MarketCut>, deadline:Option<i64>) -> Result<DomainAdmission> {
        // Authenticate before spending a private exit attempt. Ordinary traffic
        // still uses the original single routing pass.
        let exit = if self.protection.reducing(&proposal.strategy_instance) {
            self.domains.route_authenticated(session,proposal)?;
            true
        } else { false };
        let denied = self.protection.deny(self.core(),proposal, mono);
        if denied || (exit && !operator::attempt(self,proposal,logical,mono)?) {
            let risk_domain=self.domains.route_authenticated(session,proposal)?;
            let detail = if denied { self.protection.restriction(proposal,mono) } else { "EXIT_POLICY_BLOCKED" };
            let admission=self.domains.core_mut(&risk_domain).ok_or(EconError::NotFound{what:"risk domain"})?
                .record_rejection(proposal,"RISK_RESTRICTED",detail,logical,mono)?;
            return Ok(DomainAdmission {risk_domain,admission});
        }
        let deadline = if exit && proposal.actions.iter().any(Action::is_placement) {
            operator::limit_deadline(self,&proposal.strategy_instance,mono,deadline)?
        } else { deadline };
        let staged = if exit { exit_journal::Staged::prepare(self,proposal)? } else { None };
        if self.groups.is_empty() {
            let result = self.domains.admit_authenticated_books(session,proposal,logical,mono,reference,books,deadline)?;
            exit_journal::Staged::commit(staged,self,&result,logical,mono)?;
            return Ok(result);
        }
        let domain = self.domains.route_authenticated(session,proposal)?;
        let intents = self.domains.cross_domain_intents(&domain,proposal)?;
        let relevant: Vec<_> = self.groups.iter().filter(|group|
            group.rules.iter().any(|rule| intents.iter().any(|intent| SharedBehaviorOwner::rule_applies(rule,&domain,intent)))).collect();
        // All lanes acquire only applicable Parent groups, in the same sorted group order.
        // The protected turn consists solely of kernel validation and in-memory installation.
        let mut prepared = Vec::new();
        for group in relevant {
            let mut state = group.shared.lock().map_err(|_|EconError::Conflict{what:"Parent group owner unavailable"})?;
            if !state.pending.is_empty() { return Err(EconError::Conflict{what:"Parent group occupancy requires reconciliation"}); }
            match state.owner.prepare(&domain,&intents) {
                Ok(plan) => prepared.push((state,plan)),
                Err(err) => {
                    let admission = self.domains.core_mut(&domain).ok_or(EconError::NotFound{what:"risk domain"})?
                        .record_rejection(proposal,"BEHAVIOR_CONFLICT",&err.to_string(),logical,mono)?;
                    return Ok(DomainAdmission{risk_domain:domain,admission});
                }
            }
        }
        let result = self.domains.admit_authenticated_books(session,proposal,logical,mono,reference,books,deadline)?;
        if result.admission.installed && result.admission.receipt.disposition == Disposition::Accepted {
            for (state,plan) in &mut prepared {
                state.owner.commit(&plan);
            }
        }
        drop(prepared);
        exit_journal::Staged::commit(staged,self,&result,logical,mono)?;
        Ok(result)
    }

    fn observe_scoped_responsibility(&mut self, order: myrmeon_core::ids::LogicalOrderId) {
        if let Some(strategy) = self.core().order(&order).map(|row| row.strategy.clone()) {
            lifecycle::release_settled_inputs(self, &strategy);
        }
        if self.groups.is_empty() {return;}
        if let Some((intent,held))=self.core().order_behavior_claim(order) {
            for group in &self.groups {
                if group.rules.iter().any(|r|(r.rule.kind == myrmeon_core::coordination::RuleKind::InFlightExclusive || r.rule.release_when_settled) && SharedBehaviorOwner::rule_applies(r,&self.risk_domain,&intent)) {
                    if let Ok(mut state)=group.shared.lock() {state.owner.observe_order(&self.risk_domain,&intent,held);}
                }
            }
        }
        if let Some(claims)=self.core().order_position_claims(order) {
            for group in &self.groups {
                if group.rules.iter().any(|r|r.rule.kind==myrmeon_core::coordination::RuleKind::PositionExclusive &&
                    SharedBehaviorOwner::rule_applies(r,&self.risk_domain,&claims[0].0)) {
                    if let Ok(mut state)=group.shared.lock() {state.owner.observe_positions(&self.risk_domain,&claims);}
                }
            }
        }
    }

    fn core(&self) -> &EconomicCore {
        self.domains
            .core(&self.risk_domain)
            .expect("installed economic lane")
    }

    #[cfg(test)]
    fn apply_venue_report(&mut self, domain: &RiskDomainId, report: &VenueReport,
        logical: &LogicalTime, mono: &MonoTime) -> Result<()> {
        // Direct fixture calls have no counted delivery.
        self.gateway.invalidate_placement_proofs();
        self.apply_fenced_report(domain, report, logical, mono)
    }

    fn apply_fenced_report(&mut self, domain: &RiskDomainId, report: &VenueReport,
        logical: &LogicalTime, mono: &MonoTime) -> Result<()> {
        #[cfg(all(test, feature = "paper-fee-fixtures"))]
        if crate::recovery::paper_first_adapter::deferred(report) {
            return self.domains.apply_paper_buy_awaiting_fee(domain, report, logical, mono);
        }
        if self.config.split_buy_fee && report.kind == myrmeon_core::event::VenueReportKind::Filled
            && report.fee.is_positive()
            && self.domains.core(domain).and_then(|core| core.order_by_client_id(&report.client_order_id))
                .is_some_and(|order| order.side == myrmeon_core::ids::Side::Buy && Cash::from(report.qty) < order.qty)
        {
            return self.domains.apply_split_paper_buy(domain, report, logical, mono);
        }
        self.domains.apply_report(domain, report, logical, mono)
    }

    // Unrestricted economic changes can touch grants, transfers or risk
    // controls. Local order input uses order_isolation::update instead.
    fn core_mut(&mut self) -> &mut EconomicCore {
        self.gateway.invalidate_placement_proofs();
        self.domains
            .core_mut(&self.risk_domain)
            .expect("installed economic lane")
    }

    // For observer records only, after publishing the applicable veto in
    // the writer gate. Journaling that veto must not widen its scope. A
    // recording failure still invalidates all outstanding placement cuts.
    fn record_fenced_observation(&mut self, scope: &str, expected: u64,
        reason: &str, value: Json) -> Result<u64> {
        self.record_observation_as(scope, expected, "account-observer", reason, value)
    }

    fn record_observation_as(&mut self, scope: &str, expected: u64,
        actor: &str, reason: &str, value: Json) -> Result<u64> {
        let mono = self.authority.now();
        let logical = self.visible_time(&mono, None);
        self.gateway.invalidate_independent_spot();
        let result = self.domains.core_mut(&self.risk_domain).expect("installed economic lane")
            .change_risk(scope, expected, actor, reason, None, value, &logical, &mono);
        if result.is_err() {
            self.gateway.invalidate_placement_proofs();
        }
        result
    }
}

fn send_to(session: &Session, value: &Json) -> bool {
    session.writer.send_control(value)
}

fn send_to_id(sessions: &BTreeMap<u64, Session>, id: u64, value: &Json) -> bool {
    sessions.get(&id).map(|s| send_to(s, value)).unwrap_or(false)
}

fn writer_status(runtime: &Runtime) -> Json {
    let metrics = runtime.core().metrics();
    let status = protocol::status_report(
        runtime.config.mode.as_str(),
        runtime.stopped || runtime.core().is_stopped(),
        metrics.seq,
        metrics.financial_revision,
        metrics.open_orders,
        metrics.fills,
        runtime.journal.received_prefix(),
        runtime.journal.durable_prefix(),
        runtime.gateway.sent_count(),
    )
    .set("last_cut_sequence", Json::int(runtime.last_cut_seq as i64))
    .set("archived_orders", Json::int(runtime.core().archived_order_count() as i64))
    .set("historical_order_read_pending", Json::Bool(runtime.historical_read_pending))
    .set("backpressure", Json::Bool(runtime.historical_read_pending || runtime.backpressure || runtime.gateway_disconnected || journal_admission_blocked(runtime)))

    .set("pending_events", Json::int(runtime.journal.pending_events() as i64))
    .set("journal", journal_status(runtime))
    .set(if client_session::native::enabled(&runtime.config) { "native_client_ids" } else { "paper_client_ids" }, client_session::status(runtime))
    .set(
        "journal_backpressure",
        Json::Bool(journal_admission_blocked(runtime)),
    )
    .set("stop_reason", runtime.shutdown.effective_reason(runtime).map_or(Json::Null, Json::str))
    .set("economic_stop_reason", runtime.core().stop_reason().map_or(Json::Null, Json::str))
    .set("risk_domain", Json::str(runtime.config.risk_domain.clone()))
    .set("economic_stop_sequence", runtime.core().stop_sequence()
        .filter(|_| runtime.core().is_stopped() && runtime.shutdown.effective_reason(runtime) == runtime.core().stop_reason())
        .map(|seq| Json::int(seq as i64)).unwrap_or(Json::Null))
    .set("writer_instance_id", Json::str(runtime.writer_instance_id.clone()))
    .set("scope", Json::str(runtime.config.scope.as_str().to_string()))
    .set(
        "economic_restore_complete",
        Json::Bool(runtime.economic_restore_complete),
    )
    .set("recovery_correction_end", Json::int(runtime.restore.correction_end as i64))
    .set("reconciled_in_memory", Json::Bool(runtime.restore.reconciled_in_memory))
    .set("restore_reason", Json::str(runtime.restore.reason.clone()))
    .set("restore_epoch", Json::int(runtime.restore.epoch as i64))
    // Existing readers use the top-level durable_prefix for the restore cut.
    .set("restore_durable_prefix", Json::int(runtime.restore.durable_prefix as i64))
    .set("live_durable_prefix", Json::int(runtime.journal.durable_prefix() as i64))
    .set(
        "durable_prefix",
        Json::int(runtime.restore.durable_prefix as i64),
    )
    .set(
        "auth_generation",
        Json::int(runtime.core().auth_generation() as i64),
    )
    .set(
        "gateway_auth_generation",
        Json::int(runtime.gateway.auth_generation() as i64),
    )
    .set("send_control", Json::str(runtime.send_control))
        .set("gateway_stopped", Json::Bool(runtime.gateway.is_stopped()))
    .set(
        "gateway_claimed",
        Json::int(runtime.gateway.claimed_count() as i64),
    )
    .set("boot_namespace", Json::str(runtime.authority.now().boot_namespace))
    .set("account_id", Json::str(&runtime.config.account))
    .set("pid", Json::int(std::process::id() as i64))
    .set("writer_epoch", Json::int(runtime.journal.epoch() as i64))
    .set("consumed_single_strategy", runtime.config.single_contract.as_ref()
        .filter(|_| runtime.single_execution.as_ref().is_some_and(|s| s.receipt.is_some()))
        .map_or(Json::Null, |contract| Json::str(contract.strategy.as_str())))
    .set("stopped_strategies", Json::array(runtime.stopped_strategies.iter()
        .map(|strategy| Json::str(strategy.as_str())).collect()))
    .set("stop_durability", runtime.stop_durability.map_or(Json::Null, Json::Bool))
    .set("effective_stop_command_id", runtime.shutdown.effective_id(runtime).map_or(Json::Null, Json::str))
    .set("journal_stop_durable", Json::Bool(shutdown::stop_durable(runtime)))
    .set("gateway_in_flight", Json::int(runtime.gateway.in_flight_count() as i64))
    .set("gateway_attempted", Json::int(runtime.gateway.attempted_count() as i64))
    .set("gateway_not_sent", Json::array(runtime.gateway.not_sent_counts().into_iter()
        .map(|(reason,count)| Json::object().set("reason",Json::str(reason)).set("count",Json::int(count as i64))).collect()))
    .set("scoped_worker_ready", Json::Bool(capital::restart::any(runtime)))
    .set("gateway_disconnected", Json::Bool(runtime.gateway_disconnected))
    .set("core_pending_events", Json::int(runtime.core().pending_event_count() as i64))
    .set("journal_deferred_batches", Json::int(runtime.journal_deferred.len() as i64))
    .set("shutdown", runtime.shutdown.status(runtime));
    runtime.restore.with_proof(recovery_review::project(runtime, status))
}

fn write_status(runtime: &Runtime) {
    let status = writer_status(runtime)
    .set(
        "recovery_approval_file",
        match &runtime.config.recovery_approval_file {
            Some(path) => Json::str(path.to_string_lossy().to_string()),
            None => Json::Null,
        },
    )
    .set("worker_durability", worker_durability_status(runtime))
    .set("final_stops", final_stop_status(runtime))
    .set("durable_fences", Json::array(runtime.durable_fences.iter()
        .map(|(strategy, reason)| Json::object()
            .set("strategy", Json::str(strategy.as_str().to_string()))
            .set("reason", Json::str(*reason))
            .set("recovery_required", Json::Bool(true)))
        .collect()));
    let status = if runtime.capital_owner.is_some() {
        status.set("capital_workers", capital::worker_status(runtime))
    } else { status };
    #[cfg(feature = "interval")]
    #[cfg(feature="polymarket-native")]
    let status=if let Some(state)=&runtime.rolling {
        status.set("controlled_discovery_waiting",Json::Bool(state.awaiting))
    }else{status};
    #[cfg(feature="interval")]
    let status = if let Some(balance)=runtime.interval_paper.as_ref().and_then(|p|p.controlled_balance(runtime.core())) {
        status.set("controlled_series_balance",balance)
    } else {status};
    let status = attach_observability(runtime, status);
    runtime.diagnostics.post(Diagnostic::Snapshot(runtime.config.status_file.clone(),status));
}

/// R9 02a/02b: per-installation Service-side durable-watermark observability. All counter
/// families are separate: Worker pipeline counters (dirty/freeze/selected/encoded/
/// file_committed) are relayed as received in the verified ACK; Service-side counters
/// count ACK handling, verification, watermark advances and suffix persistence.
fn worker_durability_status(runtime: &Runtime) -> Json {
    let installations = Json::array(
        runtime
            .durable_workers
            .values()
            .filter_map(|supervisor| supervisor.lock().ok().map(|supervisor| supervisor.status_json()))
            .collect(),
    );
    Json::object()
        .set("installations", installations)
        .set("count", Json::int(runtime.durable_workers.len() as i64))
}

fn final_stop_status(runtime: &Runtime) -> Json {
    let states = Json::array(
        runtime
            .final_stops
            .values()
            .map(|state| {
                let final_verified = state
                    .supervisor
                    .lock()
                    .map(|supervisor| supervisor.final_checkpoint.is_some())
                    .unwrap_or(false);
                final_stop_states_json(state, final_verified)
            })
            .collect(),
    );
    Json::object().set("states", states)
}

/// Add the market dispatch / channel / per-session backlog observability surface used by
/// the status file and the STATUS_REPORT control reply.
fn gateway_state(rt: &Runtime) -> &'static str {
    if rt.backpressure { "FAULT_BLOCKED" }
    else if rt.gateway_reconciled_prefix.is_some() { "AWAITING_RECOVERY_DURABILITY" }
    else if rt.gateway_disconnected { "RECONCILING" }
    else if rt.config.binance.is_some() || rt.config.polymarket.is_some() { "REQUEST_SCOPED" }
    else { "CONNECTED" }
}

fn attach_observability(runtime: &Runtime, status: Json) -> Json {
    let status = status.set("responsibilities",responsibility::view(runtime,None,runtime.stop_durability)).set("gateway_transport", Json::str(gateway_state(runtime)))
        .set("restart_recovery_configured", Json::Bool(runtime.config.recovery.is_some()));
    let status = if runtime.config.product == Product::Perpetual {
        status.set("perp_position_mode", Json::str(if runtime.config.perp_hedge_mode { "HEDGE" } else { "ONE_WAY" }))
    } else {
        status
    };
    let status = paper_margin::qualify(runtime, status);
    let status = status.set("financial_reconciliation",runtime.core().financial_reconciliation_view())
        .set("unresolved_settlement", Json::Bool(runtime.core().has_unresolved_settlement()
            || runtime.core().has_pending_prediction_redemptions()))
        .set("margin_execution_disabled_reason",if runtime.margin_read_only {Json::str(SHARED_MARGIN_READ_ONLY)} else {Json::Null});
    let sessions = Json::array(
        runtime
            .sessions
            .values()
            .map(|session| {
                session
                    .writer
                    .backlog()
                    .set("session", Json::int(session.id as i64))
                    .set("role", Json::str(session.role.as_str()))
                    .set(
                        "strategy",
                        match &session.strategy {
                            Some(strategy) => Json::str(strategy.as_str()),
                            None => Json::Null,
                        },
                    )
                    .set(
                        "subscribed_channels",
                        Json::array(
                            session
                                .subscription_channels
                                .iter()
                                .map(|channel| Json::str(channel.as_str()))
                                .collect(),
                        ),
                    )
                    .set(
                        "subscribed_aliases",
                        Json::array(
                            session
                                .subscription_aliases
                                .iter()
                                .map(|alias| Json::str(alias.clone()))
                                .collect(),
                        ),
                    )
            })
            .collect(),
    );
    status
        .set("diagnostic_write_errors",Json::int(runtime.diagnostics.failed.load(Ordering::Relaxed) as i64))
        .set("diagnostic_pending",Json::int(runtime.diagnostics.pending.load(Ordering::Relaxed) as i64))
        .set("sessions", sessions)
        .set("venue_market", runtime.venue_market.as_ref().map(VenueMarketWriter::status_json)
            .unwrap_or_else(|| Json::object().set("writer", Json::str("external-native-market"))))
        .set(
            "trace",
            match runtime.trace.as_ref() {
                Some(trace) => trace.status_json(),
                None => Json::object().set("enabled", Json::Bool(false)),
            },
        )
        .set(
            "market",
            Json::object()
                .set(
                    "authorized_sources",
                    Json::array(
                        runtime
                            .authorized_sources
                            .iter()
                            .map(MarketSource::to_json)
                            .collect(),
                    ),
                )
                .set(
                    "readers",
                    Json::array(
                        runtime
                            .reader_sources
                            .values()
                            .map(|reader| reader.to_json(Some(runtime)))
                            .collect(),
                    ),
                )
                .set(
                    "declared_sources",
                    Json::array(
                        runtime
                            .source_bindings
                            .values()
                            .flat_map(|routes| routes.values())
                            .map(SourceBinding::to_json)
                            .collect(),
                    ),
                )
                .set(
                    "cuts_received",
                    Json::int(runtime.market_stats.cuts_received as i64),
                )
                .set(
                    "typed_frames_received",
                    Json::int(runtime.market_stats.typed_frames_received as i64),
                )
                .set(
                    "typed_events_received",
                    Json::int(runtime.market_stats.typed_events_received as i64),
                )
                .set(
                    "dispatched_frames",
                    Json::int(runtime.market_stats.dispatched_frames as i64),
                )
                .set(
                    "dispatched_events",
                    Json::int(runtime.market_stats.dispatched_events as i64),
                )
                .set(
                    "undispatched_events",
                    Json::int(runtime.market_stats.undispatched_events as i64),
                )
                .set(
                    "gap_events",
                    Json::int(runtime.market_stats.gap_events as i64),
                )
                .set(
                    "duplicate_events",
                    Json::int(runtime.market_stats.duplicate_events as i64),
                ),
        )
        .set("reader_ingress", runtime.reader_ingress.status())
        .set("economic_checkpoint_publisher", runtime.economic_publisher.as_ref()
            .map_or(Json::Null, crate::economic_checkpoint::Publisher::status))
        // I05: real execution lanes, their independent progress and the (optional) serial
        // cross-domain coordination report.
        .set("domains", lane_status_json(runtime))
}

fn visible_mark(runtime: &Runtime, session: &Session, now: i64) -> Option<myrmeon_core::fixed::Price> {
    let (reader, price, visible, freshness) = session.economic_mark.get()?;
    (runtime.reader_sources.contains_key(&reader)
        && (0..=freshness).contains(&now.checked_sub(visible)?)).then_some(price)
}

fn account_view_for(runtime: &Runtime, mark: Option<myrmeon_core::fixed::Price>, economic: bool, strategy: &StrategyId, execution: Option<&InstrumentId>) -> Json {
    let quote = AssetId::new(runtime.config.quote.clone()).ok();
    let base = execution.and_then(|i| runtime.core().instrument_base(i)).cloned();
    let position = execution.and_then(|i| runtime.core().strategy_position(strategy, i));
    let book = runtime.core().ledger().strategy(strategy);
    let cash_free = runtime.core().order_cash_capacity(strategy).unwrap_or(Cash::ZERO);
    let base_free = base
        .as_ref()
        .and_then(|asset| book.map(|b| b.assets.balance(asset).free))
        .unwrap_or(Cash::ZERO);
    let mut view = protocol::account_view(cash_free, base_free, position.map_or(Cash::ZERO, |(settled, _)| settled),
        runtime.core().financial_revision(), runtime.core().auth_generation());
    if position.is_none() { view = view.set("position", Json::Null); }
    if economic {
        let values = execution.zip(quote.as_ref()).zip(position).and_then(|((i,q),p)|
            myrmeon_core::strategy::EconomicInputs::capture(runtime.core(), strategy, i, q, p)
                .map(|v| v.marked(runtime.core(),strategy,i,q,p.0,mark)));
        view = view.set("economic", values.map_or(Json::Null, |x| {
            let row = x.json();
            if operator::exit_requested(runtime, strategy) { row.set("EXIT_REQUESTED",Json::str("1")) } else { row }
        }));
    }
    view.set("projected_position", position.and_then(|(_, projected)| projected)
        .map_or(Json::Null, |q| Json::str(q.to_canonical())))
}

fn market_workers(runtime: &Runtime) -> impl Iterator<Item = (&StrategyId, &Session, bool)> {
    runtime.worker_by_strategy.iter().filter_map(|(strategy, id)|
        runtime.sessions.get(id).filter(|session| !session.clean_restore_only
            && !capital::restart::waiting(runtime, strategy)).map(|session| (strategy, session, true)))
        .chain(lifecycle::offline_workers(runtime).map(|(strategy, session)| (strategy, session, false)))
        .chain(capital::offline_workers(runtime).map(|(strategy, session)| (strategy, session, false)))
}

/// Pin the authorized execution market at dispatch. This is independent of the
/// calculation source. A late event cannot use a book which appeared in its future.
fn dispatch_execution_book<'a>(runtime: &'a Runtime, session: &Session, time: &LogicalTime) -> Option<&'a MarketCut> {
    session.execution_instrument.as_ref().and_then(|symbol|runtime.execution_books.get(symbol))
        .filter(|book| protocol::execution_cut_visible_at(&book.cut_ref, time))
}

fn attach_execution_book(runtime: &Runtime, session: &Session, message: Json, time: &LogicalTime, available: i64) -> Json {
    let observation = LogicalTime::new(time.timeline_id.clone(), time.ticks_ns.max(available));
    match dispatch_execution_book(runtime, session, &observation).filter(|book|
        book.cut_ref.logical_time.ticks_ns <= time.ticks_ns && book.cut_ref.available_at_ns <= available) {
        Some(book) => message.set("execution_book",book.to_json()).set("execution_product",Json::str(runtime.config.product.as_str())),
        None => message,
    }
}

/// Whether one declared subscription binding is exactly the fact an event carries.
fn subscription_matches_event(binding: &SourceBinding, event: &NormalizedMarketEvent) -> bool {
    binding.alias == event.binding.alias
        && (binding.channel != ChannelKind::Custom || binding.authorized_scope == event.binding.authorized_scope)
        && binding.channel == event.kind
        && binding.venue == event.binding.venue
        && binding.product == event.binding.product
        && binding.instrument == event.binding.instrument
        && binding.schema_version == event.binding.schema_version
}

/// Both bindings must belong to the publishing Reader before the image is relayed.
fn subscription_matches_repair_image(
    binding: &SourceBinding,
    event: &NormalizedMarketEvent,
    reader_bindings: &[SourceBinding],
) -> bool {
    crate::worker::book_repair_image(binding, event)
        && reader_bindings.iter().any(|source| {
            subscription_matches_event(source, event)
                && source.authorized_scope == event.binding.authorized_scope
        })
        && reader_bindings.iter().any(|source| {
            source.alias == binding.alias
                && source.channel == binding.channel
                && source.authorized_scope == binding.authorized_scope
                && source.venue == binding.venue
                && source.product == binding.product
                && source.instrument == binding.instrument
                && source.schema_version == binding.schema_version
        })
}

/// Whether the cut's source is one this session declared a book-transport channel for.
fn session_subscribes_cut(session: &Session, cut: &MarketCut) -> bool {
    if session.subscriptions.is_empty() {
        // Legacy engine: the historical cut-only transport is its declared input.
        return true;
    }
    session.subscriptions.iter().any(|binding| {
        Session::is_book_transport_channel(binding.channel)
            && binding.venue == cut.venue
            && binding.instrument == cut.instrument
    })
}

/// Broadcast one exact pinned cut to the Workers that declared a book-transport channel
/// for its source. Delivery is filtered by declared `SourceBinding` (alias/channel/
/// venue/product/instrument); typed-only subscribers are skipped here and receive their
/// channels through the dedicated typed relay frames instead.
fn broadcast_cut(
    runtime: &mut Runtime,
    reader_id: u64,
    cut: &MarketCut,
    product: Product,
    relayed: &[NormalizedMarketEvent],
    reader_utc: Option<i64>,
) {
    let (mut frames, mut events) = (0, 0);
    for (strategy, session, attached) in market_workers(runtime) {
        if session.subscriptions.is_empty() && (session.execution_instrument.as_ref() != Some(&cut.instrument) || product != runtime.config.product || cut.venue.as_str() != runtime.config.venue_name) { continue; }
        if !session.wants_cut() || !session_subscribes_cut(session, cut) || (!session.subscriptions.is_empty() && !session.subscriptions.iter().any(|b|b.venue==cut.venue && b.instrument==cut.instrument && b.product==product)) {
            continue;
        }
        let mark=if session.economic_inputs && runtime.config.product!=Product::Perpetual {
            dispatch_execution_book(runtime,session,&cut.cut_ref.logical_time)
                .filter(|b| b.cut_ref.original_deadline_ns>cut.cut_ref.logical_time.ticks_ns)
                .and_then(|b|b.bids.first()).map(|l|l.price)
        } else if session.economic_inputs {
            visible_mark(runtime,session,cut.cut_ref.logical_time.ticks_ns)
        } else {None};
        let view = account_view_for(runtime, mark, session.economic_inputs, strategy, session.execution_instrument.as_ref());
        #[cfg(test)]
        let view = paper_recovery_cuts::first_account(runtime, view);
        let mut message = protocol::market_cut(cut, Some(view)).set("source_product",Json::str(product.as_str()));
        #[cfg(feature = "interval")]
        if let Some(ready)=runtime.interval_paper.as_ref().and_then(|p|p.pair_book_ready(&cut.instrument)) {
            // Deliver observations even before registration. A delta cannot make an
            // old pre-ACK snapshot executable, and omitted flags default to false.
            message=message.set("interval_pair_book_ready",Json::Bool(ready &&
                runtime.execution_books.get(&cut.instrument).is_some_and(|b|b.cut_ref==cut.cut_ref)));
        }
        if let Some(utc) = reader_utc {
            // Diagnostic origin timestamp: lets the Worker/trace measure Reader鈫扺orker
            // delivery latency without changing any decision, quality or financial field.
            message = message.set("published_utc_ns", Json::int(utc));
        }
        if session.execution_instrument.as_ref() != Some(&cut.instrument) || product != runtime.config.product || cut.venue.as_str() != runtime.config.venue_name {
            message = attach_execution_book(runtime, session, message, &cut.cut_ref.logical_time, cut.cut_ref.available_at_ns);
        }
        let mut delivered = 0usize;
        if !relayed.is_empty() {
            // Relay subscribed facts and sibling snapshots that certify the current book.
            let filtered: Vec<Json> = relayed
                .iter()
                .filter(|event| session.matches_event(event, runtime.reader_sources.get(&reader_id)))
                .map(NormalizedMarketEvent::to_json)
                .collect();
            delivered = filtered.len();
            message = message.set("events", Json::array(filtered));
        }
        let message=if attached { message.set("order_validity",issue_deadline(runtime,session,reader_utc,Some(&cut.cut_ref),relayed,None)) } else { message };
        if session.writer.send_market(&message) {
            if attached {
                lifecycle::resume::dispatched(runtime, strategy, reader_id, Some(cut), &message);
            }
            frames += 1;
            events += delivered as u64;
        }
    }
    runtime.market_stats.dispatched_frames += frames;
    runtime.market_stats.dispatched_events += events;
}

/// Broadcast typed market facts to the Workers that declared exactly those channels.
/// Frames are enqueued into each session's independent writer FIFO and never dropped or
/// coalesced. Facts with no subscriber are reported as undispatched, never silently lost.
fn broadcast_market_events(
    runtime: &mut Runtime,
    reader_id: u64,
    events: &[NormalizedMarketEvent],
    boundary: Option<&myrmeon_core::event::ExactCutRef>,
    reader_utc: Option<i64>,
) {
    if events.is_empty() {
        return;
    }
    let (mut frames, mut dispatched) = (0, 0);
    for (strategy, session, attached) in market_workers(runtime) {
        let target: Vec<NormalizedMarketEvent> = events
            .iter()
            .filter(|event| session.matches_event(event, runtime.reader_sources.get(&reader_id)))
            .cloned()
            .collect();
        if target.is_empty() {
            continue;
        }
        // Only an explicitly relayed exact boundary can select a pinned book.
        let observation = protocol::typed_observation_time(&target);
        let execution = observation.as_ref().and_then(|time| dispatch_execution_book(runtime, session, time));
        let mark=if !session.economic_inputs {None}
            else if runtime.config.product==Product::Perpetual {
                for e in &target {
                    if Some(&e.binding.instrument) != session.execution_instrument.as_ref()
                        || e.binding.venue.as_str() != runtime.config.venue_name
                        || e.binding.product != Product::Perpetual || e.kind != ChannelKind::PerpMark {
                        continue;
                    }
                    session.economic_mark.set(match e.payload {
                        myrmeon_core::market::MarketPayload::PerpMark{price}
                            if e.continuity.status == myrmeon_core::market::QualityStatus::Complete
                                && price.is_positive() && e.logical_time.timeline_id == runtime.timeline =>
                            session.subscriptions.iter().find(|b| subscription_matches_event(b,e)
                                && b.authorized_scope == e.binding.authorized_scope)
                                .map(|b| (reader_id,price,e.available_at_ns,b.freshness_ns.min(e.binding.freshness_ns))),
                        _ => None,
                    });
                }
                observation.as_ref().and_then(|t| visible_mark(runtime,session,t.ticks_ns))
            }else{execution.filter(|b|observation.as_ref().is_some_and(|t|b.cut_ref.original_deadline_ns>t.ticks_ns))
                .and_then(|b|b.bids.first()).map(|l|l.price)};
        let view = account_view_for(runtime,mark,session.economic_inputs,strategy,session.execution_instrument.as_ref());
        let mut message = protocol::market_event(&target, boundary, Some(view));
        if let Some(book) = execution {
            message = message.set("execution_book", book.to_json())
                .set("execution_product", Json::str(runtime.config.product.as_str()));
        }
        if let Some(utc) = reader_utc {
            message = message.set("published_utc_ns", Json::int(utc));
        }
        let message=if attached {
            message.set("order_validity", observation.as_ref().map_or(Json::Null, |time|
                issue_deadline(runtime,session,reader_utc,boundary,&target,Some((time,execution)))))
        } else { message };
        if session.writer.send_market(&message) {
            if attached {
                lifecycle::resume::dispatched(runtime, strategy, reader_id, None, &message);
            }
            frames += 1;
            dispatched += target.len() as u64;
        }
    }
    runtime.market_stats.dispatched_frames += frames;
    runtime.market_stats.dispatched_events += dispatched;
}

fn normal_cut_source_scope(cut: &MarketCut) -> String {
    format!("{}-{}", cut.venue.as_str(), cut.instrument.as_str())
}

// -----------------------------------------------------------------------------------
// JournalOutbox wiring: the single trusted retained-event / P/R/D owner
// -----------------------------------------------------------------------------------
//
// `JournalOutbox` is the only trusted owner of the producer-side watermarks and the retained
// raw copies of this economic stream. The Service loop:
//   * calls `produce(batch)` for every Core event batch (the ONLY origin of retained copies;
//     `P` advances only when the whole batch was retained);
//   * hands `append_message()` (regenerated from the outbox) to the independent socket thread;
//   * calls `apply_ack_frame(frame)` as the ONLY path that validates an ACK (stream / epoch /
//     session / causally consistent prefix / digest / no regression / no hole) and releases
//     the exact `D+1..=new_D` raw copies;
//   * updates the service-visible R/D/pending/credit/backpressure only from that result.
// R is session receive progress and never releases a raw copy; only a PostgreSQL-verified D
// does. There is no parallel `acked = max(..)` / `outbox.retain(..)` path.

/// Retained-event slots always kept free for already-existing financial responsibility
/// (fills/terminal/cancel/control facts). Capacity/lag protection therefore limits NEW risk
/// only and never spends the reserved obligation space on new decisions.
const JOURNAL_NEW_RISK_RESERVE: usize = 1024;

fn journal_headroom(runtime: &Runtime) -> usize {
    runtime.journal.remaining_capacity()
        .saturating_sub(JOURNAL_NEW_RISK_RESERVE)
        .saturating_sub(runtime.core().pending_event_count())
}

/// A new decision needs its own receipt plus one OrderInstalled per placement.
/// No Journal round trip is required when this whole batch fits.
fn journal_admission_denial(runtime: &Runtime, placements: usize) -> Option<&'static str> {
    if let Some(reason) = runtime.journal_integrity_fault {
        Some(reason)
    } else if runtime.journal_invalid_batch {
        Some("INVALID_BATCH")
    } else if !runtime.journal_deferred.is_empty() {
        Some("DEFERRED_EVENTS")
    } else if runtime.journal.session_id().is_none() {
        Some("NO_SESSION")
    } else if runtime.journal_blocked {
        Some("JOURNAL_FAULT")
    } else if journal_headroom(runtime) <= placements {
        Some("INSUFFICIENT_HEADROOM")
    } else {
        None
    }
}

fn journal_status(runtime: &Runtime) -> Json {
    let journal = &runtime.journal;
    let caught_up = journal.durable_prefix() == journal.produced_prefix()
        && journal.durable_prefix() == runtime.core().seq()
        && runtime.core().pending_event_count() == 0
        && runtime.journal_deferred.is_empty() && !runtime.journal_invalid_batch
        && runtime.journal_integrity_fault.is_none();
    journal.watermarks_json()
        .set("caught_up", Json::Bool(caught_up))
        .set("awaiting_ack", Json::Bool(runtime.journal_awaiting_ack.is_some()))
        .set("append_through", runtime.journal_awaiting_ack.map_or(Json::Null, |end| Json::int(end as i64)))
        .set("transport_blocked", Json::Bool(runtime.journal_blocked))
        .set("integrity_fault", runtime.journal_integrity_fault.map_or(Json::Null, Json::str))
        .set("deferred_batches", Json::int(runtime.journal_deferred.len() as i64))
        .set("reserve_events", Json::int(JOURNAL_NEW_RISK_RESERVE as i64))
        .set("headroom_events", Json::int(journal_headroom(runtime) as i64))
        .set("admission_denial", journal_admission_denial(runtime, 0).map_or(Json::Null, Json::str))
        .set("placement_denial", journal_admission_denial(runtime, 1).map_or(Json::Null, Json::str))
}

/// True when the trusted Journal contract refuses NEW financial risk: transport/ACK fault, a
/// full retained bound, or produced events the bounded outbox could not retain yet.
/// Already-retained raw copies are unaffected and continue to be retransmitted.
fn journal_admission_blocked(runtime: &Runtime) -> bool {
    journal_admission_denial(runtime, 0).is_some()
}

fn sync_journal(runtime: &mut Runtime, events: Vec<DomainEvent>) {
    if events.is_empty() {
        return;
    }
    journal_produce(runtime, events);
    journal_retry_tick(runtime);
}

/// The ONLY origin of retained raw copies. On success `P` advanced by the retained batch
/// count; on a limit/identity refusal the outbox is unchanged (no partial batch) and the
/// batch is kept for a retry after a validated ACK frees capacity.
fn journal_produce(runtime: &mut Runtime, events: Vec<DomainEvent>) {
    if !runtime.journal_deferred.is_empty() || events.len() > runtime.journal.remaining_capacity() {
        runtime.journal_deferred.push(events);
        return;
    }
    match runtime.journal.produce(&events) {
        Ok(retained) => {
            runtime.pending_events = runtime.journal.pending_events();
            debug_assert_eq!(retained, events.len());
        }
        Err(error) => {
            runtime.journal_invalid_batch = true;
            runtime.journal_blocked = true;
            runtime.diagnostics.append(runtime.config.status_file.with_extension("install-errors.log"),
                &Json::object()
                    .set("kind", Json::str("JOURNAL_PRODUCE_REFUSED"))
                    .set("error", Json::str(error.to_string()))
                    .set("events", Json::int(events.len() as i64))
                    .set(
                        "journal",
                        runtime.journal.watermarks_json(),
                    ),
            );
            runtime.journal_deferred.push(events);
        }
    }
}

/// Retry produced batches the trusted outbox could not retain while full. They are not part
/// of the retained raw prefix (`P` did not advance) and are retried on maintenance/ACK.
fn journal_flush_deferred(runtime: &mut Runtime) {
    while !runtime.journal_invalid_batch && !runtime.journal_deferred.is_empty() {
        let batch = &mut runtime.journal_deferred[0];
        let count = batch.len().min(runtime.journal.remaining_capacity());
        if count == 0 { break; }
        match runtime.journal.produce(&batch[..count]) {
            Ok(_) => {
                if count == batch.len() { runtime.journal_deferred.remove(0); }
                else { batch.drain(..count); }
                runtime.pending_events = runtime.journal.pending_events();
            }
            Err(error) => {
                runtime.journal_invalid_batch = true;
                runtime.journal_blocked = true;
                runtime.diagnostics.append(runtime.config.status_file.with_extension("install-errors.log"),
                    &Json::object().set("kind", Json::str("INVALID_DEFERRED_JOURNAL_BATCH"))
                        .set("error", Json::str(error.to_string())));
            }
        }
    }
}

/// Hand the authoritative `append_message()` of the current retained prefix to the transport
/// thread. The frame is regenerated from the outbox, so a resend after a reconnect is
/// byte-identical to the retained raw copies. No ACK/watermark decision happens here.
fn journal_kick(runtime: &mut Runtime) {
    if runtime.journal_awaiting_ack.is_some() || runtime.journal_integrity_fault.is_some() {
        return;
    }
    if let Some(when) = runtime.journal_retry_after {
        if Instant::now() < when {
            return;
        }
    }
    let Some((frame, through)) = runtime.journal.append_with_end() else {
        return;
    };
    #[cfg(all(test, feature = "paper-fee-fixtures"))]
    let Some((frame, through)) = paper_recovery_cuts::first_fee_frame(runtime, frame, through) else {
        return;
    };
    match runtime.journal_tx.try_send(JournalWire::Append(frame)) {
        Ok(()) => {
            runtime.journal_awaiting_ack = Some(through);
            runtime.journal_wait_since.get_or_insert_with(Instant::now);
        }
        // Bounded transport queue full (the Journal cannot keep up): stop accepting new risk
        // but never drop a retained event.
        Err(_) => runtime.journal_blocked = true,
    }
}

/// Deadline-driven retry: flush deferred batches and (re)transmit after ACK-driven backoff. A
/// Journal/PG fault therefore cannot hot-loop; one attempt is made per tick after backoff.
fn journal_retry_tick(runtime: &mut Runtime) {
    // This duration labels a diagnostic observation. Admission continues to use
    // the existing Journal watermark and capacity contract.
    if runtime.journal.has_outstanding()
        && runtime.journal_wait_since.is_some_and(|since| since.elapsed() >= Duration::from_secs(5))
    {
        observe_journal_failure(runtime, "DURABLE_ADVANCE_NOT_OBSERVED");
    }
    if let Some(when) = runtime.journal_retry_after {
        if Instant::now() < when {
            return;
        }
        runtime.journal_retry_after = None;
    }
    journal_flush_deferred(runtime);
    journal_kick(runtime);
}

/// Maintenance is due by monotonic time, independently of whether ingress is idle.
/// A delayed loop performs one bounded pass, never a burst of catch-up passes. The
/// receiver also waits only until this deadline, so idle and busy lanes use one policy.
struct MaintenanceDeadline {
    next: Instant,
}

impl MaintenanceDeadline {
    const PERIOD: Duration = Duration::from_millis(50);

    fn new(now: Instant) -> Self {
        Self { next: now + Self::PERIOD }
    }

    fn take_due(&mut self, now: Instant) -> bool {
        if now < self.next {
            return false;
        }
        self.next = now + Self::PERIOD;
        true
    }

    fn wait_timeout(&self, now: Instant) -> Duration {
        self.next.saturating_duration_since(now)
    }
}

/// Adopt an authenticated Journal session: reset R to the verified absolute D and resend the
/// byte-identical retained `D+1..=P` raw copies. Old-session ACKs can never count again.
fn handle_journal_welcome(runtime: &mut Runtime, welcome: &Json) {
    match runtime.journal.session_started(welcome) {
        Ok(retransmit) => {
            runtime.journal_awaiting_ack = None;
            runtime.journal_blocked = runtime.journal_integrity_fault.is_some();
            // A fresh connection is not proof that the failed batch can succeed.
            // Preserve any session-loss backoff; otherwise a persistent SQL error
            // would turn close/reconnect/resend into an unbounded hot loop.
            if let Some(incident) = &runtime.journal_incident {
                observe_journal_followup(runtime, "RECONNECTED", "AUTHENTICATED_WELCOME", incident);
            }
            runtime.diagnostics.append(runtime.config.status_file.with_extension("management.log"),
                &Json::object()
                    .set("type", Json::str("JOURNAL_SESSION_STARTED"))
                    .set("retransmit_events", Json::int(retransmit as i64))
                    .set("journal", runtime.journal.watermarks_json()),
            );
            if retransmit > 0 && runtime.journal_integrity_fault.is_none() {
                journal_kick(runtime);
            }
        }
        Err(error) => {
            runtime.journal_awaiting_ack = None;
            runtime.journal_blocked = true;
            observe_journal_failure(runtime, "JOURNAL_WELCOME_REJECTED");
            runtime.diagnostics.append(runtime.config.status_file.with_extension("install-errors.log"),
                &Json::object()
                    .set("kind", Json::str("JOURNAL_WELCOME_INVALID"))
                    .set("error", Json::str(error.to_string())),
            );
        }
    }
}

/// The Journal session is gone: keep every retained raw copy, stop trusting its R (reset to
/// the verified absolute D) and clear the session identity.
fn handle_journal_session_lost(runtime: &mut Runtime) {
    runtime.gateway.invalidate_placement_proofs();
    let retained = runtime.journal.session_lost();
    runtime.journal_awaiting_ack = None;
    runtime.journal_blocked = true;
    runtime.journal_retry_after = Some(Instant::now() + Duration::from_millis(200));
    observe_journal_failure(runtime, "JOURNAL_SESSION_LOST");
    runtime.diagnostics.append(runtime.config.status_file.with_extension("install-errors.log"),
        &Json::object()
            .set("kind", Json::str("JOURNAL_SESSION_LOST"))
            .set("retained_events", Json::int(retained as i64))
            .set("journal", runtime.journal.watermarks_json()),
    );
}

fn handle_journal_error(runtime: &mut Runtime, reason: &'static str) {
    runtime.gateway.invalidate_placement_proofs();
    runtime.journal_blocked = true;
    runtime.journal_awaiting_ack = None;
    if matches!(reason, "CONFLICT" | "EPOCH_MISMATCH" | "STALE_EPOCH_STATE" | "BAD_APPEND") {
        runtime.journal_integrity_fault.get_or_insert(reason);
    }
    observe_journal_failure(runtime, "JOURNAL_REPORTED_ERROR");
    runtime.diagnostics.append(runtime.config.status_file.with_extension("install-errors.log"),
        &Json::object()
            .set("kind", Json::str("JOURNAL_ERROR"))
            .set("code", Json::str(reason)));
}

/// The ONLY path that validates a Journal ACK and applies its progress. Invalid/malformed
/// ACKs never move the trusted watermarks, never change the retained raw copies and never
/// clear a block; a legal ACK releases exactly the PG-verified `D+1..=new_D` prefix.
// A Journal ACK is still durable when it races a registered batch. Keep
// ownership in the original queues. Never re-admit or refresh a deadline.
fn defer_placements(rt: &mut Runtime) -> bool {
    let defer = rt.shutdown.reports_pending() && !rt.shutdown.rejected_input()
        && !rt.shutdown.active() && !rt.stopped && !rt.gateway_disconnected && !rt.backpressure;
    rt.shutdown.placements_deferred |= defer;
    defer
}

// A producer can register a batch between queue selection and the last
// permit check. The Service is the only consumer, so the batch cannot
// finish inside this call. Keep the same review, ticket and queue position.
fn defer_selected(rt: &mut Runtime, order: &myrmeon_core::event::ApprovedOrderRef) -> bool {
    if !rt.shutdown.reports_pending() || rt.shutdown.rejected_input() || rt.shutdown.active()
        || rt.gateway_disconnected || rt.backpressure || rt.core().is_stopped()
        || rt.authority.now().ticks_ns >= order.deadline_mono_ns
        || rt.stopped_strategies.contains(&order.strategy_instance)
        || rt.gateway.auth_generation() != order.auth_generation
    { return false; }
    let keep = !rt.stopped && !rt.gateway.is_stopped()
        || capital::restart::waiting_for_report(rt, &order.strategy_instance);
    rt.shutdown.placements_deferred |= keep;
    keep
}

fn release_durable_placements(runtime: &mut Runtime) {
    order_isolation::release_confirmed(runtime);
    personal_gateway::release_confirmed(runtime);
    exit_guard::release(runtime);
    if let Some(state) = runtime.single_execution.as_mut() {
        if state.receipt.as_ref().is_some_and(|receipt| receipt.accepted_cursor <= runtime.journal.durable_prefix()) {
            if let Some((order, ticket, fence)) = state.pending.take() {
                let now = runtime.authority.now().ticks_ns;
                release_placement(runtime, &order, ticket, now, None, fence);
                flush_core_events(runtime);
            }
        }
    }
    #[cfg(feature = "interval")]
    while let Some((order, ticket, lease, fence)) = take_durable_series(
        &mut runtime.pending_series, runtime.journal.durable_prefix(),
    ) {
        // A still-valid account observation cannot clear an unresolved venue report.
        if runtime.core().capital_domain_uncertain() {
            runtime.gateway.fence_series_risk(&order.strategy_instance, std::iter::once(order.logical_order_id));
        }
        // Original market ticket and absolute order deadline still apply.
        let now = runtime.authority.now().ticks_ns;
        release_placement(runtime, &order, ticket, now, lease, fence);
        flush_core_events(runtime);
    }
}

fn resume_deferred_placements(rt: &mut Runtime) {
    if !rt.shutdown.placements_deferred || rt.shutdown.reports_pending() && !rt.shutdown.rejected_input() { return; }
    rt.shutdown.placements_deferred = false;
    capital::release_sends(rt);
    operator::release_ready_exits(rt);
    release_durable_placements(rt);
}

fn handle_journal_ack_frame(runtime: &mut Runtime, frame: &Json) {
    #[cfg(all(test, feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    if runtime.config.archive_only() {
        recovery::spot_archive::hold_test_reply(frame, runtime.journal.durable_prefix());
    }
    if runtime.journal_integrity_fault.is_some() {
        return;
    }
    let through = runtime.journal_awaiting_ack.unwrap_or(runtime.journal.durable_prefix());
    match runtime.journal.apply_ack_frame_with_header(frame, through) {
        Ok((progress, verified)) => {
            runtime.pending_events = runtime.journal.pending_events();
            runtime.journal_awaiting_ack = None;
            runtime.journal_blocked = false;
            let released = runtime.journal.take_released();
            #[cfg(feature = "interval")]
            if runtime.interval_paper.is_some() {
                for event in &released {
                    if event.event_type == myrmeon_core::event::DomainEventType::IntervalPairRegistered
                        && runtime.core_mut().acknowledge_interval_pair(event).and_then(|_| {
                            #[cfg(feature="polymarket-native")]
                            controlled_series::rolling::released(runtime)?;
                            Ok(())
                        }).is_err() {
                        runtime.stopped=true;
                        runtime.send_control="UNKNOWN_CONTROL";
                        runtime.gateway.stop();
                        runtime.diagnostics.append(runtime.config.status_file.with_extension("management.log"),
                            &protocol::error_message("INTERVAL_PAIR_ACK_MISMATCH","reconcile series registration"));
                    }
                }
            }
            lifecycle::resume::released(runtime, &released);
            lifecycle::event_window::durable(runtime, &released);
            capital::acknowledged(runtime, &released);
            if !runtime.journal.has_outstanding() {
                runtime.journal_wait_since = None;
            } else if progress.durable_advanced > 0 {
                runtime.journal_wait_since = Some(Instant::now());
            }
            if progress.durable_advanced > 0 {
                if runtime.core().archived_order_count() > 0 {
                    let durable = runtime.journal.durable_prefix();
                    // Discard only the in-transit copies now owned by the
                    // durable archive. This ACK need not change any balance.
                    runtime.gateway.invalidate_independent_spot();
                    runtime.domains.core_mut(&runtime.risk_domain).expect("installed economic lane")
                        .release_durable_archives(durable);
                }
                operator::release_confirmed(runtime);
                independent_spot::release_confirmed(runtime);
                if !defer_placements(runtime) { release_durable_placements(runtime); }
                if let Some(publisher) = &runtime.economic_publisher {
                    publisher.note_durable(frame, &verified, runtime.journal.durable_prefix());
                    if runtime.stopped { publisher.wake(); }
                }
                if let Some(incident) = runtime.journal_incident.take() {
                    observe_journal_followup(runtime, "PROGRESS_CONFIRMED", "VERIFIED_DURABLE_PREFIX_ADVANCED", &incident);
                }
                publish_recovery_progress(runtime);
                client_session::advance(runtime, &released);
                confirm_gateway_recovery(runtime);
                runtime.diagnostics.append(runtime.config.status_file.with_extension("management.log"),
                    &Json::object()
                        .set("type", Json::str("JOURNAL_DURABLE_ADVANCE"))
                        .set("released_events", Json::int(progress.released_events as i64))
                        .set("durable_advanced", Json::int(progress.durable_advanced as i64))
                        .set("journal", runtime.journal.watermarks_json()),
                );
            }
            if runtime.journal.has_outstanding() {
                if progress.released_events == 0 {
                    // Duplicate/no-progress ACK (for example PG unavailable): retry on a
                    // bounded backoff instead of hot-looping.
                    runtime.journal_retry_after =
                        Some(Instant::now() + Duration::from_millis(200));
                } else {
                    journal_kick(runtime);
                }
            }
        }
        Err(reject) => {
            // The outbox checks session, stream and epoch first. Every
            // current-session claim ahead of transmitted or received history
            // must survive reconnect, regardless of which bound failed first.
            if reject.is_integrity_fault() {
                runtime.journal_integrity_fault = Some(reject.code());
            }
            *runtime
                .journal_ack_rejections
                .entry(reject.code())
                .or_insert(0) += 1;
            runtime.journal_awaiting_ack = None;
            runtime.journal_blocked = true;
            observe_journal_failure(runtime, "JOURNAL_ACK_REJECTED");
            // Re-authentication permits retry only in the absence of an integrity fault.
            let _ = runtime.journal_tx.try_send(JournalWire::Reconnect);
            let _ = runtime.journal.session_lost();
            runtime.diagnostics.append(runtime.config.status_file.with_extension("install-errors.log"),
                &Json::object()
                    .set("kind", Json::str("JOURNAL_ACK_REJECTED"))
                    .set("code", Json::str(reject.code()))
                    .set("error", Json::str(reject.to_string()))
                    .set("journal", runtime.journal.watermarks_json()),
            );
        }
    }
}

/// Only a validated Journal ACK proves that the externally observed corrections survived
/// the connection loss. Ordinary market processing never waits for this gate.
fn confirm_gateway_recovery(runtime: &mut Runtime) {
    if runtime.gateway_reconciled_prefix.is_none_or(|end| runtime.journal.durable_prefix() < end) { return; }
    runtime.gateway_reconciled_prefix = None;
    runtime.gateway_disconnected = false;
    capital::refresh_risk_fence(runtime);
    write_fault(runtime, runtime.faults.observe("GATEWAY", "VENUE_TRANSPORT", "PROGRESS_CONFIRMED", "VENUE_REPORT_STREAM_RECONCILED")
        .set("last_progress", journal_progress(runtime)));
    write_status(runtime);
}

/// Publish externally recovered responsibility only after the verified PostgreSQL prefix covers it.
fn publish_recovery_progress(runtime: &mut Runtime) {
    if runtime.restore.epoch <= 1 || runtime.restore.diagnostics.is_none() || runtime.economic_restore_complete || runtime.restore.personal_review_ready {
        return;
    }
    let produced = runtime.journal.produced_prefix();
    let durable = runtime.journal.durable_prefix();
    let end = runtime.restore.correction_end;
    let changed = runtime.restore.reconciled_in_memory && durable >= end
        && !recovery_review::still_current(runtime);
    if changed {
        runtime.restore.reconciled_in_memory = false;
        runtime.restore.reason = "RECOVERY_EVIDENCE_CHANGED".into();
        write_fault(runtime, runtime.faults.observe("RECOVERY", "FINANCIAL_RECONCILIATION",
            "BLOCKED", &runtime.restore.reason)
            .set("last_progress", journal_progress(runtime))
            .set("evidence", runtime.restore.with_proof(Json::object()
                .set("correction_end", Json::int(end as i64)))));
    }
    if runtime.restore.reconciled_in_memory && durable >= end && runtime.shutdown.reports_pending() {
        // Defer until every accepted report has reached the economic owner.
        // A duplicate may be a no-op and produce no subsequent Journal ACK.
        return;
    }
    let complete = runtime.restore.reconciled_in_memory && durable >= end
        && runtime.journal_integrity_fault.is_none() && !runtime.journal_invalid_batch;
    if complete {
        runtime.economic_restore_complete = true;
        runtime.restore.restore_complete = true;
        capital::refresh_risk_fence(runtime);
        capital::restore_workers(runtime);
        runtime.restore.reason = runtime.restore.progress_reason(
            "DURABLE_REPLAY_AND_VENUE_RECONCILIATION_COMPLETE").into();
        write_fault(runtime, runtime.faults.observe("RECOVERY", "FINANCIAL_RECONCILIATION",
            "PROGRESS_CONFIRMED", runtime.restore.progress_reason("RESTORE_CORRECTIONS_DURABLE"))
            .set("last_progress", journal_progress(runtime))
            .set("evidence", runtime.restore.with_proof(Json::object()
                .set("correction_end", Json::int(end as i64)))));
    }
    if let Some(ready) = (complete || changed).then(|| jsonutil::load(&runtime.config.ready_file).ok()).flatten() {
        if ready.str_field("writer_instance_id") == Ok(runtime.writer_instance_id.as_str())
            && ready.int_field("pid") == Ok(i64::from(std::process::id()))
            && ready.int_field("restore_epoch") == Ok(runtime.restore.epoch as i64)
        {
            runtime.diagnostics.snapshot(runtime.config.ready_file.clone(),
                &runtime.restore.with_proof(ready)
                    .set("status", Json::str(if complete { "READY" } else { "BLOCKED" }))
                    .set("economic_restore_complete", Json::Bool(complete))
                    .set("reconciled_in_memory", Json::Bool(runtime.restore.reconciled_in_memory))
                    .set("recovery_correction_end", Json::int(end as i64))
                    .set("restore_reason", Json::str(&runtime.restore.reason)));
        }
    }
    let diagnostics = runtime.restore.diagnostics.as_ref().unwrap().clone()
        .set("reconciled_in_memory", Json::Bool(runtime.restore.reconciled_in_memory))
        .set("writer_instance_id", Json::str(&runtime.writer_instance_id))
        .set("status", Json::str(runtime.restore.recovery_status()))
        .set("reason", Json::str(&runtime.restore.reason))
        .set("correction_end", Json::int(end as i64))
        .set("produced_prefix", Json::int(produced as i64))
        .set("verified_durable_prefix", Json::int(durable as i64));
    runtime.diagnostics.snapshot(runtime.config.status_file.with_extension("recovery.json"), &diagnostics);
    write_status(runtime);
}

fn handle_venue_report(runtime: &mut Runtime, archive_lane: &mut order_archive::Lane,
    report: VenueReport, mono: MonoTime) {
    let logical=runtime.visible_time(&mono,Some(&report.time));
    let replay = archive_lane.replaying_previous_writer();
    let expected = if replay { None } else { order_isolation::delivery_order(runtime, &report) };
    let bounded_unknown = expected.is_some_and(|id| runtime.core().order(&id)
        .is_some_and(|o| o.state == myrmeon_core::oms::OrderState::Unknown))
        && runtime.economic_restore_complete && !runtime.restore.personal_review_ready
        && !runtime.protection.reservations_only() && !runtime.backpressure && !runtime.gateway_disconnected
        && !runtime.core().capital_shared_uncertainty()
        && matches!(order_isolation::scope(runtime), myrmeon_core::core::OrderScope::Retained { clients, .. }
            if clients.contains(&report.client_order_id));
    // Delivery counts the entire batch before enqueue. No reviewed writer can
    // consume this event until its own validated prefix is published below.
    if expected.is_some() {
        runtime.gateway.invalidate_independent_spot();
    } else {
        runtime.gateway.invalidate_placement_proofs();
    }
    let domain = runtime.domains.resolve_report_domain(&report, &logical, &mono);
    let prior = runtime.core().order_by_client_id(&report.client_order_id)
        .map(|order| (order.id, order.fills.len(), order.state.as_str() == "UNKNOWN" || runtime.gateway.is_stopped()));
    // I05: route the venue report to the lane that owns its order identity (an
    // explicit wrong-domain report is refused by the multi-domain owner).
    let resident = domain.as_ref().is_ok_and(|id| id == &runtime.risk_domain);
    let result = domain.and_then(|domain| {
        let applied = runtime.apply_fenced_report(&domain, &report, &logical, &mono);
        runtime.domains.core(&domain)
            .ok_or(myrmeon_core::error::EconError::NotFound { what: "report domain" })?
            .report_outcome(&report, applied)
    });
    // A pending quote is safely tracked. The core still owns the
    // reservation and blocks new risk until native proof arrives.
    let applied = result.is_ok();
    let verified = resident && matches!(&result, Ok(myrmeon_core::core::ReportOutcome::Applied))
        && expected.is_some_and(|id| runtime.core().order_by_client_id(&report.client_order_id)
            .is_some_and(|order| order.id == id && order.writer_started && order.attempt_id.is_some()
                && (report.venue_order_id.is_empty()
                    || order.venue_order_id.as_ref() == Some(&report.venue_order_id))));
    if expected.is_some() && !verified {
        runtime.gateway.invalidate_placement_proofs();
    }
    #[cfg(test)]
    paper_recovery_cuts::repeated::observed(runtime, &report, applied);
    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    if applied { spot_receipts::observed(runtime, &report); }
    if let Err(err) = result {
        runtime.backpressure = true;
        write_fault(runtime, runtime.faults.observe("GATEWAY", "VENUE_REPORT",
            "BLOCKED", faults::reason(&err))
            .set("evidence", Json::object().set("report_digest", Json::str(report.report_digest().hex()))));
        runtime.diagnostics.post(Diagnostic::Snapshot(runtime.config.status_file.with_extension("report-error.json"),
            protocol::error_message("REPORT_ERROR",faults::reason(&err))
                .set("report", report.to_json())));
    } else if let Some((order, old_fill_count, was_uncertain)) = prior {
        if runtime.core().order(&order).is_some_and(|order| order.fills.len() > old_fill_count) {
            paper_margin::check(runtime, Some(report.report_digest()), &logical, &mono);
            if was_uncertain {
                let label = if runtime.config.mode == Mode::Paper { "SIMULATED_FILL" } else { "NATIVE_VENUE_FILL" };
                write_fault(runtime, runtime.faults.observe("GATEWAY", "LATE_VENUE_FILL",
                    "OBSERVED", "VENUE_FILL_INSTALLED_IN_CORE")
                    .set("order_disposition", Json::str(label))
                    .set("last_progress", journal_progress(runtime))
                    .set("evidence", Json::object().set("logical_order_id", Json::str(order.hex()))));
            }
        }
    }
    if let Some((order, _, was_uncertain)) = prior {
        if !was_uncertain && report.kind == myrmeon_core::event::VenueReportKind::Unknown
            && runtime.core().order(&order).is_some_and(|o| o.state.as_str() == "UNKNOWN") {
            let mut evidence = Json::object().set("logical_order_id", Json::str(order.hex()));
            if let Some(reason) = report.provenance.strip_prefix("polymarket:unresolved:") {
                if reason.len() <= 32 && reason.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_') {
                    evidence = evidence.set("reply", Json::str(reason));
                }
            }
            write_fault(runtime, runtime.faults.observe("GATEWAY", "VENUE_REPORT",
                "OBSERVED", "VENUE_REPLY_UNRESOLVED")
                .set("order_disposition", Json::str("UNKNOWN"))
                .set("evidence", evidence));
        }
    }
    let reported = runtime.core().order_by_client_id(&report.client_order_id).map(|o| o.id);
    if let Some(id) = reported {
        runtime.observe_scoped_responsibility(id);
    }
    archive_lane.financial_result(runtime, applied, &logical, &mono);
    let entered_hold = verified && report.kind == myrmeon_core::event::VenueReportKind::Unknown
        && runtime.economic_restore_complete && !runtime.restore.personal_review_ready
        && !runtime.protection.reservations_only() && !runtime.backpressure && !runtime.gateway_disconnected
        && !runtime.historical_read_pending && !runtime.core().capital_shared_uncertainty()
        && matches!(order_isolation::scope(runtime), myrmeon_core::core::OrderScope::Retained { clients, .. }
            if clients.contains(&report.client_order_id));
    capital::refresh_after_report(runtime, verified && bounded_unknown, entered_hold);
    flush_core_events_after_observation(runtime, reported);
    // Finish posting, historical ownership, protection and Journal work
    // before advancing the Service count. This count alone cannot renew a permit.
    if !replay {
        runtime.shutdown.applied_report(applied);
        if verified { order_isolation::publish_delivery(runtime); }
        resume_deferred_placements(runtime);
    }
}

fn install_refused_cancel_open(
    runtime: &mut Runtime,
    proof: &gateway::RefusedCancelOpen,
    logical: &LogicalTime,
    mono: &MonoTime,
) -> bool {
    proof.domain == runtime.risk_domain && order_isolation::update_core(runtime, |core|
        core.confirm_cancel_refusal_open(
            proof.order, proof.attempt, &proof.native_id, proof.cumulative, logical, mono,
        )).is_ok()
}

fn flush_core_events(runtime: &mut Runtime) {
    flush_core_events_after_observation(runtime, None);
}

fn flush_core_events_after_observation(
    runtime: &mut Runtime,
    observed: Option<myrmeon_core::ids::LogicalOrderId>,
) {
    if runtime.core().pending_event_count() != 0 {
        // Draining a receipt still advances the independent Spot history cut.
        runtime.gateway.invalidate_independent_spot();
    }
    if exit_journal::sync(runtime).is_err() {
        runtime.gateway.stop();
        runtime.stopped = true;
        runtime.send_control = "UNKNOWN_CONTROL";
        observe_journal_failure(runtime, "EXIT_GROUP_RECONCILIATION_REQUIRED");
    }
    // I05: one durable Journal stream per real risk domain. This revision configures exactly
    // one economic lane, so every produced batch belongs to that lane's stream. A batch from
    // a foreign stream is retained (never merged into the configured stream) and reported as
    // unsupported: multi-stream JournalOutbox wiring is explicitly out of scope here.
    for mut batch in runtime.domains.drain_events() {
        if batch.risk_domain == runtime.risk_domain {
            // A quote may settle other orders even before a later settlement fails.
            // Refresh each additional order from final core obligations once. A
            // FillApplied can still leave an in-flight claim after a partial fill.
            if !runtime.groups.is_empty() || runtime.lifecycle.is_some() {
                let additional: BTreeSet<_> = batch.events.iter()
                    .filter(|e| e.event_type == myrmeon_core::event::DomainEventType::FillApplied && e.order_ref != observed)
                    .filter_map(|e| e.order_ref)
                    .collect();
                for id in additional {
                    runtime.observe_scoped_responsibility(id);
                }
            }
            protection::loss::financial(runtime,&batch.events);
            protection::refresh_resource_after(runtime, &batch.events);
            if !runtime.protection.guards.active.is_empty() {
                for id in batch.events.iter().filter_map(|e| e.order_ref) {
                    if exit_guard::sync(runtime,id).is_err() {
                        runtime.gateway.stop();
                        runtime.stopped=true;
                        runtime.send_control="UNKNOWN_CONTROL";
                        observe_journal_failure(runtime,"PROTECTION_GROUP_RECONCILIATION_REQUIRED");
                        break;
                    }
                }
            }
            if runtime.core().pending_event_count()>0 {
                batch.events.extend(runtime.domains.core_mut(&runtime.risk_domain)
                    .expect("installed economic lane").drain_events());
            }
            for e in &batch.events {
                let Some(strategy) = &e.strategy_instance else { continue };
                let Some(s) = runtime.worker_by_strategy.get(strategy).and_then(|id|runtime.sessions.get(id)) else {continue};
                if s.callback_events && !s.clean_restore_only {
                    if let Some(row)=crate::python_worker::observation(e) {
                        let msg=protocol::message("STRATEGY_EVENT").set("event",row);
                        if !s.writer.enqueue(encode_frame(&msg),true,true) {
                            abort_session_outbox(&s.writer.shared,"STRATEGY_EVENT_DELIVERY_FAILED");
                        } else if runtime.lifecycle.is_some() {
                            lifecycle::resume::assigned(runtime, e);
                        }
                    }
                }
            }
            #[cfg(test)]
            lifecycle::overlap::observe(&batch.events).expect("bounded PAPER overlap stream");
            lifecycle::event_window::observe(runtime, &batch.events);
            sync_journal(runtime, batch.events);
            #[cfg(feature = "interval")]
            if let Some(pin) = &mut runtime.interval_paper {
                if let Some(&id) = runtime.worker_by_strategy.get(&pin.strategy)
                    .filter(|id| runtime.sessions.get(id).is_some_and(|s| !s.clean_restore_only))
                {
                    let core = runtime.domains.core(&runtime.risk_domain).expect("installed economic lane");
                    pin.confirmed(core, runtime.authority.utc_now_ns(), |msg| send_to_id(&runtime.sessions, id, &msg));
                }
            }
        } else {
            runtime.diagnostics.append(runtime.config.status_file.with_extension("install-errors.log"),
                &Json::object()
                    .set("kind", Json::str("UNSUPPORTED_ECONOMIC_STREAM"))
                    .set("risk_domain", Json::str(batch.risk_domain.as_str().to_string()))
                    .set("journal_stream", Json::str(batch.journal_stream_id.clone()))
                    .set("events", Json::int(batch.events.len() as i64)),
            );
            runtime.journal_deferred.push(batch.events);
        }
    }
}

/// Normal observations have a separate FIFO. Financial Journal events, revocations
/// and one-shot approvals still use their original owners and durability semantics.
enum Diagnostic {
    #[cfg(test)]
    PauseSink(mpsc::Sender<()>, mpsc::Receiver<()>),
    Append(PathBuf, Json),
    Fault(PathBuf, Json),
    Snapshot(PathBuf, Json),
}

/// Completion reports use the existing independent diagnostics writer. A weak sender
/// cannot keep that writer alive while Runtime drops its remaining sessions on error.
struct WriterRetirementAudit {
    session: u64,
    path: PathBuf,
    sender: std::sync::Weak<mpsc::Sender<Diagnostic>>,
    pending: Arc<AtomicU64>,
    failed: Arc<AtomicU64>,
}

impl WriterRetirementAudit {
    fn record(&self, shared: &SharedOutbox) {
        let (reason, aborted) = shared.outbox.lock()
            .map(|queue| (queue.close_reason, queue.aborted))
            .unwrap_or(("OUTBOX_POISONED", true));
        let count = |value: &AtomicU64| Json::int(value.load(Ordering::Relaxed).min(i64::MAX as u64) as i64);
        let record = Json::object()
            .set("type", Json::str("SESSION_WRITER_RETIRED"))
            .set("session", Json::int(self.session as i64))
            .set("reason", Json::str(if reason.is_empty() { "WRITER_EXITED" } else { reason }))
            .set("aborted", Json::Bool(aborted))
            .set("writer_exited", Json::Bool(true))
            .set("market_enqueued", count(&shared.metrics.market_enqueued_total))
            .set("market_written", count(&shared.metrics.market_written))
            .set("discarded_market_on_close", count(&shared.metrics.discarded_market_on_close))
            .set("control_enqueued", count(&shared.metrics.control_enqueued_total))
            .set("control_written", count(&shared.metrics.control_written))
            .set("discarded_control_on_close", count(&shared.metrics.discarded_control_on_close))
            .set("write_errors", count(&shared.metrics.write_errors))
            .set("at_ns", Json::int(jsonutil::now_ns()));
        self.pending.fetch_add(1, Ordering::Relaxed);
        if self.sender.upgrade().is_none_or(|sender| sender.send(Diagnostic::Append(self.path.clone(), record)).is_err()) {
            self.pending.fetch_sub(1, Ordering::Relaxed);
            self.failed.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct Diagnostics {
    sender:Option<Arc<mpsc::Sender<Diagnostic>>>,
    thread:Option<thread::JoinHandle<()>>,
    pending:Arc<AtomicU64>,
    failed:Arc<AtomicU64>,
}
impl Diagnostics {
    fn new()->Self {
        let (sender,receiver)=mpsc::channel::<Diagnostic>();
        let pending=Arc::new(AtomicU64::new(0));
        let failed=Arc::new(AtomicU64::new(0));
        let (queued,errors)=(pending.clone(),failed.clone());
        let handle=thread::spawn(move||{
            while let Ok(item)=receiver.recv() {
                let is_fault = matches!(&item, Diagnostic::Fault(_, _));
                let result=match item {
                    #[cfg(test)]
                    Diagnostic::PauseSink(entered, release)=>{
                        let _=entered.send(());
                        let _=release.recv();
                        Ok(())
                    }
                    Diagnostic::Snapshot(path,value)=>jsonutil::publish_snapshot(&path,&value),
                    Diagnostic::Fault(path,value)=>faults::append(&path,&value)
                        .map_err(|_|EconError::InvalidInput("MYRMEON_FAULT_LOG_WRITE_FAILED".into())),
                    Diagnostic::Append(path,value)=>(||{
                        if let Some(parent)=path.parent() {std::fs::create_dir_all(parent)?;}
                        let mut file=std::fs::OpenOptions::new().create(true).append(true).open(path)?;
                        let mut line=value.canonical_bytes();line.push(b'\n');
                        file.write_all(&line)
                    })().map_err(|err|EconError::InvalidInput(format!("diagnostic log: {err}"))),
                };
                if result.is_err(){
                    errors.fetch_add(1,Ordering::Relaxed);
                    if is_fault { faults::notice_sink_failure(); }
                }
                queued.fetch_sub(1,Ordering::Relaxed);
            }
        });
        Self{sender:Some(Arc::new(sender)),thread:Some(handle),pending,failed}
    }
    fn post(&self,item:Diagnostic) {
        self.pending.fetch_add(1,Ordering::Relaxed);
        if self.sender.as_ref().is_none_or(|tx|tx.send(item).is_err()) {
            self.failed.fetch_add(1,Ordering::Relaxed);
            self.pending.fetch_sub(1,Ordering::Relaxed);
        }
    }
    fn append(&self,path:PathBuf,value:&Json) {self.post(Diagnostic::Append(path,value.clone()));}
    fn snapshot(&self,path:PathBuf,value:&Json) {self.post(Diagnostic::Snapshot(path,value.clone()));}
    fn writer_retirement(&self, session: u64, path: PathBuf) -> Option<WriterRetirementAudit> {
        Some(WriterRetirementAudit {
            session, path, sender: Arc::downgrade(self.sender.as_ref()?),
            pending: self.pending.clone(), failed: self.failed.clone(),
        })
    }
}

fn write_fault(runtime: &Runtime, event: Json) {
    runtime.diagnostics.post(Diagnostic::Fault(runtime.faults.path().to_path_buf(), event));
}

fn journal_progress(runtime: &Runtime) -> Json {
    let values = runtime.journal.watermarks_json();
    Json::Object(["epoch", "produced_prefix", "received_prefix", "durable_prefix", "retained_events"]
        .into_iter().filter_map(|key| values.get(key).cloned().map(|value| (key.into(), value))).collect())
}

fn observe_journal_failure(runtime: &mut Runtime, reason: &'static str) {
    runtime.gateway.invalidate_placement_proofs();
    independent_spot::invalidate(runtime);
    if runtime.journal_incident.is_some() {
        return;
    }
    let row = runtime.faults.observe("JOURNAL", "JOURNAL_PROGRESS", "INTERRUPTED", reason)
        .set("last_progress", journal_progress(runtime));
    runtime.journal_incident = row.str_field("event_id").ok().map(str::to_owned);
    write_fault(runtime, row);
}

fn observe_journal_followup(runtime: &Runtime, phase: &'static str, reason: &'static str, incident: &str) {
    write_fault(runtime, runtime.faults.observe("JOURNAL", "JOURNAL_PROGRESS", phase, reason)
        .set("last_progress", journal_progress(runtime))
        .set("evidence", Json::object().set("incident_id", Json::str(incident))));
}
impl Drop for Diagnostics {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(handle)=self.thread.take(){let _=handle.join();}
    }
}
/// Publish an authorization-generation bump to the Core **and** the Gateway.
///
/// The Gateway re-checks `ApprovedOrderRef::auth_generation` at the final write boundary,
/// so every Core bump must be published here (never only in the Core). Returns the new
/// generation.
pub fn publish_auth_generation_bump(
    core: &mut EconomicCore,
    gateway: &gateway::GatewayWriter,
) -> u64 {
    let next = core.auth_generation().saturating_add(1);
    core.set_auth_generation(next);
    let published = core.auth_generation();
    gateway.set_auth_generation(published);
    published
}

fn control_result(
    command_id: &str,
    status: &str,
    reason: &str,
) -> Json {
    protocol::message(protocol::CONTROL_RESULT)
        .set("command_id", Json::str(command_id.to_string()))
        .set("status", Json::str(status))
        .set("reason", Json::str(reason))
}

fn control_status(runtime: &Runtime, request: &Json) -> Json {
    let status = writer_status(runtime);
    let status = if runtime.capital_owner.is_some() {
        status.set("resumed_strategies", Json::array(runtime.core().capital().contracts()
            .filter(|c| c.resume_if_running() && capital::restart::allowed(runtime, &c.strategy))
            .map(|c| Json::str(c.strategy.as_str())).collect()))
    } else { status };
    let status = attach_observability(runtime, status);
    let status = if let Some(query) = request.get("client_tag_query") {
        status.set("client_tag_observation", client_session::native::observation(runtime, query))
    } else { status };
    #[cfg(test)]
    let status = paper_recovery_cuts::with_books(runtime, status);
    let status = if let Some((pin, state)) = runtime.config.single_contract.as_ref()
        .filter(|pin| pin.paper_qty.is_some()).zip(runtime.single_execution.as_ref()) {
        let ready = state.receipt.is_none() && state.armed_until_ns.is_none() && paper_single_ready(runtime, pin);
        status.set("single_execution", single_execution_view(pin, state, runtime.journal.durable_prefix())
            .set("ready_to_arm", Json::Bool(ready)))
    } else { status };
    if request.str_field("performance") == Ok("historical")
        && runtime.config.mode.uses_native_venue() && runtime.economic_restore_complete {
        let core = runtime.core();
        let strategies = core.ledger().strategies().map(|(owner, _)| {
            core.realized_performance(owner).unwrap_or_else(|error| Json::object()
                .set("strategy", Json::str(owner.as_str()))
                .set("realized_pnl_status", Json::str("UNAVAILABLE"))
                .set("unavailable_reasons", Json::array(vec![Json::str(error.to_string())])))
        }).collect();
        status.set("strategy_performance", Json::array(strategies))
    } else { status }
}

fn handle_control(runtime: &mut Runtime, session_id: u64, message: &Json) -> bool {
    let Ok(command) = protocol::control_from(message) else {
        send_to_id(
            &runtime.sessions,
            session_id,
            &protocol::error_message("BAD_COMMAND", "invalid control command"),
        );
        return true;
    };
    if message.get("control_token").and_then(Json::as_str)
        != Some(runtime.config.control_token.as_str())
    {
        send_to_id(
            &runtime.sessions,
            session_id,
            &protocol::error_message("UNAUTHORIZED", "bad control token"),
        );
        return true;
    }
    // R03: management authority is bound to this lane's scope/tag and execution mode.
    if let Err(reason) = control_scope_allowed(&runtime.config.scope, runtime.config.mode, &command)
    {
        runtime.diagnostics.append(runtime.config.status_file.with_extension("management.log"),
            &Json::object()
                .set("type", Json::str("CONTROL_REFUSED"))
                .set("command_id", Json::str(command.command_id.clone()))
                .set("action", Json::str(command.action.as_str()))
                .set("reason", Json::str(reason))
                .set("command_scope", Json::str(command.scope.as_str().to_string()))
                .set(
                    "service_scope",
                    Json::str(runtime.config.scope.as_str().to_string()),
                ),
        );
        send_to_id(
            &runtime.sessions,
            session_id,
            &control_result(&command.command_id, "BLOCKED", reason),
        );
        return true;
    }
    if !shutdown::target_matches(runtime, message)
        || command.payload_digest != Digest::of_json(&command.action.to_json())
    {
        send_to_id(&runtime.sessions, session_id,
            &control_result(&command.command_id, "BLOCKED", "CONTROL_TARGET_MISMATCH"));
        return true;
    }
    if runtime.shutdown.active() && matches!(command.action, ControlAction::RequestModeStart { .. }) {
        send_to_id(&runtime.sessions, session_id,
            &control_result(&command.command_id, "BLOCKED", "SHUTDOWN_IN_PROGRESS"));
        return true;
    }
    match &command.action {
        ControlAction::Stop { scope, reason } => {
            let strategy = message.get("strategy").and_then(Json::as_str);
            if let Some(run) = message.get("run") {
                if !strategy.is_some_and(|tag| strategy_stop_binding_matches(runtime, tag, run)) {
                    send_to_id(&runtime.sessions, session_id,
                        &control_result(&command.command_id, "BLOCKED", "RUN_IDENTITY_MISMATCH"));
                    return true;
                }
            }
            match strategy {
                Some(tag) if !tag.trim().is_empty() => {
                    handle_strategy_stop(runtime, session_id, &command, scope.as_str(), tag, reason,
                        message.get("run").is_some());
                }
                _ => handle_stop(runtime, session_id, &command, scope.as_str(), reason),
            }
        }
        ControlAction::RequestRecovery {
            scope: _,
            approval_ref,
        } => {
            handle_request_recovery(runtime, session_id, &command, approval_ref.as_deref());
        }
        ControlAction::Status => {
            let refresh = message.get("refresh_writer").and_then(Json::as_str)
                .filter(|writer| *writer == runtime.writer_instance_id && !runtime.shutdown.active())
                .and_then(|_| runtime.protection.request_account_read());
            if refresh.is_some() { recovery_review::refresh(runtime); }
            let mut status = control_status(runtime, message);
            if let Some(ticket) = refresh {
                status = status.set("refresh_ticket", Json::int(ticket));
            }
            send_to_id(&runtime.sessions, session_id, &status);
        }
        ControlAction::RequestModeStart { approval_ref, .. } => {
            let result = start_recovered_strategy(runtime, &command,
                message.get("strategy").and_then(Json::as_str), approval_ref.as_deref());
            send_to_id(&runtime.sessions, session_id, &result);
        }
    }
    true
}

/// R03/R04 STOP: close the in-memory gate first, then perform the durable revoke.
fn handle_stop(
    runtime: &mut Runtime,
    session_id: u64,
    command: &ControlCommand,
    scope: &str,
    reason: &str,
) {
    let ack = stop_sending(runtime, command, scope, reason);
    send_to_id(&runtime.sessions, session_id, &ack);
}

fn stop_sending(runtime: &mut Runtime, command: &ControlCommand, scope: &str, reason: &str) -> Json {
    if let Some(reply) = shutdown::repeated_stop(runtime, command, scope, reason) {
        return reply;
    }
    let started = std::time::Instant::now();
    // Close the first-write gate before any local or Journal persistence. Already
    // started attempts still owe final writer facts and possibly venue reports.
    runtime.stopped = true;
    runtime.send_control = "PARENT_STOP";
    runtime.gateway.stop();
    let memory_effective_ns = started.elapsed().as_nanos().min(i64::MAX as u128) as i64;
    // 2. Economic STOP fact (durable through the Journal, not through this file write).
    let mono=runtime.authority.now();
    let logical=runtime.visible_time(&mono,None);
    let stop_sequence = if runtime.economic_restore_complete || runtime.restore.epoch == 1
        || runtime.restore.durable_digest.is_some() && runtime.core().stream_epoch() == runtime.journal.epoch()
    {
        let Ok(seq) = runtime.core_mut().stop_for_command(scope, &command.command_id, reason, &logical, &mono) else {
            return control_result(&command.command_id, "BLOCKED", "STOP_ALREADY_EFFECTIVE");
        };
        flush_core_events(runtime);
        seq
    } else {
        // Unknown durable prefix. Never append a synthetic first event. The
        // durable local revoke remains a separate obligation for recovery.
        0
    };
    // 3. Durable management revoke: fsync + atomic rename + read-back verification.
    let record = Json::object()
        .set("schema", Json::str("myrmeon-stop-revoke/1"))
        .set("type", Json::str("STOP"))
        .set("scope", Json::str(scope.to_string()))
        .set("mode", Json::str(runtime.config.mode.as_str()))
        .set("risk_domain", Json::str(runtime.config.risk_domain.clone()))
        .set("reason", Json::str(reason.to_string()))
        .set("command_id", Json::str(command.command_id.clone()))
        .set(
            "auth_generation",
            Json::int(runtime.core().auth_generation() as i64),
        )
        .set("mono_ns", Json::int(runtime.authority.now().ticks_ns))
        .set(
            "economic_stop_sequence",
            Json::int(stop_sequence as i64),
        )
        .set(
            "writer_state",
            Json::str(match runtime.gateway.is_stopped() {
                true => "LANE_GATE_CLOSED",
                false => "LANE_GATE_OPEN",
            }),
        );
    let record = shutdown::bind_writer(runtime, record);
    let revoke = revoke_stop_durably(&runtime.config.stop_file, &record);
    runtime.shutdown.stop_record = Some(record);
    let (durable_ack, durable_ack_ns, durable_failure) = match &revoke {
        StopRevokeOutcome::Durable { durable_ns } => (true, *durable_ns, String::new()),
        StopRevokeOutcome::MemoryOnly { failure } => (false, 0, failure.clone()),
    };
    // The in-memory gate stays closed on every path (including a failed durable revoke).
    runtime.stop_durability=Some(durable_ack);
    let ack = protocol::message(protocol::STOP_ACK)
        .set("command_id", Json::str(command.command_id.clone()))
        .set("responsibilities",responsibility::view(runtime,None,Some(durable_ack)))
        .set("status", Json::str(if durable_ack { "STOPPED" } else { "DEGRADED" }))
        .set("scope", Json::str(scope.to_string()))
        .set("mode", Json::str(runtime.config.mode.as_str()))
        .set("reason", Json::str(reason.to_string()))
        .set("memory_gate_closed", Json::Bool(runtime.stopped))
        .set("send_control", Json::str(runtime.send_control))
        .set("gateway_stopped", Json::Bool(runtime.gateway.is_stopped()))
        .set("memory_effective_ns", Json::int(memory_effective_ns))
        .set("durable_ack", Json::Bool(durable_ack))
        .set("durable_ack_ns", Json::int(durable_ack_ns))
        .set(
            "durable_failure",
            if durable_ack {
                Json::Null
            } else {
                Json::str(durable_failure.clone())
            },
        )
        .set("stop_file", Json::str(runtime.config.stop_file.to_string_lossy().to_string()))
        .set("sent_count", Json::int(runtime.gateway.sent_count() as i64))
        .set("journal_events", Json::int(runtime.pending_events as i64));
    runtime.diagnostics.append(runtime.config.status_file.with_extension("management.log"),
        &Json::object()
            .set("type", Json::str("STOP"))
            .set("command_id", Json::str(command.command_id.clone()))
            .set("scope", Json::str(scope.to_string()))
            .set("durable_ack", Json::Bool(durable_ack))
            .set("durable_failure", Json::str(durable_failure))
            .set("send_control", Json::str(runtime.send_control))
        .set("gateway_stopped", Json::Bool(runtime.gateway.is_stopped()))
            .set("sent_count", Json::int(runtime.gateway.sent_count() as i64)),
    );
    write_status(runtime);
    shutdown::bind_writer(runtime, ack)
        .set("economic_stop_sequence", Json::int(stop_sequence as i64))
        .set("journal_stop_durable", Json::Bool(stop_sequence != 0 && shutdown::stop_durable(runtime)))
}

/// The Gateway retains only the latest STOP per target. Keep older command IDs
/// available to the Service loop without reading a file before closing a new gate.
#[derive(Default)]
struct ScopedStops {
    // A scoped release opens the current writer only. Keep the local revocation
    // set for restart even when a later STOP targets a different strategy.
    restart_tags: BTreeSet<StrategyId>,
    commands: BTreeMap<String, gateway::StrategyRevocation>,
    // Durable, contract-bound STOPs not yet reflected in the economic log.
    ends: BTreeMap<StrategyId, (Digest, Digest)>,
    // Preserve original command order if several appends failed together.
    unconfirmed: Vec<String>,
    invalid: bool,
}

impl ScopedStops {
    fn snapshot_tags(&self) -> Json {
        Json::array(self.restart_tags.iter().map(|id| Json::str(id.as_str())).collect())
    }
}

// A second STOP for the same strategy does not change the tag set. Its
// snapshot or registry receipt may survive even when the log append failed.
fn verify_stop_commands(
    snapshot: Option<&Json>,
    registry: Option<&Json>,
    rows: &[gateway::StrategyRevocation],
    domain: &RiskDomainId,
) -> Result<()> {
    let mismatch = || EconError::InvalidInput("scoped STOP command evidence disagrees".into());
    let head = snapshot.and_then(|doc| doc.get("last_command_id"));
    let local = rows.iter().filter(|row| &row.risk_domain == domain);
    if let Some(command) = head {
        let id = command.as_str().ok_or_else(mismatch)?;
        if !local.clone().any(|row| row.command_id == id) {
            return Err(mismatch());
        }
    }
    // Legacy snapshots and capital repair can contain tags alone. An
    // explicit pause always wrote both a named snapshot and a STOP receipt.
    let Some(store) = registry else { return Ok(()); };
    let entries = store.get("entries").and_then(Json::as_object).ok_or_else(mismatch)?;
    let mut pauses = entries.iter().filter(|(_, row)| {
        matches!(row.get("stage").and_then(Json::as_str), Some("PAUSING" | "PAUSED" | "RESUMING_PAUSE"))
            || row.get("pause").and_then(Json::as_object).is_some()
    }).peekable();
    if pauses.peek().is_none() { return Ok(()); }
    let latest = local.clone().next_back().ok_or_else(mismatch)?;
    if head.and_then(Json::as_str) != Some(latest.command_id.as_str()) {
        return Err(mismatch());
    }
    let receipts = store.get("stop_receipts").and_then(Json::as_object).ok_or_else(mismatch)?;
    for (tag, entry) in pauses {
        let key = if entry.str_field("stage")? == "PAUSING" { "pause_intent" } else { "pause" };
        let id = entry.get(key).ok_or_else(mismatch)?.str_field("stop_command_id")?;
        let receipt = receipts.get(id).ok_or_else(mismatch)?;
        if receipt.str_field("strategy")? != tag.as_str()
            || !receipt.get("reply").ok_or_else(mismatch)?.bool_field("durable_ack")?
        {
            return Err(mismatch());
        }
    }
    let logged: BTreeMap<_, _> = local.map(|row| (row.command_id.as_str(), row)).collect();
    for (id, receipt) in receipts {
        let row = logged.get(id.as_str()).ok_or_else(mismatch)?;
        if receipt.str_field("strategy")? != row.strategy_tag || receipt.str_field("reason")? != row.reason {
            return Err(mismatch());
        }
    }
    Ok(())
}

#[test]
fn pause_stop_evidence_detects_interrupted_same_tag_stop() {
    let domain = RiskDomainId::new("paper").unwrap();
    let row = gateway::StrategyRevocation {
        command_id: "pause".into(), strategy_tag: "A".into(), capital_stop: None,
        risk_domain: domain.clone(), authenticated_session: "session".into(), auth_generation: 1,
        writer_capability: "cap".into(), writer_id: "writer".into(), reason: "intent".into(), mono_ns: 1,
    };
    let later = gateway::StrategyRevocation {
        command_id: "later".into(), reason: "emergency".into(), ..row.clone()
    };
    let tags = Json::object().set("strategies", Json::array(vec![Json::str("A")]));
    let snapshot = tags.clone().set("last_command_id", Json::str("pause"));
    let updated = tags.clone().set("last_command_id", Json::str("later"));
    let first = std::slice::from_ref(&row);
    let both = [row.clone(), later];
    assert!(verify_stop_commands(Some(&tags), None, first, &domain).is_ok());
    assert!(verify_stop_commands(Some(&updated), None, first, &domain).is_err());
    for stage in ["PAUSING", "PAUSED", "RESUMING_PAUSE"] {
        let key = if stage == "PAUSING" { "pause_intent" } else { "pause" };
        let entry = Json::object().set("stage", Json::str(stage))
            .set(key, Json::object().set("stop_command_id", Json::str("pause")));
        let receipt = Json::object().set("strategy", Json::str("A")).set("reason", Json::str("intent"))
            .set("reply", Json::object().set("durable_ack", Json::Bool(true)));
        let receipts = Json::object().set("pause", receipt.clone());
        let store = Json::object().set("entries", Json::object().set("A", entry))
            .set("stop_receipts", receipts.clone());
        let check = |doc, rows: &[gateway::StrategyRevocation]| {
            verify_stop_commands(Some(doc), Some(&store), rows, &domain)
        };
        assert!(check(&snapshot, first).is_ok());
        assert!(check(&tags, first).is_err());
        assert!(check(&updated, first).is_err());
        assert!(check(&snapshot, &both).is_err());
        // A fully logged emergency STOP is authoritative even before its reply.
        assert!(check(&updated, &both).is_ok());
        let extra = receipts.set("later", receipt.set("reason", Json::str("emergency")));
        let interrupted = store.set("stop_receipts", extra);
        assert!(verify_stop_commands(Some(&snapshot), Some(&interrupted), first, &domain).is_err());
    }
}

fn load_strategy_stops(rt: &mut Runtime, restart: bool) -> Result<()> {
    rt.scoped_stops.invalid = true;
    let log = rt.config.status_file.with_extension("strategy-revocations.jsonl");
    let snapshot = rt.config.status_file.with_extension("strategy-stops.json");
    let rows = gateway::load_revocations(&log).map_err(EconError::InvalidInput)?;
    let (_, applied) = rt.gateway.install_revocations_with_tags(&rows);
    let logged = applied.into_iter().map(StrategyId::new).collect::<Result<BTreeSet<_>>>()?;
    rt.stopped_strategies.extend(logged.iter().cloned());
    let snapshot_doc = match std::fs::read_to_string(&snapshot) {
        Ok(text) => Some(Json::parse(text.trim_start_matches('\u{feff}'))?),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(EconError::InvalidInput(format!("strategy stop state unavailable: {err}"))),
    };
    verify_stop_commands(snapshot_doc.as_ref(), rt.lifecycle.as_ref().map(lifecycle::Manager::stop_evidence),
        &rows, &rt.risk_domain)?;
    let mut recoverable = BTreeSet::new();
    for row in rows {
        if row.risk_domain == rt.risk_domain {
            let strategy = StrategyId::new(&row.strategy_tag)?;
            // Only the latest record for a missing tag can explain the cut.
            recoverable.remove(&strategy);
            if let Some((target, _)) = row.capital_stop {
                if capital_stop_target(rt, &strategy) == Some(target) {
                    rt.scoped_stops.ends.insert(strategy.clone(), row.capital_stop.expect("matched target"));
                    recoverable.insert(strategy);
                }
            }
        }
        // Preserve foreign IDs too. The shared log reader rejects duplicates
        // even when only one of the two records belongs to this domain.
        rt.scoped_stops.commands.insert(row.command_id.clone(), row);
    }

    let mut saved = BTreeSet::new();
    let missing = snapshot_doc.is_none();
    if let Some(doc) = snapshot_doc {
        if doc.str_field("schema")? != "myrmeon-strategy-stops/1" {
            return Err(EconError::InvalidInput("invalid strategy STOP schema".into()));
        }
        let tags = doc.get("strategies").and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidInput("invalid strategy STOP list".into()))?;
        for tag in tags {
            saved.insert(StrategyId::new(tag.as_str()
                .ok_or_else(|| EconError::InvalidInput("invalid strategy STOP tag".into()))?)?);
        }
    }
    if (missing && restart && logged.is_empty()) || !saved.is_subset(&logged)
        || !logged.difference(&saved).all(|id| recoverable.contains(id))
    {
        return Err(EconError::InvalidInput("revocation log and STOP set disagree".into()));
    }
    if missing || saved != logged {
        // The append was durable before the derived set. Repair only by adding
        // proved restrictions. Never delete a tag or manufacture a release.
        let tags = Json::array(logged.iter().map(|id| Json::str(id.as_str())).collect());
        let doc = Json::object().set("schema", Json::str("myrmeon-strategy-stops/1"))
            .set("strategies", tags);
        jsonutil::save_durable(&snapshot, &doc)?;
    }
    rt.scoped_stops.restart_tags = logged;
    rt.scoped_stops.invalid = false;
    Ok(())
}

fn capital_stop_target(rt: &Runtime, strategy: &StrategyId) -> Option<Digest> {
    rt.capital_owner.as_ref()?;
    let contract = rt.core().capital().contract(strategy)?;
    Some(capital::stop_target(rt, contract))
}

// The same run envelope also carries the reviewed LIVE capital identity.
// Check the actual current instance on the Service loop immediately before
// closing its gate. Older services reject this envelope as an unknown run.
fn strategy_stop_binding_matches(rt: &Runtime, tag: &str, run: &Json) -> bool {
    const SCHEMA: &str = "myrmeon-capital-stop/1";
    if run.str_field("schema") != Ok(SCHEMA) {
        return lifecycle::bound_run(rt, tag, run).is_ok();
    }
    let Ok(strategy) = StrategyId::new(tag) else { return false };
    let Some(target) = capital_stop_target(rt, &strategy) else { return false };
    *run == Json::object()
        .set("schema", Json::str(SCHEMA))
        .set("target_digest", Json::str(target.hex()))
}

// Retry storage only while the original scoped gate is still closed.
// A failed read-back can follow a successful append, so reconcile the
// complete log before writing. Never discard another durable command.
fn reconcile_stop_log(rt: &Runtime) -> Option<()> {
    let path = rt.config.status_file.with_extension("strategy-revocations.jsonl");
    let rows = gateway::load_revocations(&path).ok()?;
    let present: BTreeSet<_> = rows.iter().map(|r| &r.command_id).collect();
    if rows.iter().any(|r| rt.scoped_stops.commands.get(&r.command_id) != Some(r))
        || rt.scoped_stops.commands.keys().any(|id| {
            !rt.scoped_stops.unconfirmed.contains(id) && !present.contains(id)
        })
    {
        return None;
    }
    // The tag snapshot covers the whole domain. Reconcile every missing
    // record before reporting that any durable pair can survive restart.
    for id in &rt.scoped_stops.unconfirmed {
        let row = rt.scoped_stops.commands.get(id)?;
        if present.contains(id) { continue; }
        let strategy = StrategyId::new(&row.strategy_tag).ok()?;
        let target = gateway::StopTarget::strategy(&strategy);
        if row.risk_domain != rt.risk_domain || !rt.stopped_strategies.contains(&strategy)
            || !rt.gateway.stop_records().iter().any(|stop| stop.target == target)
            || row.capital_stop.is_some_and(|(bound, _)| capital_stop_target(rt, &strategy) != Some(bound))
        {
            return None;
        }
        gateway::persist_revocation(&path, row).ok()?;
    }
    gateway::sync_revocations(&path).ok()?;
    let stored = gateway::load_revocations(&path).ok()?;
    if stored.len() != rt.scoped_stops.commands.len()
        || stored.iter().any(|r| rt.scoped_stops.commands.get(&r.command_id) != Some(r))
    {
        return None;
    }
    Some(())
}

fn retry_stop_persistence(rt: &Runtime) -> Option<()> {
    reconcile_stop_log(rt)?;
    let tags = rt.scoped_stops.snapshot_tags();
    let doc = Json::object().set("schema", Json::str("myrmeon-strategy-stops/1"))
        .set("strategies", tags);
    jsonutil::save_durable(&rt.config.status_file.with_extension("strategy-stops.json"), &doc).ok()
}

fn replay_scoped_stop(
    rt: &mut Runtime,
    command: &ControlCommand,
    strategy: &StrategyId,
    reason: &str,
    identity: Option<(Digest, Digest)>,
) -> Option<Json> {
    let id = &command.command_id;
    let unavailable = || control_result(id, "DEGRADED", "STOP_RECEIPT_UNAVAILABLE")
        .set("durable_ack", Json::Bool(false));
    let Some(row) = rt.scoped_stops.commands.get(id).cloned() else {
        let prior = lifecycle::replay_stop(rt, id, strategy, reason)?;
        // A lifecycle receipt without its log row cannot attest to capital STOP.
        return Some(if identity.is_some() || rt.scoped_stops.invalid { unavailable() } else { prior });
    };
    if row.risk_domain != rt.risk_domain || row.strategy_tag != strategy.as_str()
        || row.reason != reason || row.capital_stop != identity
    {
        return Some(control_result(id, "BLOCKED", "IDEMPOTENCY_CONFLICT"));
    }
    if rt.scoped_stops.invalid || (identity.is_none() && rt.scoped_stops.unconfirmed.contains(id)) {
        return Some(unavailable());
    }
    if identity.is_none() {
        // A legacy revocation alone never proves a receipt for a capital contract.
        return Some(lifecycle::replay_stop(rt, id, strategy, reason).unwrap_or_else(unavailable));
    }
    let target = gateway::StopTarget::strategy(strategy);
    if !rt.stopped_strategies.contains(strategy)
        || !rt.gateway.stop_records().iter().any(|stop| stop.target == target)
    {
        return Some(unavailable());
    }
    if rt.scoped_stops.unconfirmed.contains(id) {
        if retry_stop_persistence(rt).is_none() { return Some(unavailable()); }
        rt.scoped_stops.unconfirmed.retain(|old| old != id);
        if let Some(proof) = row.capital_stop {
            rt.scoped_stops.ends.insert(strategy.clone(), proof);
        }
    }
    // Replay only the original scoped fact. A new writer cannot attest to the
    // prior process's worker exit, final checkpoint or current venue outcome.
    let original = gateway::StopRecord {
        target,
        logical_session: row.authenticated_session.clone(),
        auth_generation: row.auth_generation,
        writer_capability: row.writer_capability.clone(),
        reason: row.reason.clone(),
        command_id: id.clone(),
        mono_ns: row.mono_ns,
    };
    Some(protocol::message(protocol::STOP_ACK)
        .set("command_id", Json::str(id))
        .set("scope", Json::str(rt.config.scope.as_str()))
        .set("mode", Json::str(rt.config.mode.as_str()))
        .set("strategy", Json::str(strategy.as_str()))
        .set("reason", Json::str(reason))
        .set("status", Json::str("STOPPED"))
        .set("strategy_stopped", Json::Bool(true))
        .set("memory_gate_closed", Json::Bool(true))
        .set("durable_ack", Json::Bool(true))
        .set("replayed", Json::Bool(true))
        .set("stop_record", original.to_json()))
}

/// I06: strategy-tag STOP. Closes exactly one real strategy's send authority and leaves
/// other strategies on the same account/lane trading. The durable record is separate from
/// the lane-wide STOP file so a restart keeps only this strategy revoked.
fn handle_strategy_stop(
    runtime: &mut Runtime,
    session_id: u64,
    command: &ControlCommand,
    scope: &str,
    tag: &str,
    reason: &str,
    bound: bool,
) {
    // A bare emergency tag applies to whoever owns that tag at delivery.
    // It must never produce evidence of a reviewed capital contract.
    let receipt = apply_strategy_stop_scoped(runtime, command, scope, tag, reason, bound);
    send_to_id(&runtime.sessions, session_id, &receipt);
}

fn apply_strategy_stop(runtime: &mut Runtime, command: &ControlCommand, scope: &str, tag: &str, reason: &str) -> Json {
    // Internal wind-down has selected the contract on the same owner loop.
    apply_strategy_stop_scoped(runtime, command, scope, tag, reason, true)
}

fn apply_strategy_stop_scoped(
    runtime: &mut Runtime, command: &ControlCommand, scope: &str, tag: &str, reason: &str, bound: bool,
) -> Json {
    let started = std::time::Instant::now();
    let Ok(strategy) = StrategyId::new(tag.to_string()) else {
        return control_result(&command.command_id, "BLOCKED", "INVALID_STRATEGY_TAG");
    };
    let known = lifecycle::managed(runtime,tag) || capital::managed(runtime, &strategy) || runtime.worker_by_strategy.contains_key(&strategy)
        || runtime.stopped_strategies.contains(&strategy);
    if !known {
        return control_result(&command.command_id, "BLOCKED", "UNKNOWN_STRATEGY");
    }
    let identity = if bound {
        capital_stop_target(runtime, &strategy)
            .map(|target| (target, Digest::of_json(&command.to_json())))
    } else { None };
    if let Some(receipt) = replay_scoped_stop(runtime, command, &strategy, reason, identity) {
        return receipt;
    }
    let request = gateway::StrategyStopRequest {
        command_id: command.command_id.clone(),
        strategy_tag: strategy.as_str().to_string(),
        authenticated_session: runtime.gateway.logical_session().to_string(),
        auth_generation: runtime.gateway.auth_generation(),
        writer_capability: runtime.gateway.writer_capability().to_string(),
        target_risk_domain: runtime.risk_domain.clone(),
        permission: gateway::ControlPermission::StopStrategy,
        reason: reason.to_string(),
    };
    let stop_result = runtime.gateway.stop_strategy_control(&request);
    let Ok(outcome) = stop_result else {
        let rejected = stop_result.err().map(|e| e.as_str()).unwrap_or("STOP_REJECTED");
        runtime.diagnostics.append(runtime.config.status_file.with_extension("management.log"),
            &Json::object()
                .set("type", Json::str("STRATEGY_STOP_REJECTED"))
                .set("command_id", Json::str(command.command_id.clone()))
                .set("strategy", Json::str(strategy.as_str().to_string()))
                .set("reason", Json::str(rejected)),
        );
        return control_result(&command.command_id, "BLOCKED", rejected);
    };
    let record = outcome.record.clone();
    // Durable revocation log BEFORE the ACK: a failed fsync keeps the ACK DEGRADED and
    // the in-memory gate closed.
    let revocation_path = runtime
        .config
        .status_file
        .with_extension("strategy-revocations.jsonl");
    runtime.stopped_strategies.insert(strategy.clone());
    let mut revocation = outcome.revocation;
    revocation.capital_stop = identity;
    let prior_complete = runtime.scoped_stops.unconfirmed.is_empty()
        || (!runtime.scoped_stops.invalid && reconcile_stop_log(runtime).is_some());
    let revocation_durable = !runtime.scoped_stops.invalid
        && gateway::persist_revocation(&revocation_path, &revocation).is_ok()
        && prior_complete;
    runtime.scoped_stops.restart_tags.insert(strategy.clone());
    runtime.scoped_stops.commands.insert(command.command_id.clone(), revocation);
    let memory_effective_ns = started.elapsed().as_nanos().min(i64::MAX as u128) as i64;
    // Durable strategy-stop set: fsync + atomic rename + read-back.
    let path = runtime
        .config
        .status_file
        .with_extension("strategy-stops.json");
    let tags = runtime.scoped_stops.snapshot_tags();
    let doc = Json::object()
        .set("schema", Json::str("myrmeon-strategy-stops/1"))
        .set("strategies", tags)
        .set("last_command_id", Json::str(command.command_id.clone()))
        .set("last_reason", Json::str(reason.to_string()))
        .set("updated_ns", Json::int(jsonutil::now_ns()));
    let durable_set = !runtime.scoped_stops.invalid && jsonutil::save_durable(&path, &doc).is_ok();
    let durable_ack = revocation_durable && durable_set;
    if let Some(proof) = identity.filter(|_| durable_ack) {
        runtime.scoped_stops.ends.insert(strategy.clone(), proof);
    }
    // R9 03: the financial STOP fence is already effective. A negotiated managed durable
    // Worker additionally gets the explicit final boundary handshake; the legacy path
    // (UNMANAGED / ASYNC / non-durable) is preserved exactly as before.
    let final_negotiation = begin_final_stop(runtime, &strategy, &command.command_id, durable_ack);
    let (worker_session_detached, worker_transport_closed, worker_exit_confirmed, final_states) =
        if final_negotiation {
            // Keep the Worker socket/child for the bounded final protocol but remove the
            // send authority immediately so no further proposal can be admitted.
            runtime.worker_by_strategy.remove(&strategy);
            (
                false,
                false,
                false,
                runtime.final_stops.get(&strategy).map(|state| final_stop_states_json(state, false)),
            )
        } else {
            // Retire exactly the target transport after its send authority is revoked. This
            // wakes both socket directions, but a shutdown result is not proof of process exit.
            // Managed children are reaped independently by lifecycle::stopped.
            let (detached, closed) = match runtime.worker_by_strategy.remove(&strategy) {
                Some(worker_session) => match runtime.sessions.remove(&worker_session) {
                    Some(mut worker) => (true, worker.writer.close_with_reason("STRATEGY_STOP")),
                    None => (false, false),
                },
                None => (false, false),
            };
            lifecycle::stopped(runtime, tag);
            capital::stopped(runtime, &strategy);
            (detached, closed, false, None)
        };
    let ack = protocol::message(protocol::STOP_ACK)
        .set("command_id", Json::str(command.command_id.clone()))
        .set("responsibilities",responsibility::view(runtime,Some(&strategy),Some(durable_ack)))
        .set("status", Json::str(if durable_ack { "STOPPED" } else { "DEGRADED" }))
        .set("scope", Json::str(scope.to_string()))
        .set("strategy", Json::str(strategy.as_str().to_string()))
        .set("mode", Json::str(runtime.config.mode.as_str()))
        .set("reason", Json::str(reason.to_string()))
        .set("memory_gate_closed", Json::Bool(true))
        .set("send_control", Json::str(runtime.send_control))
        .set("gateway_stopped", Json::Bool(runtime.gateway.is_stopped()))
        .set(
            "strategy_stopped",
            Json::Bool(runtime.gateway.is_strategy_stopped(&strategy)),
        )
        // Keep the legacy boolean type, but no longer report process termination from
        // map.remove alone. Consumers can separately verify their own Worker PID exit.
        .set("worker_stopped", Json::Bool(worker_exit_confirmed))
        .set("worker_exit_confirmed", Json::Bool(worker_exit_confirmed))
        .set("worker_session_detached", Json::Bool(worker_session_detached))
        .set("worker_transport_closed", Json::Bool(worker_transport_closed))
        .set("memory_effective_ns", Json::int(memory_effective_ns))
        .set("durable_ack", Json::Bool(durable_ack))
        .set("stop_file", Json::str(path.to_string_lossy().to_string()))
        .set("sent_count", Json::int(runtime.gateway.sent_count() as i64))
        .set("final_stop", final_states.clone().unwrap_or(Json::Null))
        .set("clean_completion", Json::Bool(final_states.as_ref()
            .and_then(|states| states.get("clean_completion")).and_then(Json::as_bool).unwrap_or(false)))
        .set("cross_service_restore_allowed", Json::Bool(final_states.as_ref()
            .and_then(|states| states.get("cross_service_restore_allowed")).and_then(Json::as_bool).unwrap_or(false)))
        .set("stop_record", record.to_json());
    runtime.diagnostics.append(runtime.config.status_file.with_extension("management.log"),
        &Json::object()
            .set("type", Json::str("STRATEGY_STOP"))
            .set("command_id", Json::str(command.command_id.clone()))
            .set("strategy", Json::str(strategy.as_str().to_string()))
            .set("durable_ack", Json::Bool(durable_ack))
            .set("worker_stopped", Json::Bool(worker_exit_confirmed))
            .set("worker_exit_confirmed", Json::Bool(worker_exit_confirmed))
            .set("worker_session_detached", Json::Bool(worker_session_detached))
            .set("worker_transport_closed", Json::Bool(worker_transport_closed))
            .set("final_negotiation", Json::Bool(final_negotiation))
            .set("final_stop", final_states.unwrap_or(Json::Null)),
    );
    let ack = if lifecycle::save_stop(runtime,&command.command_id,&strategy,reason,&ack).is_err() {
        ack.set("status",Json::str("DEGRADED")).set("durable_ack",Json::Bool(false)).set("receipt_error",Json::str("STOP_RECEIPT_PERSIST_FAILED"))
    } else {ack};
    if ack.bool_field("durable_ack") != Ok(true) {
        runtime.scoped_stops.unconfirmed.push(command.command_id.clone());
    }
    write_status(runtime);
    ack
}

/// R01/R04 recovery: only a completed restore plus a trusted, consumed approval may reopen.
fn handle_request_recovery(
    runtime: &mut Runtime,
    session_id: u64,
    command: &ControlCommand,
    approval_ref: Option<&str>,
) {
    let deny = |runtime: &Runtime, reason: &str| {
        let result = runtime.restore.with_proof(control_result(&command.command_id, "BLOCKED", reason))
            .set(
                "economic_restore_complete",
                Json::Bool(runtime.economic_restore_complete),
            )
            .set("recovery_correction_end", Json::int(runtime.restore.correction_end as i64))
    .set("reconciled_in_memory", Json::Bool(runtime.restore.reconciled_in_memory))
    .set("restore_reason", Json::str(runtime.restore.reason.clone()))
            .set(
                "gateway_stopped",
                Json::Bool(runtime.gateway.is_stopped()),
            );
        send_to_id(&runtime.sessions, session_id, &result);
        runtime.diagnostics.append(runtime.config.status_file.with_extension("management.log"),
            &Json::object()
                .set("type", Json::str("RECOVERY_REFUSED"))
                .set("command_id", Json::str(command.command_id.clone()))
                .set("reason", Json::str(reason))
                .set(
                    "approval_ref",
                    match approval_ref {
                        Some(value) => Json::str(value.to_string()),
                        None => Json::Null,
                    },
                ),
        );
    };
    if runtime.margin_read_only {
        deny(runtime, SHARED_MARGIN_READ_ONLY);
        return;
    }
    if !runtime.config.allow_auto_recovery {
        deny(runtime, "RECOVERY_DISABLED");
        return;
    }
    if !runtime.economic_restore_complete {
        deny(runtime, "ECONOMIC_RESTORE_REQUIRED");
        return;
    }
    let Some(store_path) = runtime.config.recovery_approval_file.clone() else {
        deny(runtime, ApprovalFailure::StoreMissing.as_str());
        return;
    };
    let stream_id = recovery::RecoveryConfig::stream_id_for_risk_domain(&runtime.config.risk_domain);
    let now_ns = jsonutil::now_ns();
    let consumed = match consume_scoped_approval(
        &store_path,
        approval_ref.unwrap_or_default(),
        &runtime.config.scope,
        runtime.config.mode,
        &runtime.config.risk_domain,
        &stream_id,
        &command.command_id,
        now_ns,
        None,
    ) {
        Ok(consumed) => consumed,
        Err(failure) => {
            deny(runtime, failure.as_str());
            return;
        }
    };
    let approval_ref = consumed.str_field("approval_ref").unwrap_or_default();
    // This approval attests economic reconciliation. Only an independently
    // authorized sending operation may change the control state or its durable files.
    let auth_generation = runtime.gateway.auth_generation();
    let result = control_result(&command.command_id, "RECOVERED", "RECOVERY_ACCEPTED")
        .set(
            "auth_generation",
            Json::int(auth_generation as i64),
        )
        .set(
            "gateway_auth_generation",
            Json::int(runtime.gateway.auth_generation() as i64),
        )
        .set("gateway_resumed", Json::Bool(!runtime.gateway.is_stopped()))
        .set("approval_ref", Json::str(approval_ref.to_string()))
        .set(
            "approval_store",
            Json::str(store_path.to_string_lossy().to_string()),
        )
        .set("approval_consumed", consumed.clone())
        .set(
            "economic_restore_complete",
            Json::Bool(runtime.economic_restore_complete),
        )
        .set(
            "durable_prefix",
            Json::int(runtime.restore.durable_prefix as i64),
        )
        .set("stop_file_removed", Json::Bool(false))
        .set("send_control", Json::str(runtime.send_control));
    let result = runtime.restore.with_proof(result);
    runtime.diagnostics.append(runtime.config.status_file.with_extension("management.log"),
        &Json::object()
            .set("type", Json::str("RECOVERY_ACCEPTED"))
            .set("command_id", Json::str(command.command_id.clone()))
            .set("approval_ref", Json::str(approval_ref.to_string()))
            .set("auth_generation", Json::int(auth_generation as i64))
            .set(
                "gateway_auth_generation",
                Json::int(runtime.gateway.auth_generation() as i64),
            )
            .set(
                "durable_prefix",
                Json::int(runtime.restore.durable_prefix as i64),
            ),
    );
    send_to_id(&runtime.sessions, session_id, &result);
    write_status(runtime);
}

#[cfg(feature="interval")]
mod controlled_series;
fn trusted_execution_authorization(runtime:&Runtime, strategy:&StrategyId) -> Option<myrmeon_core::strategy::ExecutionAuthorization> {
    if capital::managed(runtime, strategy) { return capital::execution_authorization(runtime, strategy); }
    if lifecycle::managed(runtime,strategy.as_str()) { return lifecycle::execution_authorization(runtime,strategy); }
    let mut grant = runtime.config.execution_authorizations.iter().find(|grant| &grant.strategy_id==strategy).cloned()?;
    #[cfg(feature="interval")]
    if runtime.restore.epoch>1 && controlled_series::policy(&runtime.config).is_some() {
        grant.auth_generation=runtime.core().auth_generation();
    }
    if (runtime.config.mode == Mode::Live || client_session::native::enabled(&runtime.config))
        && runtime.restore.epoch > 1 && (runtime.stopped || runtime.restart_grants.contains_key(strategy)) {
        // A stopped lane can prepare the pinned strategy. Only a consumed strategy-specific
        // reauthorization enables this generation, and the proposal gate also checks the session.
        grant.auth_generation = runtime.core().auth_generation();
    }
    Some(grant)
}

// Only a static sibling in this same recovered writer can bridge the
// generation step made by the first scoped approval. This is an installation
// and readiness witness only. Never use it as an execution authorization.
fn pending_static_restart(rt: &Runtime, strategy: &StrategyId) -> bool {
    rt.restore.epoch > 1 && rt.send_control == "SCOPED_RESTART_AUTHORIZED"
        && client_session::native::enabled(&rt.config)
        && !rt.restart_grants.is_empty() && !rt.restart_grants.contains_key(strategy)
        && !rt.stopped && !rt.core().is_stopped() && !rt.stopped_strategies.contains(strategy)
        && !rt.config.has_manual_book() && rt.config.single_contract.is_none()
        && !rt.config.live_strategy_expiries.contains_key(strategy)
        && !capital::managed(rt, strategy) && !lifecycle::managed(rt, strategy.as_str())
        && rt.config.execution_authorizations.iter().any(|g| &g.strategy_id == strategy)
}

fn static_restart_witness(installed: Option<u64>, current: u64, pending: bool) -> Option<u64> {
    installed.filter(|&g| g != 0 && (g == current || pending && g.checked_add(1) == Some(current)))
}

fn scoped_restart_matches(
    grants: &BTreeMap<StrategyId, (Digest, Digest)>, strategy: &StrategyId,
    manifest: Option<Digest>, program: Option<Digest>, ready: Option<u64>, current: u64,
) -> bool {
    ready == Some(current) && grants.get(strategy)
        .is_some_and(|(m, p)| manifest == Some(*m) && program == Some(*p))
}

#[test]
fn native_static_restart_requires_each_siblings_own_approval() {
    let a = StrategyId::new("first").unwrap();
    let b = StrategyId::new("second").unwrap();
    let m = Digest::of(b"manifest");
    let p = Digest::of(b"program");
    // Identical program pins cannot let A's approval qualify B, even if B
    // reconnects with a verified current-generation image.
    let mut grants = BTreeMap::from([(a.clone(), (m, p))]);
    let permits = |grants: &BTreeMap<_, _>, strategy, ready| {
        scoped_restart_matches(grants, strategy, Some(m), Some(p), ready, 8)
    };
    assert!(permits(&grants, &a, Some(8)));
    let earlier = static_restart_witness(Some(7), 8, true);
    let rejoined = static_restart_witness(Some(8), 8, true);
    assert_eq!(earlier, Some(7));
    assert_eq!(rejoined, Some(8));
    assert!(!permits(&grants, &b, earlier));
    assert!(!permits(&grants, &b, rejoined));
    for stale in [None, Some(0), Some(6), Some(9), Some(u64::MAX)] {
        assert_eq!(static_restart_witness(stale, 8, true), None);
    }
    assert_eq!(static_restart_witness(Some(7), 8, false), None);
    grants.insert(b.clone(), (m, p));
    assert!(!permits(&grants, &b, earlier));
    assert!(permits(&grants, &b, rejoined));
    assert!(!scoped_restart_matches(&grants, &b, Some(m), Some(m), rejoined, 8));
    assert!(!scoped_restart_matches(&grants, &b, Some(p), Some(p), rejoined, 8));
}

/// A protected one-use approval authorizes exactly one installed strategy.
fn start_recovered_strategy(runtime: &mut Runtime, command: &ControlCommand,
    tag: Option<&str>, approval: Option<&str>) -> Json {
    let deny = |reason: &str| control_result(&command.command_id, "BLOCKED", reason);
    let loopback = |addr: &str| addr.parse::<std::net::SocketAddr>().is_ok_and(|s| s.ip().is_loopback());
    let local_pg = runtime.config.recovery.as_ref().and_then(|r| r.get("pg")).and_then(|pg| pg.get("host"))
        .and_then(Json::as_str).and_then(|host| host.parse::<std::net::IpAddr>().ok()).is_some_and(|ip| ip.is_loopback());
    let live = runtime.config.mode == Mode::Live;
    let paper = runtime.config.mode == Mode::Paper && runtime.config.binance.is_none() && loopback(&runtime.config.venue_addr) && local_pg;
    // A reviewed account may resume observation and manual orders. Its
    // historical funded strategies must never use a static restart grant.
    if runtime.config.has_manual_book() { return deny("FRESH_CONTRACT_REQUIRED"); }
    let native = client_session::native::enabled(&runtime.config);
    let controlled = native && runtime.config.mode == Mode::LiveControlled && local_pg;
    if !(live || paper || controlled) || runtime.restore.epoch <= 1 || !loopback(&runtime.config.journal_addr)
        || runtime.restore.previous_writer.is_none() || runtime.restore.current_writer.is_none() {
        return deny(if live { "LIVE_RESTART_WITNESS_REQUIRED" } else { "ORDINARY_PAPER_RESTART_POLICY_REQUIRED" });
    }
    let maintenance = native.then(|| client_session::native::restart::maintenance(runtime)).flatten();
    if native && (!matches!(runtime.client_session, client_session::Session::NativeConfirmed(_))
        || !shutdown::durable_head(runtime) || !runtime.restore.reconciled_in_memory
        || runtime.restore.personal_liability_only || runtime.journal_integrity_fault.is_some())
    {
        return deny("NATIVE_CLIENT_ID_RANGE_UNCONFIRMED");
    }
    if maintenance.is_none() && (!matches!(runtime.send_control, "AWAITING_SEND_GRANT" | "SCOPED_RESTART_AUTHORIZED")
        || runtime.config.stop_file.try_exists().unwrap_or(true) || runtime.core().is_stopped()) {
        return deny("CONTROL_STATE_BLOCKS_REAUTHORIZATION");
    }
    if !runtime.economic_restore_complete || runtime.core().has_unresolved_settlement()
        || journal_admission_blocked(runtime) || runtime.backpressure || runtime.gateway_disconnected {
        return deny("DURABLE_RECONCILIATION_REQUIRED");
    }
    let Some(diagnostics) = &runtime.restore.diagnostics else { return deny("MISSING_RECONCILIATION"); };
    let Some(account) = diagnostics.get("account_witness_digest").and_then(Json::as_str) else {
        return deny("INDEPENDENT_ACCOUNT_WITNESS_REQUIRED");
    };
    let Some(strategy) = tag.and_then(|tag| StrategyId::new(tag).ok()) else { return deny("RESTART_STRATEGY_REQUIRED"); };
    if native && (capital::managed(runtime, &strategy) || runtime.config.single_contract.is_some()
        || !runtime.config.execution_authorizations.iter().any(|g| g.strategy_id == strategy)) {
        return deny("FRESH_CONTRACT_REQUIRED");
    }
    if live && runtime.config.live_strategy_expiries.contains_key(&strategy) {
        return deny("FRESH_CONTRACT_REQUIRED");
    }
    if runtime.stopped_strategies.contains(&strategy) || runtime.restart_grants.contains_key(&strategy) {
        return deny("STRATEGY_STOPPED_OR_GRANT_ALREADY_INSTALLED");
    }
    let Some(session) = runtime.worker_by_strategy.get(&strategy).and_then(|id| runtime.sessions.get(id)) else {
        return deny("STRATEGY_STATE_REQUIRED");
    };
    let current = runtime.core().auth_generation();
    let expected_ready = if native {
        if session.strategy.as_ref() != Some(&strategy) { return deny("STRATEGY_STATE_REQUIRED"); }
        static_restart_witness(session.installed_auth_generation, current, pending_static_restart(runtime, &strategy))
    } else { Some(current) };
    let Some(manifest) = session.manifest_digest.filter(|_| expected_ready.is_some()
        && session.ready_generation == expected_ready) else { return deny("STRATEGY_STATE_REQUIRED"); };
    let Some(program) = session.program_digest else { return deny("STRATEGY_PROGRAM_REQUIRED"); };
    let worker = session.id;
    if native && (session.reader_closed.load(Ordering::Acquire)
        || runtime.config.live_programs.get(&strategy) != Some(&program)
        || !runtime.config.execution_authorizations.iter().any(|g| g.strategy_id == strategy && g.manifest_digest == manifest))
    { return deny("NATIVE_CLIENT_ACTIVATION_MISMATCH"); }
    if !fresh_execution_source(runtime, session) {
        return deny("FRESH_EXECUTION_SOURCE_REQUIRED");
    }
    let first = runtime.restart_grants.is_empty();
    let Some(next) = (if first { current.checked_add(1) } else { Some(current) }) else { return deny("GENERATION_EXHAUSTED"); };
    let mut policy = Json::object().set("account", Json::str(&runtime.config.account))
        .set("strategy", Json::str(strategy.as_str())).set("manifest", Json::str(manifest.hex()))
        .set("program_digest", Json::str(program.hex()))
        .set("previous_epoch", Json::int((runtime.restore.epoch - 1) as i64)).set("epoch", Json::int(runtime.restore.epoch as i64))
        .set("generation", Json::int(next as i64));
    if let Some(digest) = runtime.config.live_config_digest { policy = policy.set("approved_lane_sha256",Json::str(digest.hex())); }
    let recovery = Json::object().set("previous_writer", Json::str(runtime.restore.previous_writer.as_deref().unwrap()))
        .set("current_writer", Json::str(runtime.restore.current_writer.as_deref().unwrap()))
        .set("previous_durable_prefix", Json::int(runtime.restore.durable_prefix as i64))
        .set("previous_durable_digest", Json::str(runtime.restore.durable_digest.as_deref().unwrap_or("")))
        .set("correction_end", Json::int(runtime.restore.correction_end as i64))
        .set("account_witness_digest", Json::str(account))
        .set("started_utc_ns", Json::int(runtime.start_wall));
    let Some(store) = &runtime.config.recovery_approval_file else { return deny("APPROVAL_STORE_MISSING"); };
    if let Some(digest) = maintenance {
        policy = policy.set("maintenance_stop_sha256", Json::str(digest.hex()));
    }
    let expected = Json::object().set("policy", policy).set("recovery", recovery);
    let consumed = match consume_scoped_approval(store, approval.unwrap_or(""), &runtime.config.scope,
        runtime.config.mode, &runtime.config.risk_domain, runtime.journal.stream_id(), &command.command_id,
        runtime.authority.utc_now_ns(), Some(&expected)) {
        Ok(row) => row,
        Err(error) => return deny(error.as_str()),
    };
    if let Some(stop) = maintenance {
        let expires = consumed.int_field("expires_at_ns").unwrap_or(0);
        if !client_session::native::restart::begin(runtime, stop, worker, manifest, program, next, expires) {
            return deny("MAINTENANCE_STOP_CHANGED");
        }
        return control_result(&command.command_id, "PENDING", "AWAITING_MAINTENANCE_END")
            .set("strategy", Json::str(strategy.as_str())).set("generation", Json::int(next as i64));
    }
    if native {
        runtime.sessions.get_mut(&worker).unwrap().ready_generation = Some(next);
    }
    #[cfg(feature="interval")]
    if live && runtime.config.rolling_source.is_some() {
        // Only the exact ready Worker that consumed approval can cross this boundary.
        let id=runtime.worker_by_strategy[&strategy];
        runtime.sessions.get_mut(&id).unwrap().ready_generation=Some(next);
        runtime.interval_paper.as_mut().unwrap().advance_recovery_cut(runtime.authority.utc_now_ns());
    }
    install_scoped_restart(runtime, &strategy, manifest, program, next, first);
    if native { client_session::advance(runtime, &[]); }
    let reply = control_result(&command.command_id, "AUTHORIZED", if live { "LIVE_SEND_REAUTHORIZATION_CONSUMED" }
        else if controlled { "CONTROLLED_SEND_REAUTHORIZATION_CONSUMED" } else { "PAPER_RESTART_APPROVAL_CONSUMED" })
        .set("strategy", Json::str(strategy.as_str())).set("generation", Json::int(next as i64));
    runtime.diagnostics.append(runtime.config.status_file.with_extension("management.log"), &reply);
    write_status(runtime);
    reply
}

fn fresh_execution_source(runtime: &Runtime, session: &Session) -> bool {
    let fresh=|instrument:&InstrumentId| {
        runtime.execution_book_sources.get(instrument).is_some_and(|(id, deadline)| {
            Instant::now() < *deadline && runtime.sessions.get(id).is_some_and(|reader| {
                #[cfg(feature="interval")]
                if reader.reader_closed.load(std::sync::atomic::Ordering::Acquire){return false;}
                reader.role == PeerRole::Reader
            })
        }) && runtime.execution_books.get(instrument).is_some_and(|book| !book.bids.is_empty() && !book.asks.is_empty())
    };
    #[cfg(feature="interval")]
    if runtime.config.rolling_source.is_some() && (runtime.config.mode==Mode::Live || controlled_series::managed(&runtime.config)) {
        let now=runtime.authority.utc_now_ns();
        return runtime.interval_paper.as_ref().is_some_and(|pin| session.strategy.as_ref()==Some(&pin.strategy)
            && pin.fresh_rolling_pair(now,|id,max_age| {
                if !fresh(id) { return None; }
                let book=runtime.execution_books.get(id)?;
                let cut=&book.cut_ref;
                let at=cut.occurred_at_ns?;
                if at>now || cut.received_at_ns>now || cut.available_at_ns>now || cut.original_deadline_ns<=now
                    || now.saturating_sub(at.min(cut.received_at_ns))>=max_age
                    || book.bids.first()?.price>=book.asks.first()?.price { return None; }
                Some(cut.source_generation)
            }));
    }
    session.execution_instrument.as_ref().is_some_and(fresh)
}

fn install_scoped_restart(runtime: &mut Runtime, strategy: &StrategyId, manifest: Digest,
    program: Digest, next: u64, first: bool) {
    runtime.restart_grants.insert(strategy.clone(), (manifest, program));
    if first {
        runtime.core_mut().set_auth_generation(next);
        runtime.gateway.set_auth_generation(next);
        runtime.gateway.resume();
        runtime.stopped = false;
        runtime.send_control = "SCOPED_RESTART_AUTHORIZED";
    }
    capital::recovery_authorized(runtime, strategy, first);
}

fn deadline_seal(runtime:&Runtime, payload:&Json) -> String {
    use myrmeon_core::sha256::{hex,hmac_sha256};
    hex(&hmac_sha256(runtime.config.control_token.as_bytes(),&payload.canonical_bytes()))
}

/// The authenticated Reader stamps publication before enqueue. The Service seals this
/// origin, exact trigger and target session once; workers can only echo the issued ticket.
fn issue_deadline(runtime:&Runtime,session:&Session,reader_utc:Option<i64>,cut:Option<&myrmeon_core::event::ExactCutRef>,events:&[NormalizedMarketEvent],typed:Option<(&LogicalTime,Option<&MarketCut>)>)->Json {
    let now=runtime.authority.now().ticks_ns;
    let origin=match reader_utc {
        Some(wall) => (runtime.start_mono as i128 + wall as i128 - runtime.start_wall as i128).min(now as i128),
        None if session.declared_window_ns.is_none() => now as i128, // legacy Reader protocol: first Service visibility
        None => return Json::Null,
    };
    let window=session.declared_window_ns.unwrap_or(runtime.config.order_deadline_ns);
    let Ok(deadline)=i64::try_from(origin + window as i128) else {return Json::Null};
    let Some(strategy)=&session.strategy else {return Json::Null};
    let mut payload=Json::object().set("schema",Json::str("myrmeon-order-validity/1"))
        .set("strategy",Json::str(strategy.as_str())).set("manifest",Json::str(session.manifest_digest.unwrap_or(Digest::ZERO).hex()))
        .set("session",Json::int(session.id as i64)).set("generation",Json::int(runtime.core().auth_generation() as i64))
        .set("stream",Json::str(runtime.risk_domain.as_str())).set("epoch",Json::int(runtime.restore.epoch as i64))
        .set("deadline_mono_ns",Json::int(deadline)).set("typed",Json::Bool(typed.is_some()))
        .set("cut",cut.map(|r|Json::str(r.digest().hex())).unwrap_or(Json::Null))
        .set("occurrences",Json::array(if typed.is_some() {events.iter().map(|e|Json::str(e.logical_occurrence())).collect()} else {Vec::new()}));
    // The original cut identity and the trigger's monotonic order window remain
    // unchanged. Authenticate the *actual* typed observation and exact priced book
    // separately, including an explicit null when no valid book was dispatched.
    if let Some((time,book)) = typed {
        payload = payload.set("execution_observed_ns", Json::int(time.ticks_ns))
            .set("execution_timeline", Json::str(time.timeline_id.as_str()))
            .set("execution_ref", book.map_or(Json::Null, |book|
                Json::str(protocol::execution_price_ref(book,runtime.config.product).hex())));
    }
    if capital::requires_dispatch_release(runtime) || capital::independent_worker(runtime, strategy) {
        let lease = capital::placement_lease(runtime, strategy, session.id)
            .or_else(|| independent_spot::candidate(runtime, strategy, session.id, None));
        #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
        let lease = lease.or_else(|| capital::cold_sale::dispatch_lease(runtime, strategy, session.id));
        if let Some(lease) = lease {
            payload = payload.set("capital_send_lease", Json::str(lease.hex()));
        }
    }
    Json::object().set("seal",Json::str(deadline_seal(runtime,&payload))).set("payload",payload)
}

struct VerifiedOrderValidity {
    deadline_mono_ns: i64,
    typed: Option<(LogicalTime,Option<Digest>)>,
    capital_send_lease: Option<Digest>,
}

/// Parse the authenticated typed extension only after the seal/session checks. A
/// malformed or old typed ticket must not silently fall back to the old book time.
fn typed_execution_evidence(payload: &Json, cut: &myrmeon_core::event::ExactCutRef) -> Option<(LogicalTime,Option<Digest>)> {
    let at = payload.int_field("execution_observed_ns").ok()?;
    let timeline = payload.str_field("execution_timeline").ok()?;
    if timeline != cut.logical_time.timeline_id.as_str()
        || at < cut.logical_time.ticks_ns || at < cut.available_at_ns { return None; }
    let pin = match payload.get("execution_ref")? {
        Json::Null => None,
        value => Some(Digest::parse_hex(value.as_str()?).ok()?),
    };
    Some((LogicalTime::new(cut.logical_time.timeline_id.clone(),at),pin))
}

fn typed_execution_matches(pin: Option<Digest>, dependencies: &[Digest]) -> bool {
    pin.is_some_and(|id| dependencies.len() == 1 && dependencies[0] == id)
}

fn verified_deadline(runtime:&Runtime,session_id:u64,proposal:&DecisionProposal,message:&Json)->Option<VerifiedOrderValidity> {
    let session=runtime.sessions.get(&session_id)?;
    let ticket=message.get("order_validity")?;
    let payload=ticket.get("payload")?;
    let seal=ticket.str_field("seal").ok()?;
    if !myrmeon_core::sha256::constant_time_eq(seal.as_bytes(),deadline_seal(runtime,payload).as_bytes())
        || payload.int_field("session").ok()? != session_id as i64 || payload.int_field("epoch").ok()? != runtime.restore.epoch as i64
        || payload.str_field("stream").ok()? != runtime.risk_domain.as_str()
        || payload.str_field("strategy").ok()? != proposal.strategy_instance.as_str()
        || payload.int_field("generation").ok()? != proposal.auth_generation as i64
        || payload.str_field("manifest").ok()? != session.manifest_digest?.hex() { return None; }
    if let Some(cut)=payload.get("cut").and_then(Json::as_str) {
        if cut!=proposal.cut_ref.digest().hex() {return None;}
    }
    let typed = payload.bool_field("typed").ok()?;
    // The normal Worker uses a separate schedule namespace for typed triggers.
    // Do not let a misplaced cut-only ticket validate a typed decision.
    if typed != (proposal.trigger_key.schedule_digest == Digest::of(b"myrmeon-typed-source-schedule/1")) { return None; }
    if typed && !payload.get("occurrences")?.as_array()?.iter()
        .any(|key| key.as_str()==Some(proposal.trigger_key.canonical_occurrence_key.as_str())) {return None;}
    let typed = if typed { Some(typed_execution_evidence(payload,&proposal.cut_ref)?) } else { None };
    if session.declared_window_ns.is_some() {
        let grant=trusted_execution_authorization(runtime,&proposal.strategy_instance)?;
        if grant.auth_generation!=proposal.auth_generation || grant.manifest_digest!=session.manifest_digest? {return None;}
    }
    let capital_send_lease = payload.get("capital_send_lease").and_then(Json::as_str)
        .and_then(|value| Digest::parse_hex(value).ok());
    Some(VerifiedOrderValidity { deadline_mono_ns: payload.int_field("deadline_mono_ns").ok()?, typed, capital_send_lease })
}

fn handle_worker_install(runtime: &mut Runtime, session_id: u64, message: &Json) -> bool {
    if runtime.margin_read_only {
        send_to_id(&runtime.sessions, session_id, &protocol::error_message(SHARED_MARGIN_READ_ONLY,
            "historical shared margin account is open for reports and reconciliation only"));
        return true;
    }
    let Ok(strategy) = message
        .get("strategy")
        .and_then(Json::as_str)
        .ok_or_else(|| EconError::InvalidJson("missing strategy".into()))
        .and_then(StrategyId::new)
    else {
        send_to_id(
            &runtime.sessions,
            session_id,
            &protocol::error_message("BAD_INSTALL", "invalid strategy"),
        );
        return true;
    };
    let capital_managed = capital::managed(runtime, &strategy);
    let installed = capital_managed || runtime
        .config
        .allocations
        .iter()
        .any(|(id, _, _)| id == strategy.as_str());
    if !installed {
        send_to_id(
            &runtime.sessions,
            session_id,
            &protocol::error_message("NOT_INSTALLED", "strategy is not installed in this domain"),
        );
        return true;
    }
    let Ok(manifest) = message
        .get("manifest")
        .ok_or_else(|| EconError::InvalidJson("missing manifest".into()))
        .and_then(myrmeon_core::strategy::StrategyManifest::from_json)
    else {
        send_to_id(
            &runtime.sessions,
            session_id,
            &protocol::error_message("BAD_MANIFEST", "invalid manifest"),
        );
        return true;
    };
    if let Err(err) = manifest.verify().and_then(|_| manifest.check_service_eligibility()) {
        send_to_id(
            &runtime.sessions,
            session_id,
            &protocol::error_message("MANIFEST_REJECTED", &err.to_string()),
        );
        return true;
    }
    #[cfg(feature="interval")]
    let rejoin=controlled_series::worker_rejoin(runtime,&strategy,message);
    #[cfg(feature="interval")]
    let resume_from=rejoin.or_else(|| controlled_series::prepare(runtime,&strategy,message));
    #[cfg(feature = "interval")]
    {
        let pin = runtime.interval_paper.as_ref().filter(|p| p.strategy == strategy);
        if pin.map_or(protocol::kind(message) == Ok(crate::interval_paper::INSTALL),
            |p| p.install != *message || (runtime.series_worker.is_some() && rejoin.is_none())
                || (p.used && rejoin.is_none()) || (resume_from.is_none() && (p.prior_exposure(runtime.core()) ||
                runtime.core().worker_decision_history(&strategy, &manifest.strategy_version).next().is_some() ||
                (runtime.restore.epoch>1 && (controlled_series::policy(&runtime.config).is_some() || runtime.config.rolling_source.is_some() && runtime.config.mode==Mode::Live))))) {
            send_to_id(&runtime.sessions, session_id, &protocol::error_message(
                "INTERVAL_INSTALL_DENIED", "missing or mismatched interval pin, or prior attempt requires reconciliation"));
            return true;
        }
    }
    let candidate = lifecycle::resume::candidate_grant(runtime, &strategy);
    let paused_resume = candidate.is_some();
    let installed_generation = candidate.as_ref().map_or(runtime.core().auth_generation(), |g| g.auth_generation);
    let mut grant=candidate.or_else(||trusted_execution_authorization(runtime,&strategy));
    // A reconnect after another strategy's first approval installs under
    // the new generation. Leave both the send grant and deadline gate alone.
    if !paused_resume && pending_static_restart(runtime, &strategy) {
        if let Some(pin) = grant.as_mut() { pin.auth_generation = installed_generation; }
    }
    if let Some(contract) = runtime.config.single_contract.as_ref().filter(|contract| contract.strategy == strategy) {
        use myrmeon_core::strategy::{Expr, Operand, Program, RuleAction};
        let valid = manifest.digest() == contract.manifest && message.get("program").is_some_and(|raw| {
            Digest::of_json(raw) == contract.program && Program::from_json(raw).ok().is_some_and(|program| {
                if contract.paper_qty.is_some() {
                    return runtime.config.mode == Mode::Paper && lifecycle::managed(runtime, strategy.as_str())
                        && manifest.mode_compat.iter().any(|m| m == "PAPER")
                        && manifest.order_deadline_ns.is_some() && manifest.native_program_digest.is_none()
                        && runtime.config.sole_execution_grant().is_some_and(|g| g.validate(&manifest).is_ok()
                            && g.auth_generation == runtime.core().auth_generation())
                        && program.digest() == contract.program && program.verify(&manifest).is_ok();
                }
                let [rule] = program.rules.as_slice() else { return false; };
                let RuleAction::PlaceNative { dynamic:None, price, quantity, total_pusd, native_order, .. } = &rule.action else { return false; };
                rule.when == Expr::Always && native_order.exchange_order_count() == 1 && price.iter().chain(quantity).chain(total_pusd)
                    .all(|operand| matches!(operand, Operand::Const(_)))
            })
        });
        if !valid {
            send_to_id(&runtime.sessions, session_id,
                &protocol::error_message("SINGLE_CONTRACT_MISMATCH", "Expected the approved fixed contract"));
            return true;
        }
    }
    if capital_managed && !capital::install_allowed(runtime, &strategy, message, &manifest) {
        send_to_id(&runtime.sessions, session_id,
            &protocol::error_message("CAPITAL_WORKER_IDENTITY_REJECTED", "exact native-owned contract required"));
        return true;
    }
    if manifest.requires_managed_ordered_candle() && !capital::ordered(runtime, &strategy) {
        send_to_id(&runtime.sessions, session_id, &protocol::error_message(
            "CAPITAL_ORDERED_WORKER_REQUIRED", "managed ordered Candle requires a Service-owned capital contract"));
        return true;
    }
    if client_session::native::enabled(&runtime.config) && !capital_managed && (grant.is_none()
        || !runtime.config.live_programs.get(&strategy).is_some_and(|pin| message.get("program").is_some_and(|raw| &Digest::of_json(raw) == pin)))
    {
        send_to_id(&runtime.sessions, session_id, &protocol::error_message(
            "NATIVE_CLIENT_ACTIVATION_MISMATCH", "exact static grant and program required"));
        return true;
    }
    if runtime.config.mode == Mode::Live && !capital_managed && (
        message.str_field("mode") != Ok("LIVE") || message.str_field("logical_run") != Ok(runtime.config.logical_run.as_str())
        || !runtime.config.live_programs.get(&strategy).is_some_and(|pin| message.get("program").is_some_and(|raw| &Digest::of_json(raw) == pin))
        || !manifest.mode_compat.iter().any(|m| m == "LIVE") || grant.is_none() || manifest.order_deadline_ns.is_none()) {
        send_to_id(&runtime.sessions, session_id, &protocol::error_message("LIVE_STRATEGY_GRANT_REQUIRED", "LIVE requires a bound manifest, deadline and strategy execution grant"));
        return true;
    }
    if strategy != manifest.strategy_id || (manifest.order_deadline_ns.is_some() || grant.is_some()) &&
        !grant.as_ref().is_some_and(|g|g.auth_generation==installed_generation && g.validate(&manifest).is_ok()) {
        send_to_id(&runtime.sessions,session_id,&protocol::error_message("EXECUTION_AUTHORIZATION_MISMATCH","trusted strategy grant required for this manifest and generation"));
        return true;
    }
    // Declared subscriptions: the Worker only receives the channels/aliases it declared.
    let subscriptions = match message.get("source_bindings") {
        None => manifest.source_bindings.clone(),
        Some(rows) => match rows.as_array().map(|rows|rows.iter().map(SourceBinding::from_json).collect::<Result<Vec<_>>>()) {
            Some(Ok(list)) if manifest.source_bindings.is_empty() || manifest.source_bindings == list => list,
            _ => {send_to_id(&runtime.sessions,session_id,&protocol::error_message("INVALID_SUBSCRIPTIONS","manifest source binding mismatch"));return true;}
        }
    };
    let mut unmatched: Vec<Json> = Vec::new();
    if !subscriptions.is_empty() && !runtime.source_bindings.is_empty() {
        for binding in &subscriptions {
            let declared = runtime.source_bindings.get(&binding.alias).and_then(|routes| routes.get(&binding.instrument));
            let supported = match declared {
                Some(declared) => {
                    declared.channel == binding.channel
                        && declared.venue == binding.venue
                        && declared.product == binding.product
                        && declared.instrument == binding.instrument
                        && declared.schema_version == binding.schema_version
                }
                // A managed book may announce before the reference Reader or its sibling.
                // Only the exact pre-approved installation may await an absent source.
                // Never override a conflicting announcement or fabricate market data.
                #[cfg(feature="interval")]
                None if controlled_series::managed(&runtime.config) =>
                    runtime.interval_paper.as_ref().is_some_and(|p|p.install==*message && p.bindings.contains(binding))
                    && authorize_binding(runtime,binding).is_ok(),
                None if capital_managed && runtime.restore.epoch > 1 =>
                    authorize_binding(runtime, binding).is_ok(),
                None => false,
            };
            if !supported {
                unmatched.push(
                    Json::object()
                        .set("alias", Json::str(binding.alias.clone()))
                        .set("channel", Json::str(binding.channel.as_str()))
                        .set(
                            "reason",
                            Json::str(if declared.is_some() {
                                "ANNOUNCED_SOURCE_IDENTITY_MISMATCH"
                            } else {
                                "SOURCE_NOT_ANNOUNCED_BY_ANY_READER"
                            }),
                        ),
                );
            }
        }
        if !unmatched.is_empty() {
            // Declared full capability is either provided or explicitly reported
            // unsupported; a silently starved subscription is not accepted.
            runtime.diagnostics.append(runtime.config.status_file.with_extension("install-errors.log"),
                &Json::object()
                    .set("kind", Json::str("WORKER_SUBSCRIPTION_UNSUPPORTED"))
                    .set("strategy", Json::str(strategy.as_str()))
                    .set("unmatched", Json::array(unmatched.clone())),
            );
            let error = protocol::error_message(
                "UNSUPPORTED_SOURCE_BINDING",
                "declared source binding(s) are not provided by any announced feed",
            )
            .set("unmatched", Json::array(unmatched.clone()));
            send_to_id(&runtime.sessions, session_id, &error);
            return true;
        }
    }
    let subscription_aliases: BTreeSet<String> = subscriptions
        .iter()
        .map(|binding| binding.alias.clone())
        .collect();
    let subscription_channels: BTreeSet<ChannelKind> = subscriptions
        .iter()
        .map(|binding| binding.channel)
        .collect();
    let requested = message.str_field("execution_instrument").unwrap_or(&runtime.config.instrument);
    let Ok(symbol) = InstrumentId::new(requested) else {return true;};
    if !runtime.domains.authorization(&runtime.risk_domain,&strategy)
        .is_some_and(|auth| auth.can_trade && auth.instruments.contains(&symbol)) {
        send_to_id(&runtime.sessions,session_id,&protocol::error_message("INSTRUMENT_NOT_AUTHORIZED",requested)); return true;
    }
    if !lifecycle::worker_allowed(runtime,strategy.as_str(),message,&manifest) {
        send_to_id(&runtime.sessions,session_id,&protocol::error_message("MANAGED_WORKER_IDENTITY_REJECTED","managed Worker identity mismatch")); return true;
    }
    let subscription_count = subscriptions.len();
    let program_digest = message.get("program").map(Digest::of_json);
    use myrmeon_core::native_order::NativeOrder;
    use myrmeon_core::strategy::{Program, RuleAction};
    let has_native_capability = manifest.authorized_capabilities.iter().any(|c| c == NativeOrder::CAPABILITY);
    let native_rules = if has_native_capability {
        let parsed = message.get("program").and_then(|program| Program::from_json(program).ok());
        let Some(program) = parsed.filter(|program| Some(program.digest()) == manifest.native_program_digest
            && grant.is_some() && manifest.order_deadline_ns.is_some()
            && (runtime.config.binance.is_some() || runtime.config.polymarket.is_some())
            && runtime.config.mode.uses_native_venue()) else {
            send_to_id(&runtime.sessions, session_id, &protocol::error_message("NATIVE_EXECUTION_AUTHORIZATION_REQUIRED", "native rule program, adapter and effective execution grant required"));
            return true;
        };
        let pinned_ioc = runtime.config.single_contract.is_none()
            && program.supports_native_ioc(&runtime.config.venue_name,runtime.config.product)
            && program.verify(&manifest).is_ok();
        let rules: Vec<_> = program.rules.into_iter().filter_map(|rule| {
            // Keep approved IOC legs with the installation, so a capability by
            // itself cannot authorize a new side in a disputed account.
            (matches!(rule.action, RuleAction::PlaceNative { .. })
                || pinned_ioc && matches!(rule.action, RuleAction::BuyIoc { .. } | RuleAction::SellAllIoc { .. }))
                .then_some(rule.action)
        }).collect();
        if rules.is_empty() && !pinned_ioc {
            send_to_id(&runtime.sessions, session_id, &protocol::error_message("NATIVE_RULES_REQUIRED", "native capability requires a pinned venue order or supported IOC program"));
            return true;
        }
        rules
    } else {
        Vec::new()
    };
    let ioc_capability = match runtime.config.product {
        Product::Spot => "SPOT_IOC",
        Product::Perpetual => "PERP_IOC",
        Product::PredictionClaim => "PREDICTION_IOC",
    };
    let economic_inputs = message.get("program").is_some_and(myrmeon_core::strategy::EconomicInputs::requested);
    if economic_inputs && order_isolation::update_core(runtime, |core|
        core.restore_managed_lot_basis(&strategy)).is_err() {
        send_to_id(&runtime.sessions, session_id, &protocol::error_message("ECONOMIC_INPUT_UNAVAILABLE","book or cost basis unavailable"));
        return true;
    }
    let clean_required = lifecycle::pending_clean_restore(runtime, &strategy)
        .and_then(|row| row.get("final_stop_proof_digest")).cloned();
    if let Some(session) = runtime.sessions.get_mut(&session_id) {
        // Fence the session before publishing its strategy binding, including
        // the interval between a failed proof check and socket retirement.
        session.clean_restore_only = clean_required.is_some();
        session.economic_inputs = economic_inputs;
        session.callback_events = message.get("program").and_then(|v|v.get("rules"))
            .and_then(Json::as_array).and_then(|v|v.first()).and_then(|v|v.get("action"))
            .is_some_and(|a|a.str_field("kind")==Ok("CUSTOM_STRATEGY") && a.get("events")==Some(&Json::Bool(true)));
        session.economic_mark.set(None);
        session.execution_instrument = Some(symbol);
        session.strategy = Some(strategy.clone());
        session.buy_budget_authorized=grant.is_some()
            && manifest.authorized_capabilities.iter().any(|c|c=="PREDICTION_BUDGET_BUY");
        session.ioc_authorized = !has_native_capability || manifest.authorized_capabilities.iter().any(|cap| cap == ioc_capability);
        session.native_rules = native_rules;
        session.manifest_digest = Some(manifest.digest());
        session.strategy_version = Some(manifest.strategy_version.clone());
        session.program_digest = program_digest;
        session.installed_auth_generation = Some(installed_generation);
        session.ready_generation = None;
        session.declared_window_ns=manifest.order_deadline_ns;
        session.subscriptions = subscriptions;
        session.subscription_aliases = subscription_aliases;
        session.subscription_channels = subscription_channels;
    }
    runtime
        .worker_by_strategy
        .insert(strategy.clone(), session_id);
    let market_capability = Json::array(
        runtime
            .reader_sources
            .values()
            .map(|reader| {
                protocol::reader_capability(
                    &reader.feed,
                    &reader.capability,
                    &reader.bindings,
                    &reader.qualification,
                )
            })
            .collect(),
    );
    let scope = worker_recovery_scope(runtime, &strategy, manifest.digest(), program_digest);
    let checkpoint = message.get("resume_checkpoint");
    let capital_ordered = capital::ordered(runtime, &strategy);
    let restart_cut = if capital_ordered {
        capital::restart_cut(runtime, &strategy)
    } else {
        lifecycle::restart_cut(runtime, &strategy)
    };
    let recovery_policy = crate::worker::paper_recovery_policy(&manifest);
    let saved = |name: &str| checkpoint.and_then(|c| c.get(name));
    let checkpoint_cursor = saved("accepted_cursor").and_then(Json::as_i64).and_then(|v| u64::try_from(v).ok());
    let mut accepted_cursor = 0;
    let mut durable_accepted_cursor = 0;
    let mut latest_decision_key = None;
    let mut known = false;
    let mut unclassified = false;
    let mut original = Vec::new();
    let pending = saved("pending_decisions").and_then(Json::as_object);
    let anchor = saved("last_decision_key").and_then(Json::as_str);
    let mut anchor_valid = checkpoint_cursor == Some(0) && anchor.is_none();
    let mut receipt_bytes = 0usize;
    let mut receipts_complete = true;
    for record in runtime.core().worker_decision_history(&strategy, &manifest.strategy_version) {
        known = true;
        if record.receipt.disposition == Disposition::Accepted {
            durable_accepted_cursor = durable_accepted_cursor.max(record.receipt.accepted_cursor);
        }
        if record.original_proposal.is_none() {
            unclassified = true;
            continue;
        }
        let receipt = &record.receipt;
        if receipt.disposition == Disposition::Accepted {
            if receipt.accepted_cursor > accepted_cursor {
                accepted_cursor = receipt.accepted_cursor;
                latest_decision_key = Some(receipt.decision_key.clone());
            }
            if anchor == Some(&receipt.decision_key) && checkpoint_cursor == Some(receipt.accepted_cursor) {
                anchor_valid = true;
            }
        }
        if checkpoint_cursor.is_some_and(|cursor| receipt.accepted_cursor > cursor)
            || pending.is_some_and(|keys| keys.contains_key(&receipt.decision_key))
        {
            let row = Json::object().set("receipt", receipt.to_json())
                .set("payload_digest", Json::str(record.payload_digest.hex()));
            receipt_bytes += row.canonical_bytes().len();
            if receipt_bytes <= 2 * 1024 * 1024 { original.push(row); } else { receipts_complete = false; }
        }
    }
    let paper_managed = lifecycle::managed(runtime, strategy.as_str());
    let managed = paper_managed || capital_ordered;
    let checkpoint_watermark = managed && matches!(recovery_policy,
        "DETERMINISTIC_COMPONENTS" | "CANDLE_CPU_ONLINE" | "CANDLE_CPU_EVENT_BOUNDARY" | "CANDLE_CPU_ASYNC_ADOPTION")
        && message.get("checkpoint_watermark").and_then(Json::as_bool) == Some(true);
    let limits = match worker_history_limits(if managed { runtime.config.strategy_management.as_ref() } else { None }) {
        Ok(limits) => limits, Err(_) => return false,
    };
    let verify_catch_up = paper_managed && restart_cut.is_some() && recovery_policy == "DETERMINISTIC_COMPONENTS";
    if verify_catch_up && !checkpoint_watermark {
        const REASON: &str = "CATCH_UP_WATERMARK_REQUIRED";
        block_worker_recovery(runtime, &strategy, REASON);
        send_to_id(&runtime.sessions, session_id, &protocol::error_message(REASON, "replacement requires durable checkpoint verification"));
        return false;
    }
    if recovery_policy == "CANDLE_CPU_ASYNC_ADOPTION" && !checkpoint_watermark {
        send_to_id(&runtime.sessions, session_id, &protocol::error_message("MODEL_ADOPTION_UNVERIFIED", "managed model requires a durable ordered input stream"));
        return false;
    }
    let history = runtime.worker_inputs.entry((strategy.clone(), manifest.digest())).or_default().clone();
    if !history.lock().unwrap().configure(checkpoint_watermark, limits) {
        block_worker_recovery(runtime, &strategy, "WORKER_RECOVERY_HISTORY_POLICY_MISMATCH");
        send_to_id(&runtime.sessions, session_id, &protocol::error_message("WORKER_RECOVERY_HISTORY_POLICY_MISMATCH", "cannot change a live recovery prefix policy"));
        return false;
    }
    // R9 02a: for a negotiated managed durable Worker, derive the trusted local root from
    // the Service's own management registry (never a Worker-supplied path) and attach the
    // durable supervisor. Verification/suffix persistence then become mandatory.
    let mut replay_suffix = None;
    let mut checkpoint_auth_generation = installed_generation;
    let durable_supervisor = if checkpoint_watermark {
        let root = if capital_ordered { capital::trusted_worker_state_dir(runtime, &strategy) }
            else { lifecycle::trusted_worker_state_dir(runtime, &strategy) };
        let Some(trusted_root) = root else {
            block_worker_recovery(runtime, &strategy, "WORKER_DURABLE_ROOT_UNRESOLVED");
            send_to_id(&runtime.sessions, session_id, &protocol::error_message(
                "WORKER_DURABLE_ROOT_UNRESOLVED",
                "managed durable Worker requires a Service-owned trusted state root"));
            return false;
        };
        let mut identity = DurableWorkerIdentity {
            scope: scope.clone(),
            strategy: strategy.as_str().to_string(),
            manifest: manifest.digest().hex(),
            program: program_digest.map(|digest| digest.hex()),
            service_epoch: runtime.restore.epoch,
            owner_session: session_id,
            auth_generation: installed_generation,
        };
        let key = DurableWorkerKey {
            strategy: identity.strategy.clone(),
            manifest: identity.manifest.clone(),
            scope: identity.scope.clone(),
        };
        let supervisor = if restart_cut.is_some() {
            let anchor = saved("input_cursor").and_then(Json::as_i64).and_then(|n| u64::try_from(n).ok());
            let continued = anchor.and_then(|anchor| {
                let previous = runtime.durable_workers.get(&key)?.lock().ok()?;
                if capital_ordered {
                    // A send generation can change while the ordered input owner lives.
                    // Continue the proven checkpoint identity, including its original generation.
                    identity.auth_generation = previous.identity.auth_generation;
                }
                previous.replace_owner(identity, trusted_root, history.clone(), anchor).ok()
                    .map(|(mut replacement, already_appended)| {
                        if verify_catch_up {
                            replacement.catch_up = Some(CatchUpCheckpoint::AwaitingReport);
                            replacement.catch_up_anchor = latest_decision_key.clone();
                        }
                        replay_suffix = Some((anchor, already_appended));
                        replacement
                    })
            });
            let Some(supervisor) = continued else {
                const REASON: &str = "WORKER_DURABLE_SUFFIX_HANDOFF_UNPROVEN";
                block_worker_recovery(runtime, &strategy, REASON);
                send_to_id(&runtime.sessions, session_id, &protocol::error_message(
                    REASON, "replacement requires the same Service-owned ordered input suffix"));
                return false;
            };
            supervisor
        } else {
            match DurableWorkerSupervisor::new(identity, trusted_root, history.clone(), limits.0, limits.1) {
                Ok(supervisor) => supervisor,
                Err(error) => {
                    block_worker_recovery(runtime, &strategy, "WORKER_DURABLE_SUFFIX_ROOT_UNREADABLE");
                    send_to_id(&runtime.sessions, session_id, &protocol::error_message(
                        "WORKER_DURABLE_SUFFIX_ROOT_UNREADABLE", &error.to_string()));
                    return false;
                }
            }
        };
        checkpoint_auth_generation = supervisor.identity.auth_generation;
        let supervisor = Arc::new(Mutex::new(supervisor));
        runtime.durable_workers.insert(key, supervisor.clone());
        Some(supervisor)
    } else {
        None
    };
    // R9 03: a different Service instance may accept a *normal-STOP* clean restore only
    // when the sealed final proof exists and the real final checkpoint + durable suffix
    // re-verify. Abnormal EOF/crash evidence never reaches this path.
    let clean_restore = match (&durable_supervisor, checkpoint) {
        (Some(supervisor), Some(saved_resume)) => supervisor
            .lock()
            .ok()
            .and_then(|mut supervisor| supervisor.cross_service_clean_restore(saved_resume).ok().flatten()),
        _ => None,
    };
    if paused_resume {
        let Some(supervisor) = &durable_supervisor else { return false; };
        let Ok(mut supervisor) = supervisor.lock() else { return false; };
        supervisor.catch_up = Some(CatchUpCheckpoint::AwaitingReady);
        supervisor.catch_up_anchor = latest_decision_key.clone();
    }
    if let Some(seal) = &clean_required {
        if !clean_restore.as_ref().is_some_and(|(proof, frames)| {
            proof.get("seal") == Some(seal) && frames.is_empty()
                && proof.uint_field::<u64>("service_epoch").is_ok_and(|epoch| epoch < runtime.restore.epoch)
                && proof.uint_field::<u64>("accepted_cursor") == Ok(accepted_cursor)
                && anchor_valid && receipts_complete && !unclassified
        }) {
            send_to_id(&runtime.sessions, session_id, &protocol::error_message(
                "CLEAN_RESTORE_BOUNDARY_UNPROVEN", "restore requires the approved final file, input suffix and economic receipt anchor"));
            return false;
        }
    }
    if paused_resume && !original.is_empty() {
        let Some((proof, _)) = &clean_restore else { return false; };
        if lifecycle::pause::delivered(runtime, &strategy, &original, proof).is_err() {
            send_to_id(&runtime.sessions, session_id, &protocol::error_message(
                "PAUSE_RECEIPT_COVERAGE_UNPROVEN", "paused Worker requires every rejection to be covered by its final ordered checkpoint"));
            return false;
        }
        // These receipts are still part of Core and the sealed pause. An
        // already consumed rejection must never be injected a second time.
        original.clear();
    }
    // A verified final checkpoint and its completely flushed suffix define the
    // starting cursor on a new Service. Continue the same sequence namespace.
    if let Some((proof, frames)) = &clean_restore {
        if frames.is_empty() {
            let mut retained = history.lock().unwrap();
            if retained.cursor == 0 && retained.frames.is_empty() {
                let Some(boundary) = proof.get("input_cursor").and_then(Json::as_i64)
                    .and_then(|n| u64::try_from(n).ok()) else { return false; };
                retained.cursor = boundary;
                retained.durable_cursor = boundary;
            }
        } else if saved("service_epoch").and_then(Json::as_i64) != Some(runtime.restore.epoch as i64) {
            // A final STOP forbids any numbered input after its sealed boundary.
            return false;
        }
    }
    let (input_head, replay, same_epoch) = {
        let history = history.lock().unwrap();
        let same = saved("scope").and_then(Json::as_str) == Some(scope.as_str())
            && saved("service_epoch").and_then(Json::as_i64) == Some(runtime.restore.epoch as i64);
        let frames = if same && anchor_valid {
            saved("input_cursor").and_then(Json::as_i64).and_then(|n| u64::try_from(n).ok())
                .and_then(|n| history.after(n))
                .or_else(|| clean_restore.as_ref().map(|(_, frames)| frames.clone()))
        } else if let Some((_, frames)) = &clean_restore {
            Some(frames.clone())
        } else { None };
        if same && paper_managed {
            if let Some(replay) = frames.as_deref() {
                let after = saved("input_cursor").and_then(Json::as_i64).and_then(|n| u64::try_from(n).ok());
                if after.and_then(|n| history.replay_refusals(n, replay, &mut original, receipt_bytes)).is_none() {
                    drop(history);
                    const REASON: &str = "PENDING_REFUSAL_HISTORY_UNPROVEN";
                    block_worker_recovery(runtime, &strategy, REASON);
                    send_to_id(&runtime.sessions, session_id, &protocol::error_message(REASON, "pending refusal requires original Worker input"));
                    return false;
                }
            }
        }
        (history.cursor, frames, same)
    };
    if let Some(disconnected_at) = restart_cut {
        let clean_boundary = clean_restore.is_some() && replay.is_some();
        let refusal = if history.lock().unwrap().exhausted {
            Some("WORKER_RECOVERY_INPUT_BUDGET_EXHAUSTED")
        } else if !clean_boundary && (!same_epoch || !anchor_valid || !receipts_complete || unclassified
            || replay.is_none() || saved("paper_recovery_policy").and_then(Json::as_str) != Some(recovery_policy)) {
            Some("WORKER_CHECKPOINT_OR_INPUT_PREFIX_UNPROVEN")
        } else if recovery_policy == "ASYNC_CHECKPOINT_AT_DISCONNECT_ONLY" && !clean_boundary
            && saved("input_cursor").and_then(Json::as_i64) != Some(disconnected_at as i64) {
            Some("ASYNC_MODEL_PUBLICATION_SUFFIX_UNPROVEN")
        } else {
            None
        };
        if let Some(reason) = refusal {
            block_worker_recovery(runtime, &strategy, reason);
            send_to_id(&runtime.sessions, session_id, &protocol::error_message(reason, "Worker recovery proof required"));
            return false;
        }
        if capital_ordered {
            capital::restart_attached(runtime, &strategy, input_head, accepted_cursor);
        } else {
            lifecycle::restart_attached(runtime, &strategy, input_head, accepted_cursor);
        }
    }
    let (track_capital_inputs, resumed_capital) = if capital_managed {
        let exact = !same_epoch && anchor_valid && !unclassified && receipts_complete
            && original.is_empty() && checkpoint_cursor == Some(accepted_cursor)
            && anchor == latest_decision_key.as_deref();
        let Ok(proof) = capital::restart::attach(runtime, &strategy, session_id, checkpoint,
            accepted_cursor, exact, &history) else { return false; };
        proof
    } else { (false, false) };
    history.lock().unwrap().session = session_id;
    let input_head = if resumed_capital {history.lock().unwrap().cursor} else {input_head};
    let first_start = !known && input_head == 0 && (runtime.restore.epoch <= 1 || capital_managed);
    let durable_status = durable_supervisor
        .as_ref()
        .and_then(|supervisor| supervisor.lock().ok().map(|supervisor| supervisor.status_json()));
    if let Some(session) = runtime.sessions.get_mut(&session_id) {
        session.durable_accepted_cursor = checkpoint_watermark.then_some(durable_accepted_cursor);
        session.managed_adoption = recovery_policy == "CANDLE_CPU_ASYNC_ADOPTION";
        session.writer.ordered_worker_inputs = managed;
        *session.writer.shared.worker_history.lock().unwrap() = Some((session_id, history));
        if let Some(supervisor) = &durable_supervisor {
            if let Ok(supervisor) = supervisor.lock() {
                *session.writer.shared.durable_suffix.lock().unwrap() =
                    Some((session_id, supervisor.suffix().clone()));
            }
        }
    }
    let scope_recovery = Json::object()
        .set("latest_decision_key", latest_decision_key.map(Json::str).unwrap_or(Json::Null))
        .set("scope", Json::str(scope)).set("service_epoch", Json::int(runtime.restore.epoch as i64))
        .set("input_head", Json::int(input_head as i64))
        .set("first_start", Json::Bool(first_start))
        .set("anchor_valid", Json::Bool(anchor_valid && !unclassified))
        .set("same_epoch", Json::Bool(same_epoch))
        .set("capital_checkpoint_required", Json::Bool(track_capital_inputs))
        .set("capital_cross_service_restore", Json::Bool(resumed_capital))
        .set("input_coverage", Json::Bool(replay.is_some() || resumed_capital))
        .set("receipts_complete", Json::Bool(receipts_complete && !unclassified))
        .set("replay_frames", Json::int(replay.as_ref().map_or(0, Vec::len) as i64))
        .set("clean_cross_service_restore", Json::Bool(clean_restore.is_some()))
        .set("durable_watermark_required", Json::Bool(durable_supervisor.is_some()))
        .set("worker_durability", durable_status.clone().unwrap_or(Json::Null))
        .set("original_receipts", Json::array(original));
    let welcome = protocol::message(protocol::WORKER_INSTALLED)
        .set("session", Json::int(session_id as i64))
        .set("worker_recovery", scope_recovery)
        .set("program_digest", program_digest.map(|d| Json::str(d.hex())).unwrap_or(Json::Null))
        .set("ordinary_paper_restart", Json::Bool(runtime.config.mode==Mode::Paper && runtime.restore.current_writer.is_some()))
        .set("live_recovery_witness", Json::Bool((runtime.config.mode==Mode::Live || capital_managed
            || client_session::native::enabled(&runtime.config) && runtime.restore.epoch > 1)
            && runtime.restore.current_writer.is_some()))
        .set("execution_authorization",grant.as_ref().map(myrmeon_core::strategy::ExecutionAuthorization::to_json).unwrap_or(Json::Null))
        .set("strategy", Json::str(strategy.as_str()))
        .set("manifest_digest", Json::str(manifest.digest().hex()))
        .set("auth_generation", Json::int(installed_generation as i64))
        // A recovered static Worker is installed while stopped. A later
        // scoped approval changes the send generation, never the checkpoint
        // owner or the generation stamped on already dispatched inputs.
        .set("capital_dispatch_generation", Json::Bool(capital_managed
            || client_session::native::enabled(&runtime.config) && runtime.restore.epoch > 1))
        .set("checkpoint_auth_generation", Json::int(checkpoint_auth_generation as i64))
        .set(
            "economic_revision",
            Json::int(runtime.core().financial_revision() as i64),
        )
        // Economic sequences interleave across strategies. Only this instance/version's
        // accepted decisions establish its cursor.
        .set(
            "accepted_cursor",
            Json::int(accepted_cursor as i64),
        )
        .set(
            "gateway_stopped",
            Json::Bool(runtime.gateway.is_stopped()),
        )
        .set("checkpoint_watermark", Json::Bool(checkpoint_watermark))
        .set("durable_watermark_required", Json::Bool(durable_supervisor.is_some()))
        .set("managed_ready_required",Json::Bool(managed || capital_managed))
        .set("managed_recovery_required", Json::Bool(restart_cut.is_some() || clean_required.is_some()))
        .set("clean_restore_only", Json::Bool(clean_required.is_some()))
        .set("paused_paper_resume", Json::Bool(paused_resume))
        .set("market_capability", market_capability)
        .set(
            "subscription",
            Json::object()
                .set("aliases", Json::int(subscription_count as i64))
                .set(
                    "validated_against_announced_feeds",
                    Json::Bool(!runtime.source_bindings.is_empty()),
                ),
        );
    #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    let welcome = match lifecycle::overlap::welcome(runtime, &strategy, welcome) {
        Ok(welcome) => welcome,
        Err(_) => return false,
    };
    if paper_managed || capital_ordered {
        retire_final_stop_for_replacement(
            &mut runtime.final_stops,
            &mut runtime.durable_workers,
            &strategy,
            session_id,
        );
    }
    let welcome = if recovery_policy == "CANDLE_CPU_ASYNC_ADOPTION" && durable_supervisor.is_some() {
        let protocol = if message.str_field("preferred_model_adoption_protocol") == Ok("ORDERED_AD_V3") {
            "ORDERED_AD_V3"
        } else { "ORDERED_AD_V2" };
        welcome.set("model_adoption_protocol", Json::str(protocol))
    } else { welcome };
    #[cfg(feature="interval")]
    let welcome=if let Some(start)=resume_from {
        runtime.interval_paper.as_mut().unwrap().used=true;
        welcome.set("controlled_resume_from_ns",Json::int(start))
    } else {welcome};
    #[cfg(feature="interval")]
    let welcome = controlled_series::installed(runtime,&strategy,session_id,rejoin,welcome);
    send_to_id(&runtime.sessions, session_id, &welcome);
    #[cfg(all(feature="interval",feature="polymarket-native"))]
    if controlled_series::rolling::catch_up(runtime,session_id,&strategy).is_err(){
        runtime.stopped=true;runtime.send_control="UNKNOWN_CONTROL";runtime.gateway.stop();return true;
    }
    if let (Some(frames), Some(session)) = (replay, runtime.sessions.get(&session_id)) {
        for (index, frame) in frames.into_iter().enumerate() {
            // The old writer may have left queued/offline frames in the exact input history
            // past the suffix head. Persist those bytes on replay before the new market queue.
            let assigned_input = replay_suffix.and_then(|(anchor, already_appended)| {
                let cursor = anchor + index as u64 + 1;
                (cursor > already_appended).then_some((session_id, cursor))
            });
            if !session.writer.enqueue_encoded(frame, false, false, assigned_input, false) {
                if replay_suffix.is_some() {
                    fence_durable_strategy(runtime, strategy.as_str(), "SUFFIX_REPLAY_UNAVAILABLE");
                }
                return false;
            }
        }
    }
    true
}

fn block_worker_recovery(runtime: &mut Runtime, strategy: &StrategyId, reason: &'static str) {
    if capital::ordered(runtime, strategy) {
        capital::block_ordered_recovery(runtime, strategy, reason);
    } else {
        lifecycle::block_recovery(runtime, strategy, reason);
    }
}

/// Record one proposal trace line (diagnostics only; bounded background writer).
fn trace_proposal(
    runtime: &Runtime,
    kind: &str,
    proposal: &DecisionProposal,
    disposition: Option<Json>,
    orders: usize,
    code: Option<&str>,
) {
    let Some(trace) = runtime.trace.as_ref() else {
        return;
    };
    // Only two scalar fields of the full metrics snapshot are needed here. The
    // dedicated getters read the same fields without the open-order table scan.
    let mut record = Json::object()
        .set("schema", Json::str("myrmeon-service-trace/1"))
        .set("kind", Json::str(kind))
        .set("run", Json::str(runtime.run_id.clone()))
        .set("pid", Json::int(std::process::id() as i64))
        .set(
            "decision",
            Json::str(proposal.decision_key.as_string()),
        )
        .set(
            "trigger_digest",
            Json::str(proposal.trigger_key.digest().hex()),
        )
        .set("orders", Json::int(orders as i64))
        .set(
            "economic_revision",
            Json::int(runtime.core().financial_revision() as i64),
        )
        .set("seq", Json::int(runtime.core().seq() as i64))
        .set(
            "auth_generation",
            Json::int(runtime.core().auth_generation() as i64),
        );
    if let Some(disposition) = disposition {
        record = record.set("disposition", disposition);
    }
    if let Some(code) = code {
        record = record.set("code", Json::str(code.to_string()));
    }
    trace.record(record);
}

// Fixed cardinality, no I/O and no allocation on accepted decisions.
// A rejected proposal is distinct from an approved but unsent order.
#[derive(Default)]
struct DecisionRefusals(BTreeMap<String, u64>);

impl DecisionRefusals {
    fn record(&mut self, disposition: &Disposition) {
        let Some(code) = disposition.code() else { return };
        let safe = code.len() <= 80 && !code.is_empty()
            && code.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_');
        let key = if safe && (self.0.len() < 128 || self.0.contains_key(code)) { code } else { "OTHER" };
        if let Some(n) = self.0.get_mut(key) {
            *n = n.saturating_add(1);
        } else {
            self.0.insert(key.into(), 1);
        }
    }
    fn json(&self) -> Json {
        Json::Object(self.0.iter().map(|(key, n)|
            (key.clone(), Json::int((*n).min(i64::MAX as u64) as i64))).collect())
    }
}

#[test]
fn diagnostic_decision_counts_are_bounded_and_separate_from_sends() {
    let mut counts = DecisionRefusals::default();
    counts.record(&Disposition::Accepted);
    counts.record(&Disposition::Duplicate);
    assert!(counts.0.is_empty());
    counts.record(&Disposition::Rejected { code: "RISK_LIMIT".into() });
    counts.record(&Disposition::Rejected { code: "private detail".into() });
    for i in 0..500 { counts.record(&Disposition::Rejected { code: format!("CODE_{i}") }); }
    counts.record(&Disposition::Rejected { code: "RISK_LIMIT".into() });
    assert_eq!(counts.json().int_field("RISK_LIMIT"), Ok(2));
    assert!(counts.0.len() <= 129 && !counts.0.contains_key("private detail"));
    assert_eq!(counts.0.values().sum::<u64>(), 503);
}

// Requests refused before admission have no Journal order. Keep a bounded
// machine code and the actual submission identity in the existing asynchronous
// sink. These diagnostics are never consulted for replay or authorization.
fn record_admission_failure(rt: &Runtime, identity: Json, code: &str) -> Json {
    let failure = crate::history::admission_failure(code);
    rt.diagnostics.append(rt.config.status_file.with_extension("admission-refusals.jsonl"),
        &identity.set("run", Json::str(&rt.run_id))
            .set("observed_at_ns", Json::str(rt.authority.utc_now_ns().to_string()))
            .set("failure", failure.clone()));
    failure
}

/// Refuse a proposal without touching economic state (fail-closed send gate).
fn refuse_proposal(
    runtime: &mut Runtime,
    session_id: u64,
    proposal: &DecisionProposal,
    code: &str,
) -> bool {
    let receipt = DecisionReceipt {
        decision_key: proposal.decision_key.as_string(),
        disposition: Disposition::Rejected {
            code: code.to_string(),
        },
        accepted_cursor: runtime.core().seq(),
        economic_revision: runtime.core().financial_revision(),
        order_refs: Vec::new(),
    };
    runtime.decision_refusals.record(&receipt.disposition);
    lifecycle::resume::remember_refusal(runtime, session_id, proposal, &receipt);
    record_admission_failure(runtime, Json::object()
        .set("decision", Json::str(&receipt.decision_key))
        .set("payload_digest", Json::str(proposal.payload_digest().hex())), code);
    trace_proposal(runtime, "REFUSE", proposal, None, 0, Some(code));
    #[cfg(test)]
    paper_recovery_cuts::observe_refusal(session_id, proposal, code);
    let message = protocol::receipt_message(&receipt);
    if code == lifecycle::resume::UNSENT_COMMIT_PENDING {
        // The release is still awaiting a durable Journal prefix. Keep this
        // refusal ordered with its cut, including after a process interruption.
        if !runtime.sessions.get(&session_id).is_some_and(|s| s.writer.send_pending_refusal(&message, proposal.payload_digest())) {
            fence_durable_strategy(runtime, proposal.strategy_instance.as_str(), "PENDING_REFUSAL_UNAVAILABLE");
        }
    } else {
        send_to_id(&runtime.sessions, session_id, &message);
    }
    true
}

#[cfg(test)]
fn submit_placement(runtime: &mut Runtime, order: &myrmeon_core::event::ApprovedOrderRef,
    ticket: Option<MarketTicket>, queued_mono_ns: i64) {
    submit_placement_with_capital(runtime, order, ticket, queued_mono_ns, None);
}

#[cfg(feature = "interval")]
fn take_durable_series<T>(pending: &mut VecDeque<(u64,T)>, durable: u64) -> Option<T> {
    if pending.front()?.0 > durable { return None; }
    pending.pop_front().map(|(_, placement)| placement)
}

#[cfg(all(test, feature = "interval"))]
#[test]
fn interval_placement_only_after_verified_prefix_once() {
    let mut queue = VecDeque::from([(10, "first"), (14, "second")]);
    assert_eq!(take_durable_series(&mut queue, 9), None);
    assert_eq!(take_durable_series(&mut queue, 10), Some("first"));
    assert_eq!(take_durable_series(&mut queue, 10), None);
    // Restart drops the queue. Recovery reconciles the durable order, never resubmits it.
    drop(queue);
    assert_eq!(take_durable_series::<&str>(&mut VecDeque::new(), 14), None);
}

// Capture at authenticated proposal admission. Delayed exits must never
// resolve the strategy name to a later Worker at Journal release.
struct WorkerPlacement {
    lease: Option<(u64, Digest)>,
    input: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl WorkerPlacement {
    fn fence(&self, gateway: &gateway::GatewayWriter, order: &myrmeon_core::event::ApprovedOrderRef)
        -> Option<gateway::PersonalFence> {
        leased_fence(gateway, order, self.lease).map(|f| f.with_worker_input(self.input.clone()))
    }
}

#[cfg(test)]
fn submit_placement_with_capital(runtime: &mut Runtime, order: &myrmeon_core::event::ApprovedOrderRef,
    ticket: Option<MarketTicket>, queued_mono_ns: i64, lease: Option<Digest>) {
    let binding = lease.and_then(|hash| runtime.worker_by_strategy.get(&order.strategy_instance)
        .map(|sid| (*sid, hash)));
    let fence = leased_fence(&runtime.gateway, order, binding);
    release_placement(runtime, order, ticket, queued_mono_ns, lease, fence);
}

fn submit_worker_placement(runtime: &mut Runtime, order: &myrmeon_core::event::ApprovedOrderRef,
    ticket: Option<MarketTicket>, queued_mono_ns: i64, worker: &WorkerPlacement) {
    let fence = worker.fence(&runtime.gateway, order);
    release_placement(runtime, order, ticket, queued_mono_ns, worker.lease.map(|(_, lease)| lease), fence);
}

fn leased_fence(gateway: &gateway::GatewayWriter, order: &myrmeon_core::event::ApprovedOrderRef,
    binding: Option<(u64, Digest)>) -> Option<gateway::PersonalFence> {
    match binding {
        Some((sid, lease)) if order.mode.uses_native_venue() =>
            Some(gateway.review_fence(order, gateway::PlacementSource::Leased(sid, lease))),
        _ => ordinary_fence(gateway, order),
    }
}

fn ordinary_fence(gateway: &gateway::GatewayWriter, order: &myrmeon_core::event::ApprovedOrderRef)
    -> Option<gateway::PersonalFence> {
    order.mode.uses_native_venue().then(|| gateway.placement_fence(order, None))
}

fn release_placement(runtime: &mut Runtime, order: &myrmeon_core::event::ApprovedOrderRef,
    ticket: Option<MarketTicket>, queued_mono_ns: i64, lease: Option<Digest>, fence: Option<gateway::PersonalFence>) {
    // A delayed ordinary handoff rechecks the original placement after
    // its Journal barrier. A seal is never a retry.
    if order.mode.uses_native_venue() {
        let blocker = fence.as_ref().and_then(|_| order_isolation::ordinary_blocker(runtime, order));
        let permit = fence.filter(|_| blocker.is_none())
            .and_then(|f| personal_gateway::Permit::strategy(runtime, order, f, lease));
        if let Some(permit) = permit {
            let result = runtime.gateway.submit_reviewed_placement(permit, ticket, queued_mono_ns);
            record_placement_handoff(runtime, order, queued_mono_ns, result);
        } else {
            let now = runtime.authority.now();
            exit_guard::seal_for(runtime, order.logical_order_id, &now, blocker.unwrap_or("PLACEMENT_REVIEW_INVALIDATED"));
            flush_core_events(runtime);
        }
        return;
    }
    if let Some(reason) = order_isolation::installed_dependency(runtime, order) {
        let now = runtime.authority.now();
        exit_guard::seal_for(runtime, order.logical_order_id, &now, reason);
        flush_core_events(runtime);
        return;
    }
    #[cfg(feature = "interval")]
    let terms = runtime.interval_paper.as_ref()
        .filter(|pin| pin.strategy == order.strategy_instance).and_then(|pin| pin.terms_for(order.logical_order_id));
    #[cfg(all(test, feature = "paper-fee-fixtures"))]
    crate::gateway::paper_capacity::capture(runtime.core(), order, &runtime.gateway);
    #[cfg(feature = "interval")]
    let result = match terms {
        Some(terms) => runtime.gateway.submit_interval_paper(order.clone(), ticket, queued_mono_ns, lease, terms),
        None => runtime.gateway.submit_with_capital_lease(order.clone(), ticket, queued_mono_ns, lease),
    };
    #[cfg(not(feature = "interval"))]
    let result = runtime.gateway.submit_with_capital_lease(order.clone(), ticket, queued_mono_ns, lease);
    record_placement_handoff(runtime, order, queued_mono_ns, result);
}

fn record_placement_handoff(runtime: &mut Runtime, order: &myrmeon_core::event::ApprovedOrderRef,
    queued_mono_ns: i64, result: gateway::SubmitAttemptOutcome) {
    match result {
        gateway::SubmitAttemptOutcome::PendingHandoff => {
            // The single legal pending handoff with the same identity.
        }
        gateway::SubmitAttemptOutcome::Sealed => {}
        gateway::SubmitAttemptOutcome::NeverEnqueued(refused) => {
            let reason = match refused {
                gateway::SubmitRefused::QueueFull => {
                    myrmeon_core::core::LocalNotSentReason::WriterQueueFull
                }
                gateway::SubmitRefused::WriterClosed => {
                    myrmeon_core::core::LocalNotSentReason::WriterChannelClosed
                }
            };
            let evidence = Json::object()
                .set("schema", Json::str("myrmeon-submit-failure/1"))
                .set("kind", Json::str(refused.as_str()))
                .set("writer_id", Json::str(runtime.gateway.writer_id().to_string()))
                .set("logical_order_id", Json::str(order.logical_order_id.hex()))
                .set("queued_mono_ns", Json::int(queued_mono_ns));
            let logical=runtime.visible_time(&runtime.authority.now(),None);
            let mono = runtime.authority.now();
            match order_isolation::update_core(runtime, |core| core.install_local_not_sent(
                &order.logical_order_id, reason, &evidence, &logical, &mono,
            )) {
                Ok(receipt) => {
                    if runtime.config.mode == Mode::Paper {
                        lifecycle::resume::record_unsent(runtime, order.logical_order_id);
                    }
                    runtime.observe_scoped_responsibility(order.logical_order_id);
                    runtime.gateway.seal_order(order.logical_order_id);
                    runtime.diagnostics.append(runtime.config.status_file.with_extension("management.log"),
                        &Json::object()
                            .set("type", Json::str("I04_PROVEN_NOT_SENT"))
                            .set("receipt", receipt.to_json()),
                    );
                }
                Err(err) => {
                    match runtime.core_mut().hold_unknown_obligation(
                        &order.logical_order_id,
                        myrmeon_core::core::AmbiguousDeliveryReason::FactInstallRejected,
                        &evidence,
                        &logical,
                        &mono,
                    ) {
                        Ok(held) => {
                            runtime.diagnostics.append(runtime.config.status_file.with_extension("management.log"),
                                &Json::object()
                                    .set("type", Json::str("I04_UNKNOWN_HELD"))
                                    .set("held", held.to_json())
                                    .set("error", Json::str(err.to_string())),
                            );
                        }
                        Err(hold_err) => {
                            runtime.diagnostics.append(runtime.config.status_file.with_extension("management.log"),
                                &Json::object()
                                    .set("type", Json::str("I04_HOLD_FAILED"))
                                    .set("error", Json::str(hold_err.to_string())),
                            );
                        }
                    }
                    runtime.backpressure = true;
                }
            }
        }
    }
}

// A standalone Spot limit sale needs both operands. Match constants on
// the same rule as the native terms, without mistaking the reference mark
// for a limit price. The plan engine evaluates nonconstant operands on
// its original inputs. Ordinary risk and inventory checks still apply.
fn independent_sale_operands_match(
    rule: &myrmeon_core::strategy::RuleAction,
    price: Price,
    qty: Qty,
) -> bool {
    use myrmeon_core::strategy::{Operand, RuleAction};
    let RuleAction::PlaceNative {
        price: Some(limit),
        quantity: Some(size),
        total_pusd: None,
        ..
    } = rule else {
        return false;
    };
    let price_matches = match limit {
        Operand::Const(raw) => *raw == i128::from(price.raw()),
        _ => true,
    };
    let quantity_matches = match size {
        Operand::Const(raw) => myrmeon_core::ledger::cash_to_qty(Cash(*raw)) == Ok(qty),
        _ => true,
    };
    price_matches && quantity_matches
}

#[test]
fn independent_sale_fixed_operands_must_match_one_approved_rule() {
    use myrmeon_core::strategy::{Operand, RuleAction};
    let limit = Price::parse("105").unwrap();
    let mark = Price::parse("100").unwrap();
    let qty = Qty::parse("0.04").unwrap();
    let other = Qty::parse("0.1").unwrap();
    let rule = |price, quantity| RuleAction::PlaceNative {
        dynamic: None,
        side: myrmeon_core::ids::Side::Sell,
        price,
        quantity,
        total_pusd: None,
        reduce_only: false,
        native_order: myrmeon_core::native_order::NativeOrder {
            order_type: "LIMIT".into(),
            time_in_force: Some("GTC".into()),
            ..Default::default()
        },
    };
    let constant = |v: &str| Some(Operand::Const(Cash::parse(v).unwrap().raw()));
    let rules = [
        rule(constant("105"), constant("0.04")),
        rule(constant("100"), constant("0.1")),
    ];
    let matches = |p, q| rules.iter().any(|r| independent_sale_operands_match(r, p, q));
    assert!(matches(limit, qty) && matches(mark, other));
    assert!(!matches(mark, qty) && !matches(limit, other));
    assert!(!independent_sale_operands_match(&rule(None, constant("0.04")), limit, qty));
    assert!(!independent_sale_operands_match(&rule(constant("105"), None), limit, qty));
    let dynamic_price = rule(Some(Operand::BestAsk), constant("0.04"));
    assert!(independent_sale_operands_match(&dynamic_price, limit, qty));
    assert!(!independent_sale_operands_match(&dynamic_price, limit, other));
    let dynamic_qty = rule(constant("105"), Some(Operand::BaseFree));
    assert!(independent_sale_operands_match(&dynamic_qty, limit, other));
    assert!(!independent_sale_operands_match(&dynamic_qty, mark, other));
}

fn handle_proposal(runtime: &mut Runtime, session_id: u64, message: &Json) -> bool {
    handle_proposal_with_history(runtime, session_id, message, None)
}

fn handle_proposal_with_history(runtime: &mut Runtime, session_id: u64, message: &Json,
    history: Option<&myrmeon_core::core::IndependentSpotEvidence>) -> bool {
    let Ok(proposal) = protocol::proposal_from(message) else {
        send_to_id(
            &runtime.sessions,
            session_id,
            &protocol::error_message("BAD_PROPOSAL", "invalid proposal"),
        );
        return true;
    };
    if runtime.worker_by_strategy.get(&proposal.strategy_instance) != Some(&session_id) {
        return refuse_proposal(runtime, session_id, &proposal, "STALE_WORKER_SESSION");
    }
    let session_strategy = runtime
        .sessions
        .get(&session_id)
        .and_then(|s| s.strategy.clone());
    if session_strategy.as_ref() != Some(&proposal.strategy_instance) {
        send_to_id(
            &runtime.sessions,
            session_id,
            &protocol::error_message("STRATEGY_MISMATCH", "session is not this strategy"),
        );
        return true;
    }
    if runtime.shutdown.active() {
        return refuse_proposal(runtime, session_id, &proposal, "STOP_EFFECTIVE");
    }
    if let Some(reason) = lifecycle::resume::deferred_wait(runtime, &proposal, session_id) {
        return refuse_proposal(runtime, session_id, &proposal, reason);
    }
    if !lifecycle::resume::first_allowed(runtime, &proposal, message, session_id) {
        return false;
    }
    let session = &runtime.sessions[&session_id];
    let tracks_durable_cursor = session.durable_accepted_cursor.is_some();
    if session.managed_adoption {
        let matched = session.writer.shared.worker_history.lock().unwrap().as_ref()
            .is_some_and(|(_, history)| history.lock().unwrap().model_proposal_matches(message));
        if !matched { return refuse_proposal(runtime, session_id, &proposal, "MODEL_ADOPTION_UNVERIFIED"); }
        if let Some(trace) = runtime.trace.as_ref() {
            trace.record(Json::object().set("kind", Json::str("MODEL_ADMISSION"))
                .set("decision", Json::str(proposal.decision_key.as_string()))
                .set("input_cursor", message.get("model_input_cursor").cloned().unwrap_or(Json::Null))
                .set("model_adoptions", message.get("model_adoptions").cloned().unwrap_or(Json::Null)));
        }
    }
    let history_exhausted = session.writer.ordered_worker_inputs && session.writer.shared.worker_history.lock().unwrap().as_ref()
        .is_some_and(|(_, history)| history.lock().unwrap().exhausted);
    if history_exhausted {
        return refuse_proposal(runtime, session_id, &proposal, "WORKER_RECOVERY_INPUT_BUDGET_EXHAUSTED");
    }
    if session.strategy_version.as_deref() != Some(proposal.decision_key.strategy_version.as_str())
        || proposal.decision_key.strategy_id != proposal.strategy_instance {
        return refuse_proposal(runtime, session_id, &proposal, "INSTALLED_VERSION_MISMATCH");
    }
    // A second placement can reach the same owner while history, the
    // Journal or the first write is pending. Observe it before any economic
    // or busy-lease refusal. Re-entering the original proposal is not a rival.
    if history.is_none() && independent_spot::crossing(runtime, session, &proposal, message) {
        independent_spot::invalidate(runtime);
        return refuse_proposal(runtime, session_id, &proposal, "INDEPENDENT_SPOT_CROSSING_ORDER");
    }
    // Other workers may have committed only empty decisions since the cut.
    // A gap (even one financial event), reattachment after restart or any
    // non-empty action invalidates this proof. All normal admission checks run.
    let unchanged = review_revision_current(proposal.predecessor_revision, runtime.core().financial_revision(),
        runtime.idle_revisions.filter(|_| runtime.config.personal_books()));
    if session.economic_inputs && !unchanged
        && proposal.actions.iter().any(|a|matches!(a,Action::PlaceIoc{..}|Action::PlaceNative{..}|Action::BuyFakBudget{..})) {
        return refuse_proposal(runtime,session_id,&proposal,"ECONOMIC_INPUT_CHANGED");
    }
    let capital_managed = capital::managed(runtime, &proposal.strategy_instance);
    let native_worker_input = (!capital_managed && runtime.config.mode.uses_native_venue())
        .then(|| session.reader_closed.clone());
    if let Some(marker) = message.get("protection_leg") {
        let single = runtime.config.single_contract.as_ref()
            .is_some_and(|contract| contract.strategy == proposal.strategy_instance)
            || capital::single(runtime, &proposal.strategy_instance).is_some();
        #[cfg(feature="interval")]
        let series = runtime.interval_paper.as_ref().is_some_and(|pin| pin.strategy == proposal.strategy_instance);
        #[cfg(not(feature="interval"))]
        let series = false;
        if let Err(reason) = exit_guard::validate_route(marker, &proposal, single, series) {
            return refuse_proposal(runtime, session_id, &proposal, reason);
        }
    }
    if !capital_managed && !runtime.restart_grants.is_empty() && !scoped_restart_matches(
        &runtime.restart_grants, &proposal.strategy_instance, session.manifest_digest,
        session.program_digest, session.ready_generation, runtime.core().auth_generation(),
    ) {
        return refuse_proposal(runtime, session_id, &proposal, "SCOPED_RESTART_GRANT_REQUIRED");
    }
    #[cfg(feature="interval")]
    if runtime.series_worker.as_ref().is_some_and(|w|w.id==session_id)
        && session.reader_closed.load(std::sync::atomic::Ordering::Acquire) {
        return refuse_proposal(runtime, session_id, &proposal, "INTERVAL_WORKER_DISCONNECTED");
    }
    #[cfg(feature="interval")]
    if runtime.series_worker.as_ref().is_some_and(|w|w.id==session_id && w.rejoined)
        && (session.ready_generation!=Some(runtime.core().auth_generation())
            || !controlled_series::worker_safe(runtime,&proposal.strategy_instance)) {
        return refuse_proposal(runtime, session_id, &proposal, "INTERVAL_REJOIN_NOT_VERIFIED");
    }
    if native_worker_input.as_ref().is_some_and(|input| input.load(Ordering::Acquire))
        && proposal.actions.iter().any(Action::is_placement) {
        return refuse_proposal(runtime, session_id, &proposal, "STALE_WORKER_SESSION");
    }
    if !lifecycle::admit(runtime,&proposal.strategy_instance,session_id){return refuse_proposal(runtime,session_id,&proposal,"STRATEGY_NOT_ACTIVE");}
    #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    if let Some(result) = capital::cold_sale::admit(runtime,session_id,&proposal,message) {
        return result;
    }
    // The service-side send gate is checked before the Core: while the lane is stopped or
    // the economic restore is incomplete no order may even be approved into the writer.
    let restarted = capital_managed && capital::restart::allowed(runtime, &proposal.strategy_instance);
    if !runtime.economic_restore_complete && !restarted {
        return refuse_proposal(runtime, session_id, &proposal, "ECONOMIC_RESTORE_REQUIRED");
    }
    if runtime.stopped && !restarted || runtime.core().is_stopped()
        || restarted && proposal.actions.iter().any(|a| matches!(a, Action::Cancel { .. })) {
        return refuse_proposal(runtime, session_id, &proposal, "STOP_EFFECTIVE");
    }
    if runtime
        .stopped_strategies
        .contains(&proposal.strategy_instance)
    {
        return refuse_proposal(runtime, session_id, &proposal, "STRATEGY_STOP_EFFECTIVE");
    }
    if runtime.historical_read_pending && proposal.actions.iter().any(Action::is_placement) {
        return refuse_proposal(runtime, session_id, &proposal, "HISTORICAL_FINANCIAL_INPUT_PENDING");
    }
    if !runtime.config.live_strategy_expiries.is_empty()
        && runtime.config.live_strategy_expiries.contains_key(&proposal.strategy_instance)
        && proposal.actions.iter().any(|action| action.is_placement() || matches!(action, Action::Cancel { .. }))
        && !runtime.gateway.strategy_lease_active(&proposal.strategy_instance)
    {
        return refuse_proposal(runtime, session_id, &proposal, "STRATEGY_AUTHORIZATION_EXPIRED");
    }
    if runtime.backpressure {
        return refuse_proposal(runtime, session_id, &proposal, "GATEWAY_INTEGRITY_FAULT");
    }
    if runtime.gateway_disconnected {
        return refuse_proposal(runtime, session_id, &proposal, "GATEWAY_RECONCILING");
    }
    let capital_placement = capital_managed && proposal.actions.iter().any(Action::is_placement);
    let dispatch_release_required = capital_managed && capital::requires_dispatch_release(runtime)
        && proposal.actions.iter().any(|action| !matches!(action, Action::NoOrder));
    let independent_lease = (capital_placement && message.get("protection_leg").is_none()
        && runtime.config.product == Product::Spot)
        .then(|| independent_spot::candidate(runtime, &proposal.strategy_instance, session_id, Some(&proposal))).flatten();
    if history.is_some() && independent_lease.is_none() {
        return refuse_proposal(runtime, session_id, &proposal, "INDEPENDENT_SPOT_AUTHORITY_UNAVAILABLE");
    }
    let capital_lease = if capital_placement || dispatch_release_required {
        let Some(lease) = capital::placement_lease(runtime, &proposal.strategy_instance, session_id)
            .or(independent_lease) else {
            let reason = if order_isolation::required(runtime) {
                runtime.core().checked_order_scope(&order_isolation::missing_clients(runtime)).err()
            } else { None };
            return refuse_proposal(runtime, session_id, &proposal,
                reason.unwrap_or("CAPITAL_CONTRACT_SEND_GATE_CLOSED"));
        };
        Some(lease)
    } else { None };
    let placements = proposal.actions.iter().filter(|action| action.is_placement()).count();
    let isolated_worker = capital_placement && independent_lease.is_none()
        && (restarted || capital::independent_worker(runtime, &proposal.strategy_instance));
    if isolated_worker && message.get("protection_leg").is_some() {
        return refuse_proposal(runtime, session_id, &proposal, "INDEPENDENT_WORKER_AUTHORITY_REQUIRED");
    }
    if placements != 0 {
        if recovery_review::shared_conflict(runtime) {
            return refuse_proposal(runtime, session_id, &proposal, "RECOVERY_SHARED_CONFLICT");
        }
        if let Some(reason) = order_isolation::worker_dependency(runtime, &proposal) {
            return refuse_proposal(runtime, session_id, &proposal, reason);
        }
    }
    if let Some(reason) = client_session::proposal_denial(runtime, &proposal, placements) {
        return refuse_proposal(runtime, session_id, &proposal, reason);
    }
    if journal_admission_denial(runtime, placements).is_some() && !(risk_dispatch::available(runtime)
        && (message.get("protection_leg").is_some()
            || operator::approved_exit(runtime, &proposal))) {
        return refuse_proposal(runtime, session_id, &proposal, "JOURNAL_BACKPRESSURE");
    }
    let mono = runtime.authority.now();
    let validity=verified_deadline(runtime,session_id,&proposal,message);
    if (dispatch_release_required || isolated_worker) && validity.as_ref().and_then(|input| input.capital_send_lease) != capital_lease {
        return refuse_proposal(runtime, session_id, &proposal, "CAPITAL_INPUT_PREDATES_SCOPED_RELEASE");
    }
    let capital_lease = capital_lease.filter(|_| capital_placement);
    let worker_placement = WorkerPlacement {
        lease: capital_lease.map(|hash| (session_id, hash)), input: native_worker_input,
    };
    let mut deadline=validity.as_ref().map(|validity|validity.deadline_mono_ns);
    #[cfg(feature = "interval")]
    let grid_time = if let Some(pin) = runtime.interval_paper.as_mut().filter(|p| p.strategy == proposal.strategy_instance) {
        let current = pin.current_target(&proposal).and_then(|i| runtime.execution_books.get(i));
        if current.is_none_or(|book| book.cut_ref != proposal.cut_ref ||
            proposal.dependencies != [protocol::execution_price_ref(book, runtime.config.product)]) {
            return refuse_proposal(runtime, session_id, &proposal, "INTERVAL_EXECUTION_BOOK_CHANGED");
        }
        let core = runtime.domains.core(&runtime.risk_domain).expect("installed economic lane");
        let (t, ns) = match pin.authorize_interval(&proposal, message, runtime.authority.utc_now_ns(), core, &runtime.execution_books) {
            Ok(pair) => pair,
            Err(code) => return refuse_proposal(runtime, session_id, &proposal, code),
        };
        let Some(bound) = mono.ticks_ns.checked_add(ns) else {
            return refuse_proposal(runtime, session_id, &proposal, "INTERVAL_INVALID_EXPIRED_OR_USED");
        };
        deadline = deadline.map(|d| d.min(bound));
        Some(t)
    } else { None };
    // A typed proposal retains its original trigger cut identity, but the trusted
    // Service observation (not the older cut timestamp) is the decision time.
    let typed_execution = validity.as_ref().and_then(|validity|validity.typed.as_ref());
    let logical = typed_execution.map_or_else(|| proposal.cut_ref.logical_time.clone(), |(time,_)|time.clone());
    // Keep the actual (older) execution cut as evidence, but book the decision on its grid.
    #[cfg(feature = "interval")]
    let logical = if let Some(t) = grid_time { LogicalTime::new(logical.timeline_id, t) } else { logical };
    if proposal.actions.iter().any(|a|matches!(a,Action::Cancel{..})) && runtime.config.binance.is_none() && runtime.config.polymarket.is_none() {
        return refuse_proposal(runtime,session_id,&proposal,"CANCEL_TRANSPORT_UNAVAILABLE");
    }
    if proposal.auth_generation==runtime.core().auth_generation() && proposal.actions.iter().any(|a|a.is_placement() || matches!(a,Action::Cancel{..})) && deadline.is_none() {
        return refuse_proposal(runtime,session_id,&proposal,"ORIGINAL_ORDER_VALIDITY_REQUIRED");
    }
    if proposal.actions.iter().any(|a| matches!(a, Action::BuyFakBudget { .. } | Action::PlaceNative { total_pusd: Some(_), .. })) && !runtime.sessions.get(&session_id).is_some_and(|s|s.buy_budget_authorized) {
        return refuse_proposal(runtime,session_id,&proposal,"BUDGET_BUY_NOT_AUTHORIZED");
    }
    // Both scoped paths must enforce the approved operands and the same execution source.
    let spot_isolated = independent_lease.is_some() || (isolated_worker && runtime.config.product == Product::Spot);
    if proposal.actions.iter().any(Action::is_place_ioc) && !runtime.sessions.get(&session_id).is_some_and(|s| s.ioc_authorized) {
        return refuse_proposal(runtime, session_id, &proposal, "IOC_NOT_AUTHORIZED");
    }
    if proposal.actions.iter().any(|action| {
        let Action::PlaceNative { instrument, side, price, qty, total_pusd, reduce_only, native_order, .. } = action else { return false };
        !runtime.sessions.get(&session_id).is_some_and(|session| {
            let execution = session.execution_instrument.as_ref();
            // Only a slot that passed authorize_interval and the exact current
            // execution-book check above can select its own pre-approved token.
            #[cfg(feature = "interval")]
            let execution = if grid_time.is_some() {
                runtime.interval_paper.as_ref().filter(|pin| pin.strategy == proposal.strategy_instance)
                    .and_then(|pin| pin.current_target(&proposal))
            } else { execution };
            execution == Some(instrument) && session.native_rules.iter().any(|rule| {
                matches!(rule, myrmeon_core::strategy::RuleAction::PlaceNative {
                    side: approved_side, total_pusd: approved_budget, reduce_only: approved_reduction, native_order: approved_terms, dynamic, ..
                } if side == approved_side && reduce_only == approved_reduction && dynamic.as_ref().map_or_else(||native_order == approved_terms,|d|{
                        proposal.actions.len()==1 && d.permits(approved_terms,native_order)
                            && runtime.core().strategy_position(&proposal.strategy_instance,instrument)
                                .is_some_and(|(settled,p)|p==Some(settled))
                            && runtime.core().cached_gross_units(&proposal.strategy_instance,instrument)==Some(Cash::ZERO)
                    })
                    && total_pusd.is_some() == approved_budget.is_some()
                    && (!spot_isolated || independent_sale_operands_match(rule, *price, *qty)))
            })
        })
    }) {
        return refuse_proposal(runtime, session_id, &proposal, "NATIVE_RULE_NOT_AUTHORIZED");
    }
    let single = runtime.single_execution.is_some() && runtime.config.single_contract.as_ref()
        .is_some_and(|contract| contract.strategy == proposal.strategy_instance)
        && proposal.actions.iter().any(|action| !matches!(action, Action::NoOrder));
    let capital_single = capital_lease.is_some() && capital::single(runtime, &proposal.strategy_instance).is_some();
    if single || capital_single {
        use myrmeon_core::strategy::{Operand, RuleAction};
        if proposal.auth_generation != runtime.core().auth_generation() {
            return refuse_proposal(runtime, session_id, &proposal, "STALE_AUTH_GENERATION");
        }
        if runtime.single_execution.as_ref().is_some_and(|state| single && state.receipt.is_some())
            || capital_single && capital::single(runtime, &proposal.strategy_instance) == Some(true) {
            return refuse_proposal(runtime, session_id, &proposal, "SINGLE_CONTRACT_CONSUMED");
        }
        if single && runtime.single_execution.as_ref().is_none_or(|state| state.armed_until_ns.is_none()) {
            return refuse_proposal(runtime, session_id, &proposal, "SINGLE_CONTRACT_NOT_SUBMITTED");
        }
        if single && !runtime.gateway.strategy_lease_active(&proposal.strategy_instance) {
            return refuse_proposal(runtime, session_id, &proposal, "SINGLE_CONTRACT_AUTHORIZATION_EXPIRED");
        }
        let exact = if runtime.config.mode == Mode::Paper {
            let target = if capital_single {
                capital::paper_single_qty(runtime, &proposal.strategy_instance)
            } else {
                let state = runtime.single_execution.as_ref().expect("configured Paper contract");
                let Some(end) = state.paper_deadline_mono_ns.filter(|end| *end > mono.ticks_ns
                    && state.armed_until_ns.is_some_and(|until| until > jsonutil::now_ns())) else {
                    return refuse_proposal(runtime, session_id, &proposal, "SINGLE_CONTRACT_AUTHORIZATION_EXPIRED");
                };
                deadline = deadline.map(|d| d.min(end));
                runtime.config.single_contract.as_ref().and_then(|c| c.paper_qty)
            };
            matches!(proposal.actions.as_slice(), [Action::PlaceIoc { venue, instrument, product: Product::Spot,
                side: myrmeon_core::ids::Side::Buy, qty, .. }]
                if Some(*qty) == target && venue.as_str() == runtime.config.venue_name && instrument.as_str() == runtime.config.instrument)
        } else { match (proposal.actions.as_slice(), runtime.sessions[&session_id].native_rules.as_slice()) {
            ([Action::PlaceNative { price, qty, total_pusd, .. }],
             [RuleAction::PlaceNative { price: fixed_price, quantity, total_pusd: fixed_budget, .. }]) => {
                let price_matches = fixed_price.as_ref().is_none_or(|operand| matches!(operand,
                    Operand::Const(raw) if *raw == i128::from(price.raw())));
                let qty_matches = match quantity {
                    Some(Operand::Const(raw)) => myrmeon_core::ledger::cash_to_qty(Cash(*raw)) == Ok(*qty),
                    None => *qty == Qty::ZERO,
                    _ => false,
                };
                let budget_matches = match fixed_budget {
                    Some(Operand::Const(raw)) => *total_pusd == Some(Cash(*raw)),
                    None => total_pusd.is_none(),
                    _ => false,
                };
                price_matches && qty_matches && budget_matches
            }
            _ => false,
        }};
        if !exact {
            return refuse_proposal(runtime, session_id, &proposal, "SINGLE_CONTRACT_MISMATCH");
        }
    }
    if let Some((_,pin)) = typed_execution {
        if proposal.actions.iter().any(Action::is_placement) && !typed_execution_matches(*pin,&proposal.dependencies) {
            return refuse_proposal(runtime,session_id,&proposal,"EXACT_EXECUTION_PRICE_REQUIRED");
        }
    }
    let visible_at = LogicalTime::new(logical.timeline_id.clone(),logical.ticks_ns.max(proposal.cut_ref.available_at_ns));
    let mut marks=Vec::new();
    let mut reference = BTreeMap::new();
    let mut market_tickets = BTreeMap::new();
    let mut execution_books = BTreeMap::new();
    for action in &proposal.actions {
        if let Action::PlaceIoc{instrument,..} | Action::BuyFakBudget{instrument,..} | Action::PlaceNative { instrument, .. } = action {
            let mut bases = proposal.dependencies.iter().copied().chain(
                proposal.dependencies.is_empty().then(||proposal.cut_ref.digest()))
                .filter_map(|id|runtime.execution_prices.get(&id))
                .filter(|basis| &basis.instrument == instrument && protocol::execution_cut_visible_at(&basis.cut,&visible_at));
            let Some(basis) = bases.next() else { return refuse_proposal(runtime,session_id,&proposal,"EXACT_EXECUTION_PRICE_REQUIRED"); };
            if bases.next().is_some() {
                return refuse_proposal(runtime,session_id,&proposal,"AMBIGUOUS_EXECUTION_PRICE");
            }
            if (single || capital_single) && runtime.config.mode == Mode::Paper && !matches!(action,
                Action::PlaceIoc { price, .. } if basis.paper_best_ask == Some(*price)) {
                return refuse_proposal(runtime, session_id, &proposal, "SINGLE_CONTRACT_MISMATCH");
            }
            if spot_isolated && runtime.execution_books.get(instrument)
                .is_none_or(|book| book.cut_ref.source_generation != basis.cut.source_generation) {
                return refuse_proposal(runtime, session_id, &proposal, "INDEPENDENT_SPOT_EXECUTION_SOURCE_CHANGED");
            }
            if spot_isolated && action.is_place_ioc()
                && ((!unchanged && proposal.predecessor_revision != runtime.core().financial_revision())
                    || !independent_spot::ioc_authorized(runtime, &runtime.sessions[&session_id], action, basis)) {
                return refuse_proposal(runtime, session_id, &proposal, "INDEPENDENT_SPOT_IOC_RULE_MISMATCH");
            }
            // This is the authenticated execution book, not a worker-provided
            // or exchange timestamp. Cancels never enter this placement branch.
            if runtime.config.mode.uses_native_venue() {
                if let (Some(budget), Some(prior)) = (runtime.max_book_age_ns, deadline) {
                    let Some(tighter) = crate::lag_sample::book_deadline(runtime.start_mono,
                        runtime.start_wall, mono.ticks_ns, basis.cut.received_at_ns, budget, prior)
                    else { return refuse_proposal(runtime, session_id, &proposal, "EXECUTION_BOOK_STALE"); };
                    deadline = Some(tighter);
                }
            }
            // Preserve the exact trigger book for execution. Revalue existing
            // inventory against the newest visible, trusted service price.
            if runtime.config.product==Product::Spot &&
                (runtime.config.limits.max_position_notional.is_positive() || runtime.config.limits.max_account_position_notional.is_positive())
                && (history.is_some_and(|proof| proof.bounded_orders())
                    || matches!(action,Action::PlaceIoc{side:myrmeon_core::ids::Side::Buy,..}|Action::PlaceNative{side:myrmeon_core::ids::Side::Buy,..})) {
                let Some((price, valid_through)) = runtime.execution_books.get(instrument).and_then(|book| {
                    let now = runtime.risk_time(&book.cut_ref, mono.ticks_ns)?;
                    let price = book.last_price.or_else(|| book.bids.first().map(|l| l.price))?;
                    let remaining = book.cut_ref.original_deadline_ns.saturating_sub(now);
                    Some((price, mono.ticks_ns.saturating_add(remaining)))
                }) else {
                    return refuse_proposal(runtime,session_id,&proposal,"POSITION_LIMIT_PRICE_REQUIRED");
                };
                if spot_isolated {
                    deadline = deadline.map(|prior| prior.min(valid_through));
                }
                marks.push((instrument,price));
            }
            reference.insert(instrument.clone(),basis.price);
            if let Some(book) = &basis.book { execution_books.insert(instrument.clone(), book.clone()); }
            if let Some(ticket) = &basis.market {
                market_tickets.insert(instrument.clone(), ticket.clone());
            }
        }
    }
    if let (Some(lease), None) = (independent_lease, history) {
        if single || capital_single || reference.len() != 1 || deadline.is_none()
            || proposal.auth_generation != runtime.core().auth_generation()
            || independent_spot::start(runtime, session_id, &proposal, message, lease,
                deadline.expect("validated original input deadline")).is_err() {
            return refuse_proposal(runtime, session_id, &proposal, "INDEPENDENT_SPOT_EVIDENCE_UNAVAILABLE");
        }
        return true;
    }
    for (symbol, price) in marks { order_isolation::spot_mark(runtime, symbol, price); }
    // I05: route by the authenticated transport session + the proposal's own real scope
    // (venue/account/product/instrument) and the trusted per-domain authorization table. The
    // Worker never declares a risk domain; a proposal that does not belong to an authorized
    // real-account lane is rejected before any responsibility is installed.
    let current_auth_generation = runtime.core().auth_generation();
    let before = runtime.core().financial_revision();
    let lane_domain = runtime.risk_domain.clone();
    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    let opening = (!reference.is_empty()).then(|| spot_receipts::candidate(runtime)).flatten();
    let routing: Result<myrmeon_core::multidomain::DomainAdmission> =
        if proposal.auth_generation != current_auth_generation {
            // A stale-generation proposal can never install responsibility. Keep the Core as
            // the authority for that business rejection (STALE_AUTH_GENERATION receipt, as
            // before the multi-domain routing merge) instead of masking it as a route error.
            order_isolation::update_core(runtime, |core|
                core.admit_decision(&proposal, &logical, &mono, None))
                .map(move |admission| myrmeon_core::multidomain::DomainAdmission {
                    risk_domain: lane_domain,
                    admission,
                })
        } else {
            authenticated_session(
                &runtime.config,
                session_id,
                &proposal.strategy_instance,
                current_auth_generation,
            )
            .and_then(|session| {
                if let Some(evidence) = history {
                    if single || capital_single || reference.len() != 1
                        || runtime.domains.route_authenticated(&session, &proposal)? != runtime.risk_domain {
                        return Err(EconError::Unsupported("independent Spot order scope"));
                    }
                    return independent_spot::admit(runtime, session_id, &proposal, &logical,
                        *reference.values().next().unwrap(), deadline, evidence)
                        .map(|admission| DomainAdmission { risk_domain: lane_domain, admission });
                }
                runtime.admit_scoped(&session, &proposal, &logical, &mono, &reference, &execution_books,deadline)
            })
        };
    if runtime.capital_owner.is_some() {
        let after = runtime.core().financial_revision();
        if after != before {
            runtime.idle_revisions = if before.checked_add(1) == Some(after)
                && proposal.actions.iter().all(|a| matches!(a, Action::NoOrder))
                && routing.as_ref().is_ok_and(|r| r.risk_domain == runtime.risk_domain
                    && r.admission.receipt.economic_revision == after
                    && r.admission.receipt.order_refs.is_empty()
                    && matches!(r.admission.receipt.disposition, myrmeon_core::event::Disposition::Accepted)) {
                Some((runtime.idle_revisions.filter(|&(_, end)| end == before).map_or(before, |(start,_)| start),after))
            } else { None };
        }
    }
    if routing.as_ref().is_ok_and(|r| matches!(r.admission.receipt.disposition,
        myrmeon_core::event::Disposition::Conflict { .. })) {
        // The original decision may have outlived its submitting Worker. Use the Core's
        // recovered ownership, including its conservative treatment of an unowned old key.
        for (owner, _) in runtime.core().ledger().strategies() {
            if runtime.core().strategy_identity_conflicted(owner) {
                runtime.gateway.fence_identity_conflict(owner);
            }
        }
    }
    match routing {
        Ok(domain_admission) => {
            if domain_admission.risk_domain != runtime.risk_domain {
                // This revision configures exactly one real execution lane per service
                // process. A routed foreign lane would need its own Journal stream and
                // Gateway writer, so it is reported instead of being half-wired.
                runtime.diagnostics.append(runtime.config.status_file.with_extension("install-errors.log"),
                    &Json::object()
                        .set("kind", Json::str("UNSUPPORTED_ROUTED_DOMAIN"))
                        .set(
                            "risk_domain",
                            Json::str(domain_admission.risk_domain.as_str().to_string()),
                        ),
                );
                send_to_id(
                    &runtime.sessions,
                    session_id,
                    &protocol::error_message(
                        "ADMIT_ERROR",
                        "proposal routed to an unconfigured risk domain",
                    ),
                );
                return true;
            }
            let admission = domain_admission.admission;
            let receipt = admission.receipt.clone();
            lifecycle::resume::remember_refusal(runtime, session_id, &proposal, &receipt);
            runtime.decision_refusals.record(&receipt.disposition);
            if tracks_durable_cursor && receipt.disposition == Disposition::Accepted {
                lifecycle::resume::accepted(runtime, session_id, proposal.cut_ref.apply_sequence,
                    &receipt, !admission.submission_refs().is_empty());
                if let Some(cursor) = runtime.sessions.get_mut(&session_id).and_then(|s| s.durable_accepted_cursor.as_mut()) {
                    *cursor = (*cursor).max(receipt.accepted_cursor);
                }
            }
            let submission_refs: Vec<myrmeon_core::event::ApprovedOrderRef> =
                admission.submission_refs().to_vec();
            #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
            if !submission_refs.is_empty() { spot_receipts::seal(runtime, opening, &submission_refs); }
            #[cfg(feature = "interval")]
            if let Some(pin) = runtime.interval_paper.as_mut().filter(|p| p.strategy == proposal.strategy_instance) {
                if proposal.auth_generation == current_auth_generation
                    && !matches!(receipt.disposition, Disposition::Duplicate | Disposition::Conflict { .. }) {
                    pin.admitted(&proposal, &submission_refs);
                }
            }
            let queued_mono_ns = runtime.authority.now().ticks_ns;
            for cancel in &admission.cancel_intents {
                operator::queue_cancel(runtime, cancel, queued_mono_ns, true);
            }
            // Normal accepted decisions still submit immediately. A single contract
            // releases its first placement only from the verified Journal ACK path.
            if single {
                let state = runtime.single_execution.as_mut().expect("configured single contract");
                state.receipt = Some(receipt.clone());
                if let [order] = submission_refs.as_slice() {
                    state.pending = Some((order.clone(), market_tickets.get(&order.instrument).cloned(), ordinary_fence(&runtime.gateway, order)));
                }
            } else if capital_single {
                let placement = match submission_refs.as_slice() {
                    [order] => Some((order.clone(), market_tickets.get(&order.instrument).cloned())),
                    _ => None,
                };
                let lease = capital_lease.expect("single lease");
                if isolated_worker {
                    capital::single_decided(runtime, &proposal.strategy_instance, lease, &receipt, None);
                    if let Some((order, ticket)) = placement {
                        protection::refresh_resource(runtime);
                        order_isolation::queue(runtime, session_id, &order, ticket, lease);
                    }
                } else {
                    capital::single_decided(runtime, &proposal.strategy_instance, lease, &receipt, placement);
                }
            } else {
                if !submission_refs.is_empty() {
                    protection::refresh_resource(runtime);
                }
                for order in &submission_refs {
                    if let Some(evidence) = history {
                        independent_spot::queue(runtime, session_id, order, evidence,
                            independent_lease.expect("checked independent Spot lease"));
                        continue;
                    }
                    let ticket = market_tickets.get(&order.instrument).cloned();
                    // A drain has its own durable attempt and approved quantity.
                    // Retain that review even when the account also has held orders.
                    if operator::defer_worker_exit(runtime, order, &ticket, receipt.accepted_cursor, &worker_placement) {
                        continue;
                    }
                    if isolated_worker {
                        order_isolation::queue(runtime, session_id, order, ticket,
                            capital_lease.expect("checked worker lease"));
                        continue;
                    }
                #[cfg(feature = "interval")]
                if runtime.interval_paper.as_ref().is_some_and(|pin| pin.strategy == order.strategy_instance)
                    && runtime.config.interval_paper.as_ref().is_some_and(|s| matches!(s.str_field("schema"),Ok("interval-controlled/3"|"interval-live/3")))
                {
                    // The ingress thread can observe EOF before a priority Journal ACK.
                    // Bind both Readers and the submitting Worker now, before delivery to the writer.
                    let legs=runtime.interval_paper.as_ref().and_then(|pin|pin.pair_instruments(&order.instrument));
                    let owner=|id:&InstrumentId|runtime.execution_book_sources.get(id)
                        .and_then(|(sid,_)|runtime.sessions.get(sid))
                        .filter(|s|s.role==PeerRole::Reader).map(|s|s.reader_closed.clone());
                    let worker=runtime.sessions.get(&session_id).map(|s|s.reader_closed.clone());
                    if let (Some([Some(a),Some(b)]),Some(w))=(legs.map(|pair|pair.map(owner)),worker){
                        runtime.gateway.bind_series_sessions(order.logical_order_id,[a,b,w]);
                    }else{runtime.gateway.invalidate_series_order(order.logical_order_id);}
                    let through = runtime.core().seq().max(receipt.accepted_cursor);
                    runtime.pending_series.push_back((through, (order.clone(), ticket, capital_lease, leased_fence(&runtime.gateway, order, capital_lease.map(|hash| (session_id, hash))))));
                    continue;
                }
                    if let Some(leg)=message.get("protection_leg") {
                        if exit_guard::queue_worker(runtime,&proposal,order,leg,ticket,&worker_placement,&logical,&mono).is_err() {
                            exit_guard::seal(runtime,order.logical_order_id,&mono);
                        }
                        continue;
                    }
                    submit_worker_placement(runtime, order, ticket, queued_mono_ns, &worker_placement);
                }
            }
            trace_proposal(
                runtime,
                "ADMIT",
                &proposal,
                Some(receipt.disposition.to_json()),
                submission_refs.len(),
                None,
            );
            flush_core_events(runtime);
            let tracked = (runtime.config.mode == Mode::Paper && tracks_durable_cursor
                && matches!(receipt.disposition, Disposition::Rejected { .. }))
                .then(|| runtime.sessions.get(&session_id).and_then(lifecycle::history_head)).flatten();
            if send_to_id(&runtime.sessions, session_id, &protocol::receipt_message(&receipt)) {
                if let Some(before) = tracked {
                    lifecycle::pause::record_rejection(runtime, session_id, before, &proposal, &receipt);
                }
            }
        }
        Err(err) => {
            *runtime
                .admission_rejects
                .entry(err.to_string())
                .or_insert(0) += 1;
            trace_proposal(
                runtime,
                "ADMIT_REJECTED",
                &proposal,
                None,
                0,
                Some(&err.to_string()),
            );
            if history.is_some() {
                // Independent admission is staged. A failed proof installed nothing.
                return refuse_proposal(runtime, session_id, &proposal, "INDEPENDENT_SPOT_PROOF_REJECTED");
            }
            send_to_id(
                &runtime.sessions,
                session_id,
                &protocol::error_message("ADMIT_ERROR", &err.to_string()),
            );
        }
    }
    true
}

/// Authorize one declared market source binding against the service's configured public
/// data sources. Data authorization is separate from execution authorization: a Spot lane
/// may consume Perp funding, but nothing here grants Perp execution.
fn authorize_binding_in(
    sources: &[MarketSource],
    binding: &SourceBinding,
) -> std::result::Result<(), &'static str> {
    let source = sources.iter().find(|source| {
        source.venue == binding.venue.as_str()
            && source.instrument == binding.instrument.as_str()
            && source.product == binding.product
    });
    let Some(source) = source else {
        return Err("UNAUTHORIZED_SOURCE");
    };
    if !source.channels.contains(&binding.channel) {
        return Err("UNAUTHORIZED_CHANNEL");
    }
    if source.authorized_scope != binding.authorized_scope {
        return Err("UNAUTHORIZED_DATA_SCOPE");
    }
    Ok(())
}

fn authorize_binding(
    runtime: &Runtime,
    binding: &SourceBinding,
) -> std::result::Result<(), &'static str> {
    authorize_binding_in(&runtime.config.market_sources, binding)
}

/// Authorize an already-announced source binding by its exact identity. Returns the
/// declared binding so delivery matching stays tied to what the feed announced.
fn declared_binding<'a>(
    runtime: &'a Runtime,
    event: &NormalizedMarketEvent,
) -> std::result::Result<&'a SourceBinding, &'static str> {
    let Some(declared) = runtime.source_bindings.get(&event.binding.alias).and_then(|routes| routes.get(&event.binding.instrument)) else {
        return Err("UNDECLARED_SOURCE");
    };
    if declared.channel != event.kind
        || declared.venue != event.binding.venue
        || declared.product != event.binding.product
        || declared.instrument != event.binding.instrument
        || declared.schema_version != event.binding.schema_version
    {
        return Err("SOURCE_IDENTITY_MISMATCH");
    }
    Ok(declared)
}

/// A Reader announces exactly which channels/depth/schema it provides and under which
/// public-data authorization. The declaration is validated as a whole: partially
/// authorized feeds are rejected rather than silently delivering a subset.
fn handle_reader_capability(runtime: &mut Runtime, session_id: u64, message: &Json) -> bool {
    let Ok(capability) = protocol::reader_capability_from(message) else {
        send_to_id(
            &runtime.sessions,
            session_id,
            &protocol::error_message("BAD_READER_CAPABILITY", "invalid capability declaration"),
        );
        return false;
    };
    #[cfg(feature="interval")]
    if controlled_series::managed(&runtime.config) && capability.bindings.iter().any(|b|
        (b.venue.as_str()=="polymarket" && b.product==Product::PredictionClaim)
            != runtime.sessions.get(&session_id).is_some_and(|s|s.managed_reader)) {
        send_to_id(&runtime.sessions,session_id,&protocol::error_message("SERIES_READER_SCOPE","managed outcome requires internal Reader"));
        return false;
    }
    for binding in &capability.bindings {
        if let Err(reason) = authorize_binding(runtime, binding) {
            runtime.diagnostics.append(runtime.config.status_file.with_extension("install-errors.log"),
                &Json::object()
                    .set("kind", Json::str("READER_UNAUTHORIZED"))
                    .set("session", Json::int(session_id as i64))
                    .set("alias", Json::str(binding.alias.clone()))
                    .set("venue", Json::str(binding.venue.as_str().to_string()))
                    .set("product", Json::str(binding.product.as_str()))
                    .set("instrument", Json::str(binding.instrument.as_str().to_string()))
                    .set("channel", Json::str(binding.channel.as_str()))
                    .set("reason", Json::str(reason)),
            );
            send_to_id(
                &runtime.sessions,
                session_id,
                &protocol::error_message(
                    reason,
                    &format!(
                        "source binding {} ({}:{}/{}) is not authorized",
                        binding.alias,
                        binding.venue.as_str(),
                        binding.instrument.as_str(),
                        binding.channel.as_str()
                    ),
                ),
            );
            return false;
        }
    }
    // Reject alias identity conflicts instead of letting two feeds overwrite each other.
    for binding in &capability.bindings {
        if let Some(routes) = runtime.source_bindings.get(&binding.alias) {
            // Native Readers reuse e.g. spot-book on each instrument. Only
            // independently installed account routes may share that name.
            let installed = |b: &SourceBinding| runtime.config.personal_books()
                && b.product == runtime.config.product
                && runtime.core().instrument_base(&b.instrument).is_some();
            if routes.values().any(|existing| existing.venue != binding.venue
                || existing.product != binding.product
                || (existing.instrument != binding.instrument && !(installed(existing) && installed(binding)))
                || existing.channel != binding.channel
                || existing.schema_version != binding.schema_version
                || existing.authorized_scope != binding.authorized_scope)
            {
                send_to_id(
                    &runtime.sessions,
                    session_id,
                    &protocol::error_message(
                        "SOURCE_ALIAS_CONFLICT",
                        &format!("source alias {} already declared by another feed", binding.alias),
                    ),
                );
                return false;
            }
        }
    }
    let session = runtime.sessions.get(&session_id);
    let session_known = session.is_some();
    if !session_known {
        return false;
    }
    for binding in &capability.bindings {
        runtime
            .source_bindings
            .entry(binding.alias.clone()).or_default()
            .insert(binding.instrument.clone(), binding.clone());
    }
    runtime.reader_sources.insert(
        session_id,
        ReaderSource {
            feed: capability.feed.clone(),
            capability: capability.capability.clone(),
            bindings: capability.bindings.clone(),
            observations: vec![None; capability.bindings.len()],
            qualification: capability.qualification.clone(),
            session_id,
            cuts: 0,
            typed_frames: 0,
            typed_events: 0,
            gaps: 0,
            last_gap: None,
            book_gaps: Default::default(),
            last_cut_sequence: 0,
            last_input: None,
        },
    );
    let ack = protocol::message(protocol::READER_AUTHORIZED)
        .set("feed", Json::str(capability.feed.clone()))
        .set(
            "channels",
            Json::array(
                capability
                    .capability
                    .channels
                    .iter()
                    .map(|channel| Json::str(channel.as_str()))
                    .collect(),
            ),
        )
        .set(
            "max_depth",
            Json::int(capability.capability.max_depth as i64),
        )
        .set("session", Json::int(session_id as i64));
    send_to_id(&runtime.sessions, session_id, &ack);
    write_status(runtime);
    true
}

// Compact execution cuts can name the trading venue directly. They share
// the same gap fence as cuts from its mapped public feed.
fn invalidate_execution_gap(runtime: &mut Runtime, session_id: u64, event: &NormalizedMarketEvent) {
    let b = &event.binding;
    if !matches!(b.channel, ChannelKind::BookSnapshot | ChannelKind::BookDelta) {
        return;
    }
    let paper_spot = runtime.config.mode == Mode::Paper && runtime.config.product == Product::Spot;
    let venue = runtime.config.venue_name.as_str();
    let direct_paper_book = paper_spot && b.product == Product::Spot && b.venue.as_str() == venue
        && runtime.core().instrument_base(&b.instrument).is_some();
    if runtime.config.binance.is_none() && !direct_paper_book {
        if let Some(reader) = runtime.reader_sources.get_mut(&session_id) {
            reader.book_gaps.insert((b.venue.clone(), b.product, b.instrument.clone(),
                b.authorized_scope.clone(), event.provenance.clone()));
        }
        return;
    }
    if b.product != runtime.config.product {
        return;
    }
    if b.venue.as_str() != venue
        && crate::binance::public_execution_source(b.product, venue) != Some(b.venue.as_str()) {
        return;
    }
    // The resumed Worker is bound to the configured execution instrument.
    if paper_spot && b.instrument.as_str() == runtime.config.instrument {
        runtime.gateway.invalidate_shared_paper_book();
    }
    // A recovered snapshot does not revive a pending sale based on the old cut.
    if runtime.config.product == Product::Spot && runtime.config.mode.uses_native_venue() {
        independent_spot::invalidate_market(runtime, &b.instrument);
        runtime.gateway.review_placements(|order, _| order.instrument != b.instrument);
        runtime.domains.core_mut(&runtime.risk_domain).expect("installed economic lane")
            .set_spot_position_mark(&b.instrument, Price::ZERO);
    }
    runtime.execution_gaps.record(event);
    runtime.execution_books.remove(&b.instrument);
    protection::loss::price(runtime, &b.instrument);
    runtime.execution_book_sources.remove(&b.instrument);
    runtime.execution_prices.invalidate_instrument(&b.instrument);
}

/// Typed relay frame from an announced Reader. Every fact is validated against the
/// announced source identity and dispatched to exactly the Workers that declared it.
fn handle_market_event(runtime: &mut Runtime, session_id: u64, message: &Json) -> bool {
    let Ok((events, boundary, _account)) = protocol::market_event_from(message) else {
        send_to_id(
            &runtime.sessions,
            session_id,
            &protocol::error_message("BAD_MARKET_EVENT", "invalid typed market frame"),
        );
        return true;
    };
    if events.iter().any(|e|runtime.reader_sources.get(&session_id).is_none_or(|r|!r.bindings.iter().any(|b|subscription_matches_event(b,e)))) {
        send_to_id(&runtime.sessions,session_id,&protocol::error_message("READER_SOURCE_MISMATCH","undeclared source on this session"));return true;
    }
    for event in &events {
        if let Err(error) = event.validate() {
            send_to_id(
                &runtime.sessions,
                session_id,
                &protocol::error_message("BAD_MARKET_EVENT", &error.to_string()),
            );
            return true;
        }
        if let Err(reason) = declared_binding(runtime, event) {
            send_to_id(
                &runtime.sessions,
                session_id,
                &protocol::error_message(
                    reason,
                    &format!(
                        "typed event from {} is not the announced source identity",
                        event.binding.alias
                    ),
                ),
            );
            return true;
        }
    }
    paper_margin::observe(runtime, session_id, &events, message);
    lifecycle::capture(runtime,&events);
    #[cfg(feature = "polymarket-native")]
    if let Some(venue) = &runtime.prediction_transport {
        venue.observe_ticks(&events);
    }
    #[cfg(feature = "interval")]
    if let Some(pin) = runtime.interval_paper.as_mut() {
        pin.observe(&events, false);
        for e in &events {
            if matches!(e.binding.channel, ChannelKind::BookSnapshot | ChannelKind::BookDelta)
                && pin.pair_book_ready(&e.binding.instrument) == Some(false) {
                pin.fence_series_books(Some(&e.binding.instrument), true, &runtime.gateway);
            }
        }
    }
    runtime.market_stats.typed_frames_received += 1;
    runtime.market_stats.typed_events_received += events.len() as u64;
    let gap = events
        .iter()
        .find(|event| event.continuity.status == QualityStatus::Gap);
    if let Some(gap_event) = gap {
        runtime.market_stats.gap_events += 1;
        for event in events.iter().filter(|e| e.continuity.status == QualityStatus::Gap) {
            invalidate_execution_gap(runtime, session_id, event);
        }
        if let Some(reader) = runtime.reader_sources.get_mut(&session_id) {
            reader.gaps += 1;
            reader.last_gap = Some(
                Json::object()
                    .set("channel", Json::str(gap_event.kind.as_str()))
                    .set("alias", Json::str(gap_event.binding.alias.clone()))
                    .set("status", Json::str(gap_event.continuity.status.as_str()))
                    .set("reason", Json::str(gap_event.continuity.reason.clone()))
                    .set(
                        "generation",
                        Json::int(gap_event.source_generation as i64),
                    )
                    .set("sequence", Json::int(gap_event.source_sequence as i64)),
            );
        }
    }
    if let Some(reader) = runtime.reader_sources.get_mut(&session_id) {
        reader.observed(message, &events, None);
        reader.typed_frames += 1;
        reader.typed_events += events.len() as u64;
    }
    let before = runtime.market_stats.dispatched_events;
    broadcast_market_events(runtime, session_id, &events, boundary.as_ref(),message.get("published_utc_ns").and_then(Json::as_i64));
    let dispatched = runtime.market_stats.dispatched_events.saturating_sub(before);
    if dispatched < events.len() as u64 {
        runtime.market_stats.undispatched_events += events.len() as u64 - dispatched;
    }
    true
}

/// Accept one exact pinned cut from an authorized source. The execution lane's cut also
/// updates the venue book; other authorized public sources only feed subscribed Workers.
fn handle_market_cut(runtime: &mut Runtime, session_id: u64, message: &Json) -> bool {
    let Ok(cut) = message
        .get("cut")
        .ok_or_else(|| EconError::InvalidJson("missing cut".into()))
        .and_then(MarketCut::from_json)
    else {
        return true;
    };
    if let Err(err) = cut.validate() {
        send_to_id(
            &runtime.sessions,
            session_id,
            &protocol::error_message("BAD_CUT", &err.to_string()),
        );
        return true;
    }
    let source_scope = normal_cut_source_scope(&cut);
    let reader = runtime.reader_sources.get(&session_id);
    #[cfg(feature="interval")]
    if controlled_series::managed(&runtime.config) && cut.venue.as_str()=="polymarket"
        && (reader.is_none() || !runtime.sessions.get(&session_id).is_some_and(|s|s.managed_reader)) { return false; }
    let mut candidates = runtime.config.market_sources.iter()
        .filter(|source| source.scope()==source_scope && source.venue==cut.venue.as_str() && source.instrument==cut.instrument.as_str()
            && source.channels.iter().any(|ch| matches!(ch,ChannelKind::BookSnapshot | ChannelKind::BookDelta))
            && reader.is_none_or(|r|r.capability.product==source.product && r.bindings.iter().any(|b|b.venue==cut.venue && b.instrument==cut.instrument)));
    let Some(source) = candidates.next() else {
        send_to_id(&runtime.sessions,session_id,&protocol::error_message("CUT_SCOPE_MISMATCH",&source_scope));return true;
    };
    let product=source.product;
    if candidates.any(|other|other.product!=product) {
        send_to_id(&runtime.sessions,session_id,&protocol::error_message("AMBIGUOUS_CUT_SOURCE",&source_scope));return true;
    }
    let scope=format!("{}:{}",product.as_str(),source_scope);
    let typed_events = match message.get("events") {
        None => Vec::new(),
        Some(rows) => match rows.as_array().map(|a|a.iter().map(NormalizedMarketEvent::from_json).collect::<Result<Vec<_>>>()) {
            Some(Ok(events)) => events,
            _ => {send_to_id(&runtime.sessions,session_id,&protocol::error_message("BAD_CUT_EVENTS",&source_scope));return true;}
        }
    };
    for e in &typed_events {
        if e.validate().is_err() || e.binding.venue!=cut.venue || e.binding.instrument!=cut.instrument || e.binding.product!=product
            || e.source_generation!=cut.cut_ref.source_generation || e.logical_time.timeline_id!=cut.cut_ref.logical_time.timeline_id
            || reader.is_none_or(|r| !r.bindings.iter().any(|b|subscription_matches_event(b,e))) {
            send_to_id(&runtime.sessions,session_id,&protocol::error_message("CUT_EVENT_SOURCE_MISMATCH",&source_scope));return true;
        }
    }
    let previous = runtime
        .last_cut_seq_by_scope
        .get(&scope)
        .copied()
        .unwrap_or(0);
    let old = runtime.last_cut_ref_by_scope.get(&scope);
    if cut.cut_ref.scope.as_str() != source_scope || old.is_some_and(|r| cut.cut_ref.source_generation < r.source_generation ||
        (cut.cut_ref.source_generation == r.source_generation && cut.cut_ref.apply_sequence <= previous)) {
        send_to_id(
            &runtime.sessions,
            session_id,
            &protocol::error_message("STALE_CUT", "apply sequence regression"),
        );
        return true;
    }
    runtime
        .last_cut_seq_by_scope
        .insert(scope.clone(), cut.cut_ref.apply_sequence);
    runtime
        .last_cut_ref_by_scope
        .insert(scope.clone(), cut.cut_ref.clone());
    paper_margin::observe(runtime, session_id, &typed_events, message);
    lifecycle::capture(runtime,&typed_events);
    #[cfg(feature = "polymarket-native")]
    if let Some(venue) = &runtime.prediction_transport {
        venue.observe_ticks(&typed_events);
    }
    runtime.market_stats.cuts_received += 1;
    let mut new_liquidity_baseline = false;
    if let Some(reader) = runtime.reader_sources.get_mut(&session_id) {
        reader.observed(message, &typed_events, Some(&cut));
        reader.cuts += 1;
        reader.last_cut_sequence = cut.cut_ref.apply_sequence;
        for event in typed_events.iter().filter(|e| e.continuity.status == QualityStatus::Complete
            && matches!(e.payload, myrmeon_core::market::MarketPayload::Book { is_snapshot: true, .. })) {
            new_liquidity_baseline |= reader.book_gaps.remove(&(event.binding.venue.clone(), event.binding.product,
                event.binding.instrument.clone(), event.binding.authorized_scope.clone(), event.provenance.clone()));
        }
    }
    for event in typed_events.iter().filter(|e| e.continuity.status == QualityStatus::Gap) {
        invalidate_execution_gap(runtime, session_id, event);
    }
    if product == runtime.config.product && runtime.execution_gaps.blocked(&cut.instrument) {
        new_liquidity_baseline |= runtime.execution_gaps.resolve(&cut, &typed_events);
    }
    let book_gap = runtime.execution_gaps.blocked(&cut.instrument);
    let binance_public_book = runtime.config.binance.is_some()
        && crate::binance::public_execution_source(product, &runtime.config.venue_name) == Some(cut.venue.as_str())
        && !cut.bids.is_empty() && !cut.asks.is_empty()
        && runtime.reader_sources.contains_key(&session_id)
        && typed_events.iter().any(|event| event.continuity.status == QualityStatus::Complete
            && matches!(event.payload, myrmeon_core::market::MarketPayload::Book { .. }));
    let is_execution_lane = product == runtime.config.product && !book_gap
        && (cut.venue.as_str() == runtime.config.venue_name || binance_public_book)
        && runtime.core().instrument_base(&cut.instrument).is_some();
    if is_execution_lane {
        #[cfg(feature = "interval")]
        if let Some(pin) = runtime.interval_paper.as_mut() {
            pin.observe(&typed_events, true);
            let crossed = matches!((cut.bids.first(),cut.asks.first()), (Some(b),Some(a)) if b.price >= a.price);
            if pin.pair_book_ready(&cut.instrument) == Some(false) || cut.asks.is_empty() || crossed {
                pin.fence_series_books(Some(&cut.instrument), crossed, &runtime.gateway);
            }
        }
        independent_spot::observe_mark(runtime, &cut);
        order_isolation::observe_spot_mark(runtime, &cut);
        runtime.execution_books.insert(cut.instrument.clone(),cut.clone());
        protection::loss::price(runtime,&cut.instrument);
        #[cfg(feature="interval")]
        let paired=runtime.interval_paper.as_ref().is_some_and(|p|p.pair_book_ready(&cut.instrument).is_some());
        #[cfg(not(feature="interval"))]
        let paired=false;
        if paired || runtime.config.has_manual_book() || runtime.restore.current_writer.is_some() && runtime.restore.epoch > 1 {
            let cut_window = cut.cut_ref.original_deadline_ns.saturating_sub(cut.cut_ref.available_at_ns.max(cut.cut_ref.logical_time.ticks_ns));
            let delivery_age = message.get("published_utc_ns").and_then(Json::as_i64)
                .map_or(0, |published| runtime.authority.utc_now_ns().saturating_sub(published).max(0));
            let received = Instant::now();
            let fresh_until = received.checked_add(Duration::from_nanos(cut_window.saturating_sub(delivery_age).max(0) as u64))
                .unwrap_or(received);
            runtime.execution_book_sources.insert(cut.instrument.clone(), (session_id, fresh_until));
        }
        runtime.last_cut_seq = cut.cut_ref.apply_sequence;
        // Drop only expired authority on the same instrument. Keep references for
        // outstanding decisions even if a more recent cut has arrived.
        runtime.execution_prices.expire_before(&cut.instrument, cut.cut_ref.available_at_ns);
        let execution_ref=protocol::execution_price_ref(&cut,product);
        let ticket=runtime.venue_market.as_ref().map(|writer|writer.publish(&cut,execution_ref,new_liquidity_baseline));
        if let Some(price) = cut.last_price.or_else(||cut.bids.first().map(|l|l.price)) {
            let price_input = ExecutionPrice {
                instrument: cut.instrument.clone(),
                price,
                cut: cut.cut_ref.clone(),
                market: ticket,
                paper_best_ask: if runtime.config.mode == Mode::Paper { cut.asks.first().map(|ask| ask.price) } else { None },
                book: (runtime.config.product == Product::Perpetual && !runtime.config.perp_execution_policies.is_empty()
                    && (runtime.config.mode != Mode::Live || binance_public_book)).then(|| cut.clone()),
            };
            runtime.execution_prices.insert(execution_ref, price_input.clone());
            // A historical worker may supply only an unqualified trigger cut digest.
            if !runtime.authorized_sources.iter().any(|source| source.venue==cut.venue.as_str() &&
                source.instrument==cut.instrument.as_str() && source.product!=product) {
                runtime.execution_prices.insert(cut.cut_ref.digest(),price_input);
            }
        }
    }
    broadcast_cut(runtime, session_id, &cut, product, &typed_events,message.get("published_utc_ns").and_then(Json::as_i64));
    true
}

fn worker_recovery_scope(runtime: &Runtime, strategy: &StrategyId, manifest: Digest, program: Option<Digest>) -> String {
    crate::worker::receipts::scope(runtime.risk_domain.as_str(), &runtime.config.logical_run,
        strategy.as_str(), manifest, program)
}

fn handle_checkpoint_watermark(runtime: &mut Runtime, session_id: u64, message: &Json) -> bool {
    let Some(session) = runtime.sessions.get(&session_id) else { return false; };
    let (Some(strategy), Some(manifest), Some(accepted_cursor)) =
        (session.strategy.clone(), session.manifest_digest, session.durable_accepted_cursor)
    else {
        return false;
    };
    let scope = worker_recovery_scope(runtime, &strategy, manifest, session.program_digest);
    let Some(supervisor) = durable_supervisor_for_session(runtime, session_id) else {
        // A negotiated managed Worker must never advance a durable watermark through the
        // legacy memory-only path when no trusted-root supervisor exists.
        if session.writer.ordered_worker_inputs {
            send_to_id(
                &runtime.sessions,
                session_id,
                &checkpoint_reply_rejected(0, "WORKER_DURABLE_SUPERVISOR_UNAVAILABLE"),
            );
        }
        return false;
    };
    if message.str_field("manifest_digest").ok() != Some(manifest.hex().as_str())
        || message.str_field("scope").ok() != Some(scope.as_str())
    {
        send_to_id(&runtime.sessions, session_id, &checkpoint_reply_rejected(0, "CHECKPOINT_INSTALLATION_MISMATCH"));
        return false;
    }
    let decision = supervisor
        .lock()
        .map(|mut supervisor| supervisor.submit_checkpoint_ack(message, accepted_cursor, false))
        .unwrap_or(AckDecision::Rejected(checkpoint_reply_rejected(0, "WORKER_DURABLE_SUPERVISOR_UNAVAILABLE")));
    match decision {
        AckDecision::Verify(job) => {
            if runtime.checkpoint_verify_tx.try_send(*job).is_err() {
                // Bounded hand-off: never an unbounded verifier queue. Fail closed and
                // answer the Worker explicitly; the watermark stays where it was.
                let reply = supervisor
                    .lock()
                    .ok()
                    .and_then(|mut supervisor| supervisor.fail_pending("CHECKPOINT_VERIFICATION_QUEUE_FULL"));
                if let Some(reply) = reply {
                    send_to_id(&runtime.sessions, session_id, &reply);
                }
            }
        }
        AckDecision::Duplicate(reply) | AckDecision::Stale(reply) | AckDecision::Rejected(reply) => {
            send_to_id(&runtime.sessions, session_id, &reply);
        }
    }
    true
}

fn durable_supervisor_for(runtime: &Runtime, strategy: &StrategyId) -> Option<Arc<Mutex<DurableWorkerSupervisor>>> {
    runtime
        .durable_workers
        .iter()
        .find(|(key, _)| key.strategy == strategy.as_str())
        .map(|(_, supervisor)| supervisor.clone())
}

fn durable_supervisor_for_session(runtime: &Runtime, session: u64) -> Option<Arc<Mutex<DurableWorkerSupervisor>>> {
    runtime
        .durable_workers
        .values()
        .find(|supervisor| supervisor.lock().is_ok_and(|supervisor| supervisor.identity.owner_session == session))
        .cloned()
}

/// Consume one background real-file verification result. Only this path may advance the
/// durable watermark, evict the persisted/in-memory suffix, and reply to the Worker.
fn on_worker_checkpoint_verified(runtime: &mut Runtime, result: CheckpointVerificationResult) {
    let Some(supervisor) = runtime.durable_workers.get(&result.key).cloned() else { return; };
    let (reply, owner, fence, catch_up, paused) = {
        let Ok(mut supervisor) = supervisor.lock() else { return; };
        let owner = supervisor.identity.owner_session;
        let catch_up = if let Some(CatchUpCheckpoint::Reported { input, accepted, digest }) = supervisor.catch_up {
            if result.owner_session != owner || !supervisor.pending.as_ref().is_some_and(|p| p.generation == result.generation) {
                return; // A retired session or verifier retry cannot affect the live attempt.
            }
            let Ok(id) = StrategyId::new(result.key.strategy.clone()) else { return; };
            supervisor.sync_suffix_fence();
            // A paused candidate is never enrolled in same-Service recovery.
            // Its final authority check runs after the verified file result.
            let authorized = if supervisor.paused_account.is_some() {
                lifecycle::resume::pending(runtime,&id).is_some()
                    && runtime.worker_by_strategy.get(&id) == Some(&owner)
            } else { lifecycle::catch_up_authorized(runtime, &id, owner, input, accepted) };
            Some((id, input, accepted, digest, authorized))
        } else { None };
        let reply = if catch_up.as_ref().is_some_and(|(_, _, _, _, allowed)| !allowed || supervisor.fence.is_some()) {
            supervisor.fail_pending("CATCH_UP_AUTHORITY_LOST")
        } else {
            supervisor.on_verification_result(&result, Instant::now())
        };
        #[cfg(test)]
        if let (Some(_), Some(reply)) = (&catch_up, &reply) {
            paper_recovery_cuts::resolved(&supervisor, reply);
        }
        supervisor.sync_suffix_fence();
        let fence = supervisor.take_unreported_fence();
        (reply, owner, fence, catch_up, supervisor.paused_account.is_some())
    };
    if let Some(reply) = reply {
        let verified = reply.str_field("type") == Ok("WORKER_CHECKPOINT_VERIFIED");
        // Keep the original fast path for ordinary verification. Only the
        // paused account handoff needs a second durable record before ACK.
        let deferred = paused && verified;
        let delivered = fence.is_none() && !deferred && send_to_id(&runtime.sessions, owner, &reply);
        if let Some((id, input, accepted, digest, _)) = catch_up {
            if (deferred || delivered) && fence.is_none() && verified {
                if paused {
                    if let Err(error) = lifecycle::resume::confirm(runtime,&id,owner,&reply) {
                        lifecycle::resume::blocked(runtime,&id,error);
                        fence_durable_strategy(runtime,id.as_str(),"PAUSED_RESUME_FAILED");
                        return;
                    }
                } else {
                    let Ok(mut supervisor) = supervisor.lock() else { return; };
                    supervisor.catch_up = None;
                    supervisor.catch_up_anchor = None;
                    drop(supervisor);
                    lifecycle::confirm_catch_up(runtime, &id, owner, input, accepted, digest, Some(&reply));
                }
                runtime.sessions[&owner].writer.release_catch_up();
            } else {
                if let Ok(mut supervisor) = supervisor.lock() { supervisor.catch_up = Some(CatchUpCheckpoint::Failed); }
                lifecycle::block_recovery(runtime, &id, "CATCH_UP_CHECKPOINT_UNVERIFIED");
            }
        }
    }
    if let Some(reason) = fence {
        fence_durable_strategy(runtime, &result.key.strategy, reason);
    }
    write_status(runtime);
}

/// Explicitly fence exactly the affected strategy: close only its Worker session, keep
/// recovery-required observable, and never drop the persisted suffix data.
fn fence_durable_strategy(runtime: &mut Runtime, strategy_tag: &str, reason: &'static str) {
    let Ok(strategy) = StrategyId::new(strategy_tag.to_string()) else { return; };
    runtime.durable_fences.insert(strategy.clone(), reason);
    if runtime.config.mode == Mode::Paper && lifecycle::managed(runtime, strategy_tag)
        && (reason.starts_with("SUFFIX_")
            || matches!(reason, "CHECKPOINT_SUFFIX_UNAVAILABLE" | "PENDING_REFUSAL_UNAVAILABLE"))
    {
        // Keep the owner evidence for reconciliation. A failed input store
        // cannot authorize another placement or close an earlier order.
        runtime.gateway.stop_strategy(&strategy, reason);
        runtime.stopped_strategies.insert(strategy.clone());
    }
    runtime.diagnostics.append(
        runtime.config.status_file.with_extension("management.log"),
        &Json::object()
            .set("type", Json::str("WORKER_DURABLE_FENCE"))
            .set("strategy", Json::str(strategy.as_str().to_string()))
            .set("reason", Json::str(reason))
            .set("recovery_required", Json::Bool(true)),
    );
    write_fault(runtime, runtime.faults.observe("WORKER", "WORKER_DURABLE_SUFFIX", "BLOCKED", reason));
    if let Some(session_id) = runtime.worker_by_strategy.remove(&strategy) {
        if let Some(mut session) = runtime.sessions.remove(&session_id) {
            let _ = session.writer.close_with_reason("WORKER_DURABLE_FENCE");
        }
    }
    if let Some(supervisor) = durable_supervisor_for(runtime, &strategy) {
        if let Ok(mut supervisor) = supervisor.lock() {
            supervisor.fence(reason);
        }
    }
    if capital::ordered(runtime, &strategy) {
        capital::block_ordered_recovery(runtime, &strategy, reason);
    }
    write_status(runtime);
}

/// R9 03: independent normal-STOP finalisation state. Every one of the four states is
/// tracked separately: the STOP fence is already effective before this state exists.
#[derive(Clone)]
struct FinalStopState {
    strategy: StrategyId,
    command_id: String,
    durable_stop_ack: bool,
    supervisor: Arc<Mutex<DurableWorkerSupervisor>>,
    boundary: Json,
    owner_session: u64,
    pid: u32,
    started_at: Instant,
    deadline: Instant,
    worker_final_boundary_acked: bool,
    suffix_flushed: Option<(u64, u64)>,
    process: Option<Json>,
    clean: bool,
    not_clean_reason: Option<String>,
    failed_cleanup_complete: bool,
    boundary_resends: u32,
    next_boundary_at: Instant,
}

impl FinalStopState {
    fn is_finished(&self) -> bool {
        self.clean || self.failed_cleanup_complete
    }
}

fn retire_final_stop_for_replacement(
    final_stops: &mut BTreeMap<StrategyId, FinalStopState>,
    durable_workers: &mut BTreeMap<DurableWorkerKey, Arc<Mutex<DurableWorkerSupervisor>>>,
    strategy: &StrategyId,
    session_id: u64,
) {
    let Some(previous) = final_stops.get(strategy) else { return; };
    if !previous.is_finished() || previous.owner_session == session_id {
        return;
    }
    // The previous installation still owns its sealed proof on disk.
    let previous = final_stops.remove(strategy).expect("previous final STOP exists");
    durable_workers.retain(|_, supervisor| !Arc::ptr_eq(supervisor, &previous.supervisor));
}

fn final_stop_states_json(state: &FinalStopState, final_checkpoint_verified: bool) -> Json {
    Json::object()
        .set("schema", Json::str("myrmeon-final-stop-states/1"))
        .set("strategy", Json::str(state.strategy.as_str().to_string()))
        .set("command_id", Json::str(state.command_id.clone()))
        // 1. The original STOP fence/gate is already closed before any negotiation.
        .set("stop_effective", Json::Bool(true))
        // 2. Durable STOP ACK (fsync+rename+read-back of the scoped revocation record).
        .set("durable_stop_ack", Json::Bool(state.durable_stop_ack))
        // 3. Worker final completion: FINAL_INPUT_BOUNDARY accepted + final checkpoint
        //    really re-read and verified by the Service.
        .set("worker_final_completion", Json::Bool(state.worker_final_boundary_acked && final_checkpoint_verified))
        // 4. Real process exit (PID + exit code), independently of worker_stopped boolean.
        .set("process_exit", Json::Bool(state.process.is_some()))
        .set("process", state.process.clone().unwrap_or(Json::Null))
        .set("input_cursor", state.boundary.get("input_cursor").cloned().unwrap_or(Json::Null))
        .set("accepted_cursor", state.boundary.get("accepted_cursor").cloned().unwrap_or(Json::Null))
        .set("suffix_flushed_cursor", state.suffix_flushed.map(|(flushed, _)| Json::int(flushed.min(i64::MAX as u64) as i64)).unwrap_or(Json::Null))
        .set("suffix_last_cursor", state.suffix_flushed.map(|(_, last)| Json::int(last.min(i64::MAX as u64) as i64)).unwrap_or(Json::Null))
        .set("clean_completion", Json::Bool(state.clean))
        .set("cross_service_restore_allowed", Json::Bool(state.clean))
        .set("not_clean_reason", state.not_clean_reason.clone().map(Json::str).unwrap_or(Json::Null))
        .set("age_ns", Json::int(state.started_at.elapsed().as_nanos().min(i64::MAX as u128) as i64))
        .set("deadline_ns", Json::int(state.deadline.saturating_duration_since(Instant::now()).as_nanos().min(i64::MAX as u128) as i64))
        .set("pid", Json::int(state.pid as i64))
}

fn final_proof_file(root: &Path) -> PathBuf {
    root.join("final-stop-proof.json")
}

/// Seal and durably write the normal-STOP completion proof. The proof is only produced
/// after the final input boundary, the real-file verified final checkpoint, the fully
/// flushed persisted suffix and the real process exit are all independently known.
fn write_final_stop_proof(root: &Path, document: Json) -> Result<Json> {
    let seal = Digest::of_json(&document);
    let sealed = document.set("seal", Json::str(seal.hex()));
    jsonutil::save_durable(&final_proof_file(root), &sealed)?;
    Ok(sealed)
}

fn load_final_stop_proof(root: &Path) -> Result<Option<Json>> {
    let path = final_proof_file(root);
    if !path.try_exists().unwrap_or(false) {
        return Ok(None);
    }
    let sealed = jsonutil::load(&path)?;
    let mut body = sealed
        .as_object()
        .cloned()
        .ok_or_else(|| EconError::InvalidJson("final-stop proof is not an object".into()))?;
    let declared = body
        .remove("seal")
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or_else(|| EconError::InvalidJson("final-stop proof seal missing".into()))?;
    let expected = Digest::of_json(&Json::Object(body));
    if Digest::parse_hex(&declared)? != expected {
        return Err(EconError::InvalidJson("final-stop proof seal mismatch".into()));
    }
    Ok(Some(sealed))
}

fn final_process_json(durable_stop_ack: bool, pid: u32, status: &std::process::ExitStatus) -> Json {
    Json::object()
        .set("pid", Json::int(pid as i64))
        .set("exit_code", status.code().map_or(Json::Null, |code| Json::int(code as i64)))
        .set("success", Json::Bool(status.success()))
        .set("durable_stop_ack", Json::Bool(durable_stop_ack))
        .set("process_exit", Json::Bool(true))
        .set("exited_at_ns", Json::int(jsonutil::now_ns()))
}

/// Begin the explicit normal-STOP negotiation for one managed durable Worker.
///
/// This runs **after** the original in-memory + durable STOP fence has been established,
/// so risk is already closed; it only decides whether a clean completion proof can later
/// be claimed. Any failure/timeout keeps the fence and marks the STOP not clean.
fn begin_final_stop(
    runtime: &mut Runtime,
    strategy: &StrategyId,
    command_id: &str,
    durable_stop_ack: bool,
) -> bool {
    let owner_session = runtime.worker_by_strategy.get(strategy).copied();
    if let Some(previous) = runtime.final_stops.get(strategy) {
        return !previous.is_finished()
            && owner_session.is_none_or(|session| session == previous.owner_session);
    }
    let Some(owner_session) = owner_session else { return false; };
    let Some(supervisor) = durable_supervisor_for_session(runtime, owner_session) else { return false; };
    let (scope, manifest, program, epoch, auth_generation, input_cursor) = {
        let Ok(supervisor) = supervisor.lock() else { return false; };
        let Ok(history) = supervisor.history.lock() else { return false; };
        (
            supervisor.identity.scope.clone(),
            supervisor.identity.manifest.clone(),
            supervisor.identity.program.clone(),
            supervisor.identity.service_epoch,
            supervisor.identity.auth_generation,
            history.cursor,
        )
    };
    let Some(accepted_cursor) = runtime.sessions.get(&owner_session).and_then(|s| s.durable_accepted_cursor) else {
        return false;
    };
    let boundary = protocol::message("FINAL_INPUT_BOUNDARY")
        .set("schema", Json::str("myrmeon-final-input-boundary/1"))
        .set("scope", Json::str(scope))
        .set("strategy", Json::str(strategy.as_str().to_string()))
        .set("manifest_digest", Json::str(manifest))
        .set("program_digest", program.map(Json::str).unwrap_or(Json::Null))
        .set("service_epoch", Json::int(epoch as i64))
        .set("owner_session", Json::int(owner_session as i64))
        .set("auth_generation", Json::int(auth_generation as i64))
        .set("input_cursor", Json::int(input_cursor as i64))
        .set("accepted_cursor", Json::int(accepted_cursor as i64))
        .set("command_id", Json::str(command_id.to_string()));
    if !supervisor
        .lock()
        .map(|mut supervisor| supervisor.begin_final_boundary(boundary.clone(), input_cursor, accepted_cursor))
        .unwrap_or(false)
    {
        return false;
    }
    let pid = capital::worker_pid(runtime, strategy)
        .or_else(|| lifecycle::worker_pid(runtime, strategy.as_str())).unwrap_or(0);
    send_to_id(&runtime.sessions, owner_session, &boundary);
    runtime.final_stops.insert(
        strategy.clone(),
        FinalStopState {
            strategy: strategy.clone(),
            command_id: command_id.to_string(),
            durable_stop_ack,
            supervisor,
            boundary,
            owner_session,
            pid,
            started_at: Instant::now(),
            deadline: Instant::now() + FINAL_STOP_TIMEOUT,
            worker_final_boundary_acked: false,
            suffix_flushed: None,
            process: None,
            clean: false,
            not_clean_reason: None,
            failed_cleanup_complete: false,
            boundary_resends: 0,
            next_boundary_at: Instant::now() + FINAL_BOUNDARY_RESEND_INTERVAL,
        },
    );
    true
}

const FINAL_STOP_TIMEOUT: Duration = Duration::from_secs(10);
const FINAL_BOUNDARY_RESEND_INTERVAL: Duration = Duration::from_millis(250);
const FINAL_BOUNDARY_MAX_RESENDS: u32 = 40;

fn handle_final_boundary_control(runtime: &mut Runtime, session_id: u64, message: &Json) -> bool {
    let Some(supervisor) = durable_supervisor_for_session(runtime, session_id) else { return true; };
    let kind = message.str_field("type").unwrap_or("");
    let strategy_tag = {
        let Ok(supervisor) = supervisor.lock() else { return true; };
        supervisor.identity.strategy.clone()
    };
    let Ok(strategy) = StrategyId::new(strategy_tag) else { return true; };
    let Some(mut state) = runtime.final_stops.get(&strategy).cloned() else { return true; };
    if state.owner_session != session_id || state.is_finished() {
        return true;
    }
    if kind == "FINAL_INPUT_BOUNDARY_ACK" {
        if message.str_field("scope").ok() != Some(state.boundary.get("scope").and_then(Json::as_str).unwrap_or(""))
            || message.int_field("input_cursor").ok() != state.boundary.get("input_cursor").and_then(Json::as_i64)
            || message.int_field("accepted_cursor").ok() != state.boundary.get("accepted_cursor").and_then(Json::as_i64)
        {
            state.not_clean_reason.get_or_insert_with(|| "FINAL_BOUNDARY_ACK_MISMATCH".into());
            runtime.final_stops.insert(strategy, state);
            return true;
        }
        state.worker_final_boundary_acked = true;
        if let Ok(mut supervisor) = state.supervisor.lock() {
            supervisor.note_final_acknowledged();
        }
        runtime.diagnostics.append(
            runtime.config.status_file.with_extension("management.log"),
            &Json::object()
                .set("type", Json::str("FINAL_INPUT_BOUNDARY_ACKED"))
                .set("strategy", Json::str(strategy.as_str().to_string()))
                .set("command_id", Json::str(state.command_id.clone())),
        );
        runtime.final_stops.insert(strategy, state);
    } else if kind == "FINAL_INPUT_BOUNDARY_REJECTED" {
        let reason = message.str_field("reason").unwrap_or("FINAL_INPUT_BOUNDARY_REJECTED").to_string();
        runtime.diagnostics.append(
            runtime.config.status_file.with_extension("management.log"),
            &Json::object()
                .set("type", Json::str("FINAL_INPUT_BOUNDARY_REJECTED"))
                .set("strategy", Json::str(strategy.as_str().to_string()))
                .set("reason", Json::str(reason)),
        );
        // A rejection means the Worker had not yet consumed the boundary inputs. The
        // Service retransmits the same boundary on the maintenance tick; no inputs are
        // added after the fence, so the Worker can only catch up to it.
        runtime.final_stops.insert(strategy, state);
    }
    true
}

/// Bounded maintenance for the durable workers and the normal-STOP finalisation.
fn durable_maintenance(runtime: &mut Runtime) {
    let now = Instant::now();
    let keys: Vec<DurableWorkerKey> = runtime.durable_workers.keys().cloned().collect();
    for key in keys {
        let Some(supervisor) = runtime.durable_workers.get(&key).cloned() else { continue; };
        let (messages, retry, fence, owner) = {
            let Ok(mut supervisor) = supervisor.lock() else { continue; };
            supervisor.sync_suffix_fence();
            let (messages, retry) = supervisor.tick(now);
            let fence = supervisor.take_unreported_fence();
            (messages, retry, fence, supervisor.identity.owner_session)
        };
        for message in messages {
            send_to_id(&runtime.sessions, owner, &message);
        }
        if let Some(job) = retry {
            if runtime.checkpoint_verify_tx.try_send(job).is_err() {
                let reply = supervisor
                    .lock()
                    .ok()
                    .and_then(|mut supervisor| supervisor.fail_pending("CHECKPOINT_VERIFICATION_QUEUE_FULL"));
                if let Some(reply) = reply {
                    send_to_id(&runtime.sessions, owner, &reply);
                }
            }
        }
        if let Some(reason) = fence {
            fence_durable_strategy(runtime, &key.strategy, reason);
        }
    }
    final_stop_tick(runtime);
}

fn final_stop_tick(runtime: &mut Runtime) {
    let now = Instant::now();
    let strategies: Vec<StrategyId> = runtime.final_stops.keys().cloned().collect();
    for strategy in strategies {
        let Some(mut state) = runtime.final_stops.get(&strategy).cloned() else { continue; };
        if state.is_finished() {
            continue;
        }
        let final_verified = state
            .supervisor
            .lock()
            .map(|supervisor| supervisor.final_checkpoint.is_some())
            .unwrap_or(false);
        // 3a. Once the final checkpoint is really verified, make the persisted suffix
        // durable to the exact final boundary cursor.
        if final_verified && state.suffix_flushed.is_none()
            && state.not_clean_reason.is_none() && now < state.deadline
        {
            let flushed = state
                .supervisor
                .lock()
                .ok()
                .and_then(|mut supervisor| supervisor.flush_for_final_boundary().ok());
            match flushed {
                Some(cursors) if state.boundary.uint_field::<u64>("input_cursor")
                    .is_ok_and(|boundary| cursors == (boundary, boundary)) =>
                {
                    state.suffix_flushed = Some(cursors);
                }
                Some(_) => {
                    state.not_clean_reason = Some("FINAL_SUFFIX_BOUNDARY_MISMATCH".into());
                }
                None => {
                    state
                        .not_clean_reason
                        .get_or_insert_with(|| "FINAL_SUFFIX_FLUSH_FAILED".into());
                }
            }
        }
        // 4. Independently observe the real Worker process exit.
        if state.process.is_none() {
            match capital::try_wait_final_worker(runtime, &strategy, state.pid)
                .or_else(|| lifecycle::try_wait_final_worker(runtime, strategy.as_str(), state.pid)) {
                Some(Ok(Some(status))) => {
                    state.process = Some(final_process_json(state.durable_stop_ack, state.pid, &status));
                }
                Some(Err(error)) => {
                    state
                        .not_clean_reason
                        .get_or_insert_with(|| format!("WORKER_WAIT_FAILED: {error}"));
                }
                _ => {}
            }
        }
        let clean_exit = state
            .process
            .as_ref()
            .and_then(|process| process.get("success"))
            .and_then(Json::as_bool)
            == Some(true);
        // An exited Worker that cannot complete the verified final protocol is an abnormal
        // stop: record it explicitly and keep the fence; never claim clean completion.
        if state.process.is_some() && !clean_exit && state.not_clean_reason.is_none() {
            state.not_clean_reason = Some("WORKER_EXITED_BEFORE_FINAL_COMPLETION".into());
        }
        // A clean completion requires: STOP fence + durable STOP ACK + final boundary ACK
        // + real-file verified final checkpoint + fully flushed suffix + successful real
        // process exit. Anything short keeps the fence and is not clean.
        if state.durable_stop_ack
            && !runtime.historical_read_pending
            && !lifecycle::pause::waiting_for_journal(runtime, &strategy)
            && state.worker_final_boundary_acked
            && final_verified
            && state.suffix_flushed.is_some()
            && clean_exit
            && state.not_clean_reason.is_none()
            && Instant::now() < state.deadline
        {
            let process = state.process.clone().expect("process exit checked");
            let proof = state
                .supervisor
                .lock()
                .ok()
                .and_then(|supervisor| supervisor.final_proof_document(&process));
            match proof {
                Some(document) => {
                    let states = final_stop_states_json(&state, true)
                        .set("clean_completion", Json::Bool(true))
                        .set("cross_service_restore_allowed", Json::Bool(true));
                    let root = state
                        .supervisor
                        .lock()
                        .ok()
                        .map(|supervisor| supervisor.trusted_root.clone());
                    let written = root
                        .ok_or_else(|| EconError::InvalidInput("durable root unavailable".into()))
                        .and_then(|root| {
                            let document = document.set("states", states.clone());
                            let pause = lifecycle::pause::finish(runtime, &strategy, &document, &states)?;
                            let capture = lifecycle::event_window::arm(runtime, pause.as_ref(), &root, &document)?;
                            let sealed = write_final_stop_proof(&root, document)?;
                            if let Some(manager) = runtime.lifecycle.as_mut() {
                                manager.record_clean_stop(strategy.as_str(), &sealed, &states, pause)?;
                                lifecycle::event_window::install(manager, capture);
                            }
                            Ok(())
                        });
                    match written {
                        Ok(()) => {
                            state.clean = true;
                            runtime.diagnostics.append(
                                runtime.config.status_file.with_extension("management.log"),
                                &Json::object()
                                    .set("type", Json::str("FINAL_CHECKPOINT_COMMITTED"))
                                    .set("strategy", Json::str(strategy.as_str().to_string()))
                                    .set("command_id", Json::str(state.command_id.clone()))
                                    .set("clean_completion", Json::Bool(true))
                                    .set("cross_service_restore_allowed", Json::Bool(true))
                                    .set("states", states),
                            );
                            lifecycle::stopped(runtime, strategy.as_str());
                            capital::stopped(runtime, &strategy);
                            if let Some(mut session) = runtime.sessions.remove(&state.owner_session) {
                                let _ = session.writer.close_with_reason("STRATEGY_STOP_CLEAN");
                            }
                        }
                        Err(error) => {
                            state
                                .not_clean_reason
                                .get_or_insert_with(|| format!("FINAL_PROOF_PERSIST_FAILED: {error}"));
                        }
                    }
                }
                None => {
                    state
                        .not_clean_reason
                        .get_or_insert_with(|| "FINAL_PROOF_FACTS_INCOMPLETE".into());
                }
            }
        }
        // Bounded retransmission of the same final boundary while the Worker catches up.
        if !state.worker_final_boundary_acked
            && state.boundary_resends < FINAL_BOUNDARY_MAX_RESENDS
            && state.not_clean_reason.is_none()
            && now < state.deadline
            && now >= state.next_boundary_at
            && runtime.sessions.contains_key(&state.owner_session)
        {
            send_to_id(&runtime.sessions, state.owner_session, &state.boundary);
            state.boundary_resends += 1;
            state.next_boundary_at = now + FINAL_BOUNDARY_RESEND_INTERVAL;
        }
        // Keep observing the owner until exit or deadline after a terminal failure.
        if !state.clean
            && (now >= state.deadline || (state.process.is_some() && state.not_clean_reason.is_some()))
        {
            let reason = state
                .not_clean_reason
                .get_or_insert_with(|| "FINAL_STOP_TIMEOUT".into())
                .clone();
            let states = final_stop_states_json(&state, final_verified);
            runtime.diagnostics.append(
                runtime.config.status_file.with_extension("management.log"),
                &Json::object()
                    .set("type", Json::str("FINAL_STOP_NOT_CLEAN"))
                    .set("strategy", Json::str(strategy.as_str().to_string()))
                    .set("command_id", Json::str(state.command_id.clone()))
                    .set("reason", Json::str(&reason))
                    .set("clean_completion", Json::Bool(false))
                    .set("states", states.clone()),
            );
            let fault_reason = if reason == "WORKER_EXITED_BEFORE_FINAL_COMPLETION" {
                "WORKER_EXITED_BEFORE_FINAL_COMPLETION"
            } else {
                "FINAL_STOP_NOT_CLEAN"
            };
            write_fault(runtime, runtime.faults.observe("WORKER", "MANAGED_PAPER_WORKER", "BLOCKED", fault_reason)
                .set("evidence", states));
            lifecycle::stopped(runtime, strategy.as_str());
            capital::stopped(runtime, &strategy);
            if let Some(mut session) = runtime.sessions.remove(&state.owner_session) {
                let _ = session.writer.close_with_reason("STRATEGY_STOP_NOT_CLEAN");
            }
            state.failed_cleanup_complete = true;
        }
        runtime.final_stops.insert(strategy, state);
    }
}

fn accepts_capital_session(
    runtime: &Runtime,
    role: PeerRole,
    cap: &crate::credentials::capital_access::Capability,
) -> bool {
    role == PeerRole::Control
        && runtime.capital_owner.is_some()
        && crate::credentials::capital_access::require_delegable_source(&runtime.config).is_ok()
        && runtime.core().capital().confirmed_grant().is_some_and(|grant| cap.covers(grant))
}

fn handle_session_message(runtime: &mut Runtime, session_id: u64, message: &Json) -> bool {
    let session = match runtime.sessions.get(&session_id) {
        Some(session) => session,
        None => return false,
    };
    let kind = message.str_field("type").unwrap_or("");
    if session.capital_capability.is_some() && kind != "CAPITAL_CONTROL" {
        return send_to_id(&runtime.sessions, session_id,
            &protocol::error_message("CAPITAL_SESSION_ROLE_RESTRICTED", "capital capability permits only capital control messages"));
    }
    let role = session.role;
    if runtime.shutdown.active() && matches!(role, PeerRole::Reader) {
        // Stop market-triggered work. Worker proposals still receive a
        // rejection, and final checkpoint and boundary receipts stay live.
        return true;
    }
    match (role, kind) {
        (PeerRole::Control, "SHUTDOWN_DRAIN" | "SHUTDOWN_COMMIT") => {
            let result = shutdown::request(runtime, message);
            send_to_id(&runtime.sessions, session_id, &result)
        }
        (PeerRole::Control, "CAPITAL_CONTROL") => capital::dispatch(runtime, session_id, message),
        (PeerRole::Control, "STRATEGY_CONTROL") => lifecycle::dispatch(runtime,session_id,message),
        (PeerRole::Worker, "MANAGED_WORKER_READY") => {
            if runtime.sessions.get(&session_id).and_then(|session| session.strategy.as_ref())
                .is_some_and(|strategy| capital::managed(runtime, strategy)) {
                capital::ready(runtime, session_id, message)
            } else {
                lifecycle::ready(runtime, session_id, message)
            }
        }
        (PeerRole::Worker, "MANAGED_WORKER_CAUGHT_UP") => {
            if session.strategy.as_ref().is_some_and(|strategy| capital::ordered(runtime, strategy)) {
                capital::caught_up(runtime, session_id, message)
            } else {
                lifecycle::caught_up(runtime, session_id, message)
            }
        }
        (PeerRole::Control, protocol::CONTROL_COMMAND) => {
            handle_control(runtime, session_id, message)
        }
        #[cfg(feature = "interval")]
        (PeerRole::Worker, crate::interval_paper::INSTALL) => {
            handle_worker_install(runtime, session_id, message)
        }
        (PeerRole::Worker, protocol::WORKER_INSTALL) => {
            handle_worker_install(runtime, session_id, message)
        }
        (PeerRole::Worker, "WORKER_RECOVERY_READY") => {
            let generation = runtime.core().auth_generation();
            let capital_worker = runtime.sessions.get(&session_id).and_then(|session| session.strategy.as_ref())
                .is_some_and(|strategy| capital::managed(runtime, strategy)
                    && runtime.worker_by_strategy.get(strategy) == Some(&session_id));
            let sibling = !capital_worker && runtime.sessions.get(&session_id).and_then(|s| s.strategy.as_ref())
                .is_some_and(|id| runtime.worker_by_strategy.get(id) == Some(&session_id)
                    && pending_static_restart(runtime, id));
            let strategy = runtime.sessions.get_mut(&session_id).and_then(|session| {
                let expected = if capital_worker { session.installed_auth_generation }
                    else if sibling { static_restart_witness(session.installed_auth_generation, generation, true) }
                    else { Some(generation) };
                // Inspection readiness is tracked by the managed STOP proof.
                // A generic recovery frame must never qualify it for a send grant.
                let ready = !session.clean_restore_only && session.manifest_digest.is_some_and(|manifest|
                    message.get("manifest_digest").and_then(Json::as_str) == Some(manifest.hex().as_str()))
                    && message.uint_field::<u64>("auth_generation").ok().is_some_and(|v| Some(v) == expected)
                    && matches!(message.get("outcome").and_then(Json::as_str), Some("EQUIVALENT_RESTORE" | "APPROVED_REINITIALIZATION"));
                // A delayed READY preserves the original installed generation.
                // Only this sibling's own subsequent approval can promote it.
                session.ready_generation = if sibling { expected.filter(|_| ready) } else { ready.then_some(generation) };
                if ready { session.strategy.clone() } else { None }
            });
            if let Some(strategy) = strategy {
                capital::recovery_worker_ready(runtime, &strategy);
                #[cfg(feature="interval")]
                controlled_series::ready(runtime,&strategy,session_id);
            }
            true
        }
        (PeerRole::Worker, "WORKER_CHECKPOINT_COMMITTED") => handle_checkpoint_watermark(runtime, session_id, message),
        (PeerRole::Worker, "FINAL_INPUT_BOUNDARY_ACK") => {
            handle_final_boundary_control(runtime, session_id, message)
        }
        (PeerRole::Worker, "FINAL_INPUT_BOUNDARY_REJECTED") => {
            handle_final_boundary_control(runtime, session_id, message)
        }
        (PeerRole::Worker, protocol::DECISION_PROPOSAL) => {
            handle_proposal(runtime, session_id, message)
        }
        (PeerRole::Reader, protocol::READER_CAPABILITY) => {
            handle_reader_capability(runtime, session_id, message)
        }
        (PeerRole::Reader, protocol::MARKET_CUT) => handle_market_cut(runtime, session_id, message),
        (PeerRole::Reader, protocol::MARKET_EVENT) => {
            handle_market_event(runtime, session_id, message)
        }
        (_, protocol::ERROR) => true,
        _ => {
            send_to_id(
                &runtime.sessions,
                session_id,
                &protocol::error_message("UNEXPECTED", "message not allowed for this role"),
            );
            true
        }
    }
}

/// Authenticate the FIRST Journal connection. The initial connection is part of startup (a
/// misconfigured/unreachable Journal keeps the Service fail-closed at start); every later
/// reconnection happens inside the independent transport thread and is reported as
/// `JournalWelcome` / `JournalSessionLost` events.
fn connect_journal(config: &ServiceConfig, boot: &str) -> Result<(TcpStream, Json)> {
    let mut stream = TcpStream::connect(&config.journal_addr)
        .map_err(|e| EconError::InvalidInput(format!("cannot connect journal: {e}")))?;
    set_timeouts(&stream, 10_000, 10_000)
        .map_err(|e| EconError::InvalidInput(format!("journal socket: {e}")))?;
    let welcome = myrmeon_platform::ipc::handshake_client(
        &mut stream,
        PeerRole::Journal,
        &config.journal_token,
        boot,
        "trading-service",
    )
    .map_err(|e| EconError::InvalidInput(format!("journal handshake: {e}")))?;
    if welcome.str_field("type").unwrap_or("") != protocol::WELCOME {
        return Err(EconError::InvalidInput(
            "journal handshake did not return WELCOME".into(),
        ));
    }
    Ok((stream, welcome))
}

// A stream claim alone does not exclude a second stream issuing the same
// PAPER client IDs. Require a peer that can also verify namespace ownership.
fn claim_paper_stream(config: &ServiceConfig, stream: &mut TcpStream, welcome: &Json) -> Result<bool> {
    if !client_session::native::enabled(config)
        && (config.mode != Mode::Paper || config.binance.is_some() || config.polymarket.is_some()) {
        return Ok(false);
    }
    let id = recovery::RecoveryConfig::stream_id_for_risk_domain(&config.risk_domain);
    paper_namespace::claim_stream(stream, welcome, &id)?;
    Ok(true)
}

fn journal_reply(reply: Json) -> Event {
    if reply.str_field("type") == Ok(protocol::JOURNAL_ACK) {
        return Event::JournalAckFrame(reply);
    }
    Event::JournalError(match reply.str_field("code") {
        Ok("CONFLICT") => "CONFLICT",
        Ok("EPOCH_MISMATCH") => "EPOCH_MISMATCH",
        Ok("STALE_EPOCH_STATE") => "STALE_EPOCH_STATE",
        Ok("BAD_APPEND") => "BAD_APPEND",
        Ok("PG_UNAVAILABLE") => "PG_UNAVAILABLE",
        _ => "UNEXPECTED_REPLY",
    })
}

/// Independent Journal transport thread: owns the socket and the reconnect loop and performs
/// NO validation and NO accounting. It writes the already-built authoritative append frame it
/// is given, retires the connection on the first non-ACK reply, and reports
/// `JournalWelcome` / `JournalAckFrame` / `JournalSessionLost` / `JournalError` through the
/// Service's urgent ingress. All P/R/D validation and raw-copy release stays in the Runtime's single trusted
/// `handle_journal_ack_frame` path.
fn spawn_journal_transport(
    config: ServiceConfig,
    boot: String,
    mut stream: TcpStream,
    paper_owner: Option<paper_namespace::Owner>,
    epoch: u64,
    urgent: UrgentIngress,
) -> mpsc::SyncSender<JournalWire> {
    let (sender, receiver) = mpsc::sync_channel::<JournalWire>(4);
    thread::spawn(move || {
        loop {
            let command = match receiver.recv_timeout(Duration::from_secs(20)) {
                Ok(command) => command,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if write_frame(&mut stream, &protocol::message(protocol::JOURNAL_PING)).is_ok()
                        && read_frame(&mut stream).is_ok_and(|reply| reply.str_field("type") == Ok(protocol::JOURNAL_PONG))
                    {
                        continue;
                    }
                    JournalWire::Reconnect
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            let mut lost = matches!(command, JournalWire::Reconnect);
            if let JournalWire::Append(frame) = command {
                if write_frame(&mut stream, &frame).is_err() {
                    lost = true;
                } else {
                    // After CONFLICT the Journal also reports its own current D. That
                    // terminal digest can match despite a different interior event.
                    // Never consume the trailing ACK as proof for the refused batch.
                    match read_frame(&mut stream) {
                        Ok(reply) => {
                            #[cfg(all(test, feature = "paper-fee-fixtures"))]
                            paper_recovery_cuts::hold_zero_ack(&frame, &reply);
                            let event = journal_reply(reply);
                            lost = matches!(event, Event::JournalError(_));
                            let _ = urgent.send(event);
                        }
                        Err(_) => lost = true,
                    }
                }
            }
            if !lost {
                continue;
            }
            let _ = stream.shutdown(std::net::Shutdown::Both);
            let _ = urgent.send(Event::JournalSessionLost);
            loop {
                if let Ok((mut candidate, welcome)) = connect_journal(&config, &boot) {
                    if paper_owner.as_ref().is_none_or(|owner| {
                        claim_paper_stream(&config, &mut candidate, &welcome) == Ok(true)
                            && config.read_epoch() == Ok(epoch)
                            && owner.claim(&mut candidate, &welcome, true).is_ok()
                    }) {
                        stream = candidate;
                        let _ = urgent.send(Event::JournalWelcome(welcome));
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(200));
            }
        }
    });
    sender
}

/// Build the recovery configuration from the service config's `recovery` block.
///
/// The block carries the Journal's PostgreSQL read path, the independent venue tape and
/// optional replay bounds. The stable stream identity, timeline and boot namespace always
/// come from the service config so a recovery can never silently target another domain.
pub fn build_recovery_config(config: &ServiceConfig) -> Result<recovery::RecoveryConfig> {
    let block = config.recovery.as_ref().ok_or_else(|| {
        EconError::InvalidInput("service config has no recovery block; restart stays fail-closed".into())
    })?;
    let pg_block = block
        .get("pg")
        .ok_or_else(|| EconError::InvalidInput("recovery.pg is required".into()))?;
    let port = jsonutil::int(pg_block, "port")?;
    if !(1..=65535).contains(&port) {
        return Err(EconError::InvalidInput(format!(
            "recovery pg port out of range: {port}"
        )));
    }
    Ok(recovery::RecoveryConfig {
        pg: myrmeon_platform::pg::PgConfig {
            host: jsonutil::string(pg_block, "host")?,
            port: port as u16,
            user: jsonutil::string(pg_block, "user")?,
            password: jsonutil::opt_string(pg_block, "password")?.unwrap_or_default(),
            database: jsonutil::string(pg_block, "database")?,
            application_name: "myrmeon-c-recovery".into(),
            connect_timeout_ms: jsonutil::opt_int(block, "connect_timeout_ms")?
                .unwrap_or(5_000)
                .max(1) as u64,
        },
        stream_id: recovery::RecoveryConfig::stream_id_for_risk_domain(&config.risk_domain),
        replay_through_epoch: None,
        venue_tape: jsonutil::opt_string(block, "venue_tape")?.map(PathBuf::from),
        timeline: config.timeline.clone(),
        boot_file: config.boot_file.clone(),
        max_events: jsonutil::opt_int(block, "max_events")?
            .unwrap_or(recovery::DEFAULT_MAX_REPLAY_EVENTS as i64)
            .max(1) as usize,
    })
}

// -----------------------------------------------------------------------------------
// I05: trusted multi-risk-domain installation and authenticated routing
// -----------------------------------------------------------------------------------
//
// The Service no longer addresses "the" Economic Core directly. The real execution lanes
// live in one `MultiDomain` owner (one independent core/ledger/sequence/Journal stream per
// real risk domain). The live `ServiceConfig` schema is still single-lane (one
// venue/account/product/instrument execution lane per service process); the installation
// and routing helpers below are the real service path and accept a batch, so the
// N-domain model is exercised by [`i05_merge_tests`] instead of a second config/process
// per domain. Adding a multi-lane `domains` array to `ServiceConfig` would additionally
// require per-lane JournalOutbox streams, per-lane recovery and per-lane Gateway writers;
// that is deliberately not invented here (no half-wired streams).

/// Build the trusted economic configuration for the configured execution lane.
pub fn core_config_from_service(config: &ServiceConfig) -> Result<EconomicCoreConfig> {
    let mut descriptor = myrmeon_core::core::descriptor_for(
        &config.domain_id,
        &config.risk_domain,
        config.mode,
        &config.venue_name,
        &config.account,
        &config.instrument,
        config.product,
        &[config.base.as_str(), config.quote.as_str()],
    )?;
    for (base,_) in config.spot_instruments.values() {
        let asset = AssetId::new(base)?;
        if !descriptor.settlement_assets.contains(&asset) {descriptor.settlement_assets.push(asset);}
    }
    descriptor.spot_fees = config.spot_fees.clone();
    if let myrmeon_core::event::SpotFeePolicy::Third { asset, .. } = &config.spot_fees {
        descriptor.settlement_assets.push(asset.clone());
    }
    Ok(EconomicCoreConfig {
        descriptor,
        base: AssetId::new(config.base.clone())?,
        quote: AssetId::new(config.quote.clone())?,
        fee_bps: config.fee_bps,
        limits: config.limits.clone(),
        capital: config.capital.clone(),
        client_namespace: config.client_namespace.clone(),
        logical_run: LogicalRunId::new(config.logical_run.clone())?,
        next_client_ordinal: 1,
        order_deadline_ns: config.order_deadline_ns,
        risk_contract_version: config.risk_contract_version.clone(),
    })
}

pub(crate) fn configured_core(config: &ServiceConfig, timeline: &TimelineId) -> Result<EconomicCore> {
    let core_config = core_config_from_service(config)?;
    let mut core = EconomicCore::new(core_config, timeline.clone())?;
    if config.product == Product::Perpetual {core.set_perp_margin_params(config.perp_margin)?;}
    if config.perp_hedge_mode { core.set_perp_hedge_mode()?; }
    core.install_perp_execution_policies(config.perp_execution_policies.clone())?;
    #[cfg(feature = "interval")]
    if let Some(spec) = config.interval_paper.as_ref().filter(|s| matches!(s.str_field("schema"),Ok("interval-controlled/3"|"interval-live/3"))) {
        crate::interval_paper::Pin::compile(spec, &config.logical_run)?.install_controlled_series(&mut core,config)?;
        core.set_auth_generation(1);
        return Ok(core);
    }
    if config.product == Product::Perpetual && (!config.spot_instruments.is_empty()
        || config.fixed_usdm_books && config.personal_books()) {
        if !config.personal_books() || config.binance.is_none() ||
            !config.execution_risk.as_ref().is_some_and(|r| r.bool_field("account_watch")==Ok(true)) {
            return Err(EconError::Unsupported("perpetual books require a monitored owner"));
        }
        let mut bindings=vec![(InstrumentId::new(&config.instrument)?,AssetId::new(&config.base)?,
            StrategyId::new(config.original_book_owner()?)?)];
        for (symbol,(base,owners)) in &config.spot_instruments {
            if owners.len()!=1 { return Err(EconError::Unsupported("one owner required per perpetual instrument")); }
            bindings.push((InstrumentId::new(symbol)?,AssetId::new(base)?,StrategyId::new(owners.first().unwrap())?));
        }
        core.bind_perp_books(bindings)?;
    } else {
        for (symbol,(base,_)) in &config.spot_instruments { core.install_spot_instrument(InstrumentId::new(symbol)?, AssetId::new(base)?)?; }
    }
    core.set_auth_generation(1);
    Ok(core)
}

pub(crate) fn install_opening_state(config: &ServiceConfig, core: &mut EconomicCore) -> Result<()> {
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
    Ok(())
}

/// Trusted installation metadata for one configured execution lane.
///
/// The opening balances/allocations/inventory are installed on the recovered/prepared Core
/// before the lane is installed (they are management-path state and are not journaled, and
/// recovery replays on top of the identical opening state). The trusted install config
/// therefore carries the real-account route (from [`core_config_from_service`]), the
/// trusted strategy authorizations derived from the Service configuration (the same
/// `allocations`/`inventory` that `handle_worker_install` already treats as the installed
/// strategy set) and no opening state. After the real-account route has been validated by
/// the atomic install, [`MultiDomain::replace_core`] substitutes the prepared/recovered
/// Core into the lane and re-verifies the route.
pub fn trusted_domain_config(config: &ServiceConfig) -> Result<TrustedDomainConfig> {
    let mut trusted = TrustedDomainConfig::new(core_config_from_service(config)?);
    let mut strategies: BTreeSet<String> = BTreeSet::new();
    for (strategy, _, _) in &config.allocations {
        strategies.insert(strategy.clone());
    }
    for (strategy, _, _, _) in &config.inventory {
        strategies.insert(strategy.clone());
    }
    for tag in strategies {
        let mut auth = StrategyDomainAuthorization::full(StrategyId::new(&tag)?);
        // Opening ownership preserves routing and reconciliation, never
        // Worker permission. Direct tickets carry their own one-use proof.
        auth.can_trade = !config.has_manual_book() && !config.archive_only();
        auth.instruments.insert(InstrumentId::new(&config.instrument)?);
        for (symbol,(_,members)) in &config.spot_instruments {
            if members.contains(&tag) { auth.instruments.insert(InstrumentId::new(symbol)?); }
        }
        trusted = trusted.with_authorization(auth);
    }
    Ok(trusted)
}

const SHARED_MARGIN_READ_ONLY: &str = "PERP_MARGIN_MULTIPLE_OWNERS_READ_ONLY";

fn validate_margin_account(product: Product, domain: &Json) -> Result<()> {
    if product == Product::Perpetual && domain.get("margin_account").is_some()
        && domain.str_field("margin_account")? != domain.str_field("account")? {
        return Err(EconError::Unsupported("perpetual account must identify its canonical real margin account"));
    }
    Ok(())
}

fn trusted_lane_for_boot(config: &ServiceConfig, has_durable_history: bool) -> Result<(TrustedDomainConfig,bool)> {
    let mut lane = trusted_domain_config(config)?;
    let shared_margin = config.product == Product::Perpetual && lane.authorizations.len() > 1;
    if shared_margin {
        if !has_durable_history {
            return Err(EconError::Unsupported("one authorized strategy per real perpetual margin account"));
        }
        lane.authorizations.clear();
    }
    Ok((lane, shared_margin))
}

/// Install a trusted batch of real execution lanes atomically.
///
/// All lanes are validated first (unique real venue/account/product route, mode
/// consistency, authorizations); a duplicate real-account route or any invalid entry leaves
/// the `MultiDomain` exactly unchanged. This is the only service installation path.
pub fn install_trusted_lanes(
    domains: &mut MultiDomain,
    trusted: Vec<TrustedDomainConfig>,
) -> Result<Vec<RiskDomainId>> {
    if trusted.is_empty() {
        return Err(EconError::InvalidInput(
            "service has no configured execution domain".into(),
        ));
    }
    domains.install_trusted_domains(trusted, Vec::new())
}

/// Trusted authenticated session context for one accepted transport session.
///
/// The strategy tag is the one bound to the accepted, token-authenticated transport session;
/// the real account and the authorization generation come from trusted configuration / the
/// lane Core, never from the proposal. [`MultiDomain::route_authenticated`] then needs the
/// proposal's own venue/product/instrument scope to match a trusted per-domain authorization.
pub fn authenticated_session(
    config: &ServiceConfig,
    session_id: u64,
    strategy: &StrategyId,
    auth_generation: u64,
) -> Result<AuthenticatedSession> {
    AuthenticatedSession::new(
        strategy.clone(),
        format!("transport-session:{session_id}"),
        AccountId::new(config.account.clone())?,
        auth_generation,
    )
}

/// Lane/coordination status block for the status file (observability only).
fn lane_status_json(runtime: &Runtime) -> Json {
    let mut lanes = BTreeMap::new();
    for (domain, progress) in runtime.domains.lane_progress() {
        lanes.insert(domain.as_str().to_string(), progress.to_json());
    }
    let mut admission_rejects = BTreeMap::new();
    for (reason, count) in &runtime.admission_rejects {
        admission_rejects.insert(reason.clone(), Json::int(*count as i64));
    }
    let report = runtime.domains.coordination_report();
    let mut groups = BTreeMap::new();
    let mut pending = 0;
    for group in &runtime.groups {
        let record = match group.shared.try_lock() {
            Ok(state) => {
                if !state.pending.is_empty() {pending+=1;}
                Json::object().set("occupied",Json::int(state.owner.occupied_groups() as i64))
                    .set("checks",Json::int(state.owner.checks() as i64)).set("conflicts",Json::int(state.owner.conflicts() as i64))
                    .set("pending_domains",Json::array(state.pending.iter().map(|d|Json::str(d.as_str())).collect()))
            }
            Err(_) => Json::str("BUSY"),
        };
        groups.insert(group.rules[0].rule.group.as_str().to_owned(),record);
    }
    Json::object()
        .set("schema", Json::str("myrmeon-service-domains/1"))
        .set("parent_groups",Json::int(runtime.groups.len() as i64))
        .set("parent_group_state",Json::Object(groups))
        .set("parent_groups_awaiting_reconciliation",Json::int(pending))
        .set(
            "configured_domains",
            Json::int(runtime.domains.domains().count() as i64),
        )
        .set("lane_progress", Json::Object(lanes))
        .set("admission_rejects", Json::Object(admission_rejects))
        .set("decision_refusals", runtime.decision_refusals.json())
        .set(
            "authenticated_routed_decisions",
            Json::int(
                runtime
                    .domains
                    .metrics()
                    .authenticated_routed_decisions as i64,
            ),
        )
        .set(
            "zero_coordination_decisions",
            Json::int(runtime.domains.metrics().zero_coordination_decisions as i64),
        )
        .set(
            "cross_domain_turns",
            Json::int(runtime.domains.metrics().cross_domain_turns as i64),
        )
        .set(
            "coordination",
            Json::object()
                .set("configured", Json::Bool(report.configured || !runtime.groups.is_empty()))
                .set("rules", Json::int(report.rules as i64))
                .set("checks", Json::int(report.checks as i64))
                .set("turns", Json::int(report.turns as i64))
                .set("conflicts", Json::int(report.conflicts as i64))
                .set("wait_ns_max", Json::int(report.wait_ns_max as i64))
                .set("turn_ns_max", Json::int(report.turn_ns_max as i64))
                .set("engineering_retries", Json::int(report.engineering_retries as i64)),
        )
}

// -----------------------------------------------------------------------------------
// Service entry point
// -----------------------------------------------------------------------------------

/// Run the Trading Service until the process is terminated.
pub fn run(config_path: &Path) -> Result<()> {
    use crate::product_env::{setting, TRACE_RUN_ID};
    let trace_dir = setting(TRACE_ENV)?;
    let trace_run_id = setting(TRACE_RUN_ID)?;
    let document = jsonutil::load(config_path)?;
    let Some(entries) = document.get("execution_domains") else { return run_lane(ServiceConfig::load(config_path)?, Vec::new(), trace_dir, trace_run_id); };
    let entries = entries.as_array().ok_or_else(|| EconError::InvalidInput("execution_domains array required".into()))?;
    if entries.is_empty() { return Err(EconError::InvalidInput("no execution domains".into())); }
    let mut lanes = Vec::new();
    let mut ids = BTreeSet::new();
    let mut routes = BTreeSet::new();
    let mut binds = BTreeSet::new();
    let mut artifacts = BTreeSet::new();
    let mut restarting = BTreeSet::new();
    let parent = config_path.parent().unwrap_or(Path::new("."));
    for entry in entries {
        let path = parent.join(entry.as_str().ok_or_else(||EconError::InvalidInput("execution domain config path required".into()))?);
        let lane = ServiceConfig::load(&path)?;
        let id = RiskDomainId::new(&lane.risk_domain)?;
        if !ids.insert(id.clone()) || !routes.insert((lane.venue_name.clone(),lane.account.clone(),lane.product.as_str())) ||
            !binds.insert(lane.bind.clone()) || lanes.first().is_some_and(|l:&ServiceConfig| l.mode!=lane.mode || l.logical_run!=lane.logical_run) {
            return Err(EconError::InvalidInput("duplicate or inconsistent domain configuration".into()));
        }
        for path in [&lane.ready_file,&lane.status_file,&lane.stop_file,&lane.status_file.with_extension("epoch")] {
            if !artifacts.insert(std::path::absolute(path).map_err(|e|EconError::InvalidInput(e.to_string()))?) {
                return Err(EconError::InvalidInput("overlapping lane control files".into()));
            }
        }
        if lane.status_file.with_extension("epoch").try_exists().unwrap_or(true) {restarting.insert(id);}
        lanes.push(lane);
    }
    let mut grouped = BTreeMap::new();
    if let Some(rows) = document.get("parent_rules") {
        for row in rows.as_array().ok_or_else(||EconError::InvalidInput("parent_rules array required".into()))? {
            let rule = CrossDomainRule::from_json(row)?;
            if !rule.domains.is_subset(&ids) { return Err(EconError::InvalidInput("Parent rule references unknown domain".into())); }
            grouped.entry(rule.rule.group.clone()).or_insert_with(Vec::new).push(rule);
        }
    }
    let mut groups = Vec::new();
    for (_,rules) in grouped {
        let mut owner = SharedBehaviorOwner::new(); owner.install_rules(rules.clone())?;
        let pending = rules.iter().flat_map(|rule| rule.domains.intersection(&restarting).cloned()).collect();
        groups.push(LiveGroup{rules,shared:Arc::new(Mutex::new(GroupState{owner,pending}))});
    }
    let mut handles = Vec::new();
    for lane in lanes {
        let local:Vec<_> = groups.iter().filter(|group|group.rules.iter().any(|r|r.domains.iter().any(|d|d.as_str()==lane.risk_domain))).cloned().collect();
        let trace_dir = trace_dir.clone();
        let trace_run_id = trace_run_id.clone();
        handles.push(thread::Builder::new().name(format!("service-{}",lane.risk_domain)).spawn(move || {
            let result = run_lane(lane, local, trace_dir, trace_run_id); if let Err(err)=&result {eprintln!("economic lane stopped: {err}");} result
        }).map_err(|e|EconError::InvalidInput(e.to_string()))?);
    }
    for handle in handles {handle.join().map_err(|_|EconError::InvalidInput("economic lane panicked".into()))??;}
    Ok(())
}

/// Only an unchanged Parent contract may be reconstructed from historical receipts.
fn parent_policy(groups: &[LiveGroup]) -> Json {
    Json::Object(groups.iter().map(|group| {
        let identity=Json::array(group.rules.iter().map(CrossDomainRule::to_json).collect());
        (group.rules[0].rule.group.as_str().to_owned(), Json::str(Digest::of_json(&identity).hex()))
    }).collect())
}

fn restore_group_claims(domain: &RiskDomainId, core: &EconomicCore, groups: &[LiveGroup], policy: &Json, previous: &Json)
    {
    for group in groups {
        let key=group.rules[0].rule.group.as_str();
        if previous.get(key)!=policy.get(key) {continue;}
        let Ok(mut state)=group.shared.lock() else {continue};
        // Partial proofs can only retain a pending member. No other domain can enter
        // this group until every recovered member has supplied its projection.
        let result=(|| -> Result<()> {
            let mut projected=BTreeSet::new();
            for receipt in core.accepted_receipts() {
                for approved in &receipt.order_refs {
                    let order=core.order(&approved.logical_order_id).ok_or(EconError::NotFound{what:"restored shared order"})?;
                    let in_flight=core.order_obligation_open(order);
                    let intent=myrmeon_core::coordination::BehaviorIntent {
                        strategy:order.strategy.clone(),scope:ScopeId::new(format!("{}-{}",order.venue.as_str(),order.instrument.as_str()))?,
                        order:Some(order.id),asset:core.instrument_base(&order.instrument).ok_or(EconError::NotFound{what:"restored instrument"})?.clone(),
                        side:order.side,opportunity:order.opportunity_occurrence.clone(),
                    };
                    if intent.opportunity.is_none() && group.rules.iter().any(|r|r.rule.kind==myrmeon_core::coordination::RuleKind::OpportunityExclusive
                            && r.domains.contains(domain) && r.rule.members.contains(&order.strategy)) {
                        return Err(EconError::Conflict{what:"historical opportunity occurrence unproven"});
                    }
                    if group.rules.iter().any(|rule| SharedBehaviorOwner::rule_applies(rule,domain,&intent)) {
                        state.owner.restore_nonposition_claim(domain,&intent,in_flight)?;
                        if projected.insert((intent.strategy.clone(),intent.scope.clone(),intent.asset.clone())) {
                            if let Some(claims)=core.order_position_claims(order.id) {state.owner.observe_positions(domain,&claims);}
                        }
                    }
                }
            }
            Ok(())
        })();
        if result.is_ok() {state.pending.remove(domain);}
    }
}

// A missing lease is unrestricted at the writer. Recreate a closed lease on
// recovery so even a clock rollback cannot turn the original pin into a grant.
fn bind_static_leases(config: &ServiceConfig, gateway: &gateway::GatewayWriter, restart: bool) {
    if let Some(digest) = config.live_config_digest {
        for (strategy, &expiry) in &config.live_strategy_expiries {
            gateway.bind_strategy_lease(strategy, digest, if restart { 0 } else { expiry });
        }
    }
}

fn run_lane(
    config: ServiceConfig,
    groups: Vec<LiveGroup>,
    trace_dir: Option<String>,
    trace_run_id: Option<String>,
) -> Result<()> {

    if config.mode == Mode::Live {
        crate::credentials::check_live_approval(&config)?;
    }
    #[cfg(feature = "interval")]
    let interval_paper = config.interval_paper.as_ref().map(|spec| {
        if spec.str_field("schema")?=="interval-live/3" && (config.mode!=Mode::Live || config.rolling_source.is_none() || spec.get("rolling").is_none()) {
            return Err(EconError::Unsupported("paired LIVE requires original rolling authority"));
        }
        let pin = crate::interval_paper::Pin::compile(spec, &config.logical_run)?;
        if config.single_contract.is_some() {
            return Err(EconError::Unsupported("interval Paper cannot replace single contract"));
        }
        pin.check_lane(&config)?;
        if config.mode == Mode::Live && (!config.live_strategy_expiries.contains_key(&pin.strategy)
            || config.live_programs.get(&pin.strategy).copied() != pin.install.get("program").map(Digest::of_json)) {
            return Err(EconError::Unsupported("interval LIVE needs an expiring static program grant"));
        }
        for binding in &pin.bindings {
            authorize_binding_in(&config.market_sources, binding).map_err(EconError::Unsupported)?;
        }
        Ok::<_, EconError>(pin)
    }).transpose()?;
    let initial_epoch = config.read_epoch()?;
    let boot = boot_namespace(&config.boot_file)
        .map_err(|e| EconError::InvalidInput(format!("boot namespace: {e}")))?;
    let timeline = TimelineId::new(config.timeline.clone())?;
    let authority = AuthorityClockHandle::new(boot.clone());
    let start_mono = authority.now().ticks_ns;
    let start_wall=authority.utc_now_ns();
    // Binds startup diagnostics to this service process, not just to a reused PID.
    let writer_instance_id = Digest::of_json(&Json::object()
        .set("pid", Json::int(std::process::id() as i64))
        .set("started_utc_ns", Json::int(start_wall))
        .set("boot_namespace", Json::str(boot.clone()))
        .set("scope", Json::str(config.scope.as_str()))).hex();
    // Ordinary restart is optional. The OS holds this existing writer's exclusive
    // lease across its entire lifetime and releases it when that process exits.
    let ordinary = config.recovery.as_ref().and_then(|r| r.get("ordinary_paper_restart")).and_then(Json::as_bool) == Some(true);
    #[cfg(feature="interval")]
    let controlled_policy = controlled_series::policy(&config);
    #[cfg(not(feature="interval"))]
    let controlled_policy: Option<String> = None;
    #[cfg(feature="interval")]
    let has_rolling=config.rolling_source.is_some();
    #[cfg(not(feature="interval"))]
    let has_rolling=false;
    let mut writer_lease = if client_session::native::enabled(&config) || has_rolling || config.mode == Mode::Live || config.opening_book.is_some() || config.archive_only() || controlled_policy.is_some()
        || ordinary && config.mode == Mode::Paper && config.binance.is_none() {
        let path = config.status_file.with_extension("writer-lease");
        if let Some(parent) = path.parent() { std::fs::create_dir_all(parent).map_err(|e| EconError::InvalidInput(e.to_string()))?; }
        let file = std::fs::OpenOptions::new().create(true).read(true).write(true).truncate(false).open(path)
            .map_err(|e| EconError::InvalidInput(format!("Paper writer lease: {e}")))?;
        file.try_lock().map_err(|e| EconError::InvalidInput(format!("Paper writer lease held: {e}")))?;
        Some(file)
    } else { None };
    // The previous owner could publish the other slot without changing its
    // epoch. Inspect both slots after acquiring the existing writer lease.
    crate::economic_checkpoint::preflight(&config.status_file, initial_epoch)?;
    #[cfg(feature="interval")]
    if let Some(opening)=&config.rolling_opening{
        let path=config.status_file.with_extension("opening.json");
        if config.status_file.with_extension("epoch").try_exists().map_err(|e|EconError::InvalidInput(e.to_string()))?{
            if jsonutil::load(&path)?!=*opening{return Err(EconError::Unsupported("rolling opening changed"));}
        }
    }
    let mut core = configured_core(&config, &timeline)?;
    // Persisted stream epoch: each service start is a new segment (a run generation, not a
    // reset of the economic sequence). Write it durably before any event can reference it.
    let epoch_path = config.status_file.with_extension("epoch");
    let previous_epoch = config.read_epoch()?;
    if previous_epoch != initial_epoch {
        return Err(EconError::Conflict { what: "Service epoch changed during startup" });
    }
    let (mut journal_stream,journal_welcome)=connect_journal(&config,&boot)?;
    let paper_stream_claimed = claim_paper_stream(&config, &mut journal_stream, &journal_welcome)?;
    let stream_id=recovery::RecoveryConfig::stream_id_for_risk_domain(&config.risk_domain);
    let periodic_options = crate::economic_checkpoint::Options::parse(config.recovery.as_ref())?;
    if periodic_options.is_some() && (config.mode != Mode::Paper || !ordinary || writer_lease.is_none()) {
        return Err(EconError::Conflict { what: "periodic economic checkpoint requires exclusive ordinary Paper" });
    }
    let request = protocol::message(protocol::JOURNAL_STREAM_HEAD).set("stream_id", Json::str(&stream_id));
    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    let controlled_spot_config = config.controlled_spot_approval().filter(|_|
        writer_lease.is_some() && periodic_options.is_none() && !has_rolling && controlled_policy.is_none()
    );
    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    let controlled_spot_restart = previous_epoch > 0 && controlled_spot_config.is_some();
    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    let spot_archive = recovery::spot_archive::Archive::load(&config, controlled_spot_config.is_some())?;
    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    let request = if controlled_spot_restart {
        request.set("verify_empty_spot_watermark", Json::Bool(true))
    } else { request };
    write_frame(&mut journal_stream, &request)
        .map_err(|err|EconError::InvalidInput(format!("journal history query: {err}")))?;
    let mut head=read_frame(&mut journal_stream).map_err(|err|EconError::InvalidInput(format!("journal history unavailable: {err}")))?;
    // A retained emergency suffix may append before normal startup. It must
    // use the same account assignment and still pass its original checks.
    let mut paper_owner = if paper_stream_claimed && writer_lease.is_some() && previous_epoch > 0
        && config.status_file.with_extension("risk-journal.json").try_exists().unwrap_or(true)
    {
        Some(client_session::registration::claim(&config, previous_epoch, &head, &mut journal_stream, &journal_welcome)?)
    } else { None };
    if writer_lease.is_some() {
        risk_dispatch::recover(&config, previous_epoch, &stream_id, &mut head, &journal_welcome, &mut journal_stream)?;
    }
    let last_epoch=head.int_field("last_epoch")?;
    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    let empty_spot = controlled_spot_restart && recovery::empty_spot::qualifies(&head, previous_epoch);
    if last_epoch > 0 {
        match head.get("first_event_schema").and_then(Json::as_str) {
            #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
            None if empty_spot => {}
            Some("myrmeon-domain-event/1") => return Err(EconError::Unsupported(
                "REINITIALIZE_REQUIRED: previous PostgreSQL Journal stream")),
            Some(myrmeon_core::EVENT_SCHEMA) => {}
            _ => return Err(EconError::Conflict { what: "Journal opening event missing or invalid" }),
        }
    }
    if head.str_field("type")?!=protocol::JOURNAL_STREAM_HEAD || head.str_field("stream_id")?!=stream_id || last_epoch<0 || last_epoch as u64 > previous_epoch {
        return Err(EconError::InvalidInput("local Service epoch is behind independent durable Journal history".into()));
    }
    let (trusted_lane, margin_read_only) = trusted_lane_for_boot(&config, last_epoch > 0)?;
    if previous_epoch==0 {
        if let Some(path)=config.recovery.as_ref().and_then(|r|r.get("venue_tape")).and_then(Json::as_str) {
            match std::fs::metadata(path) {
                Ok(meta) if !meta.is_file() || meta.len()>0 => return Err(EconError::InvalidInput("existing venue tape precludes a fresh opening account".into())),
                Err(err) if err.kind()!=std::io::ErrorKind::NotFound => return Err(EconError::InvalidInput(format!("venue tape state unknown: {err}"))),
                _=>{}
            }
        }
    }
    let epoch = previous_epoch.checked_add(1).filter(|n| *n <= i64::MAX as u64)
        .ok_or_else(|| EconError::InvalidInput("Service epoch exhausted".into()))?;
    let mut previous_writer = None;
    let mut current_writer = None;
    let mut next_lease_owner = None;
    let mut previous_lease_digest = None;
    let mut paper_handoff = None;
    if let Some(lease) = writer_lease.as_mut() {
        use std::io::Read;
        let mut previous = String::new();
        lease.read_to_string(&mut previous).map_err(|e| EconError::InvalidInput(e.to_string()))?;
        if !previous.is_empty() { previous_lease_digest = Some(Digest::ZERO); }
        if let Ok(owner) = Json::parse(&previous) {
            if owner.get("epoch").and_then(Json::as_i64) == Some(previous_epoch as i64)
                && owner.get("boot").and_then(Json::as_str) == Some(&boot)
                && owner.get("stream_id").and_then(Json::as_str) == Some(&stream_id) {
                #[cfg(feature="interval")]
                if let Some(row)=&config.rolling_opening{
                    if owner.str_field("opening")?!=Digest::of_json(row).hex(){return Err(EconError::Unsupported("unverified rolling opening"));}
                }
                if controlled_policy.as_deref()==owner.get("controlled_series").and_then(Json::as_str) {
                    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
                    if empty_spot || spot_archive.is_some() {
                        let prior = jsonutil::load(&epoch_path)?;
                        if !recovery::empty_spot::writer_matches(&owner, previous_epoch, controlled_spot_config.as_deref())
                            || prior != recovery::empty_spot::bind_owner(config.epoch_record(previous_epoch), &owner) {
                            return Err(EconError::Conflict { what: "empty Spot writer or configuration changed" });
                        }
                    }
                    previous_writer = owner.get("writer").and_then(Json::as_str).map(str::to_owned);
                    previous_lease_digest = Some(Digest::of_json(&owner));
                }
            }
        }
        let writer = format!("gw-{}-e{epoch}-{start_wall}", std::process::id());
        let owner = Json::object().set("writer", Json::str(&writer)).set("boot", Json::str(&boot))
            .set("stream_id", Json::str(&stream_id)).set("epoch", Json::int(epoch as i64));
        let owner = if let Some(policy)=controlled_policy {owner.set("controlled_series",Json::str(policy))} else {owner};
        #[cfg(feature="interval")]
        let owner=if let Some(row)=&config.rolling_opening {owner.set("opening",Json::str(Digest::of_json(row).hex()))}else{owner};
        #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
        let owner = if let Some(pin) = &controlled_spot_config {
            owner.set("controlled_spot_config", Json::str(pin))
        } else { owner };
        paper_handoff = client_session::handoff::inspect(
            &config, &head, previous_epoch, paper_stream_claimed, &previous, &owner,
        )?;
        if let Some(change) = &paper_handoff {
            previous_writer = Some(change.prior.str_field("writer")?.to_owned());
            previous_lease_digest = Some(Digest::of_json(&change.prior));
            current_writer = Some(change.next.str_field("writer")?.to_owned());
            next_lease_owner = Some(change.next.clone());
        } else {
            next_lease_owner = Some(owner);
            current_writer = Some(writer);
        }
    }
    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    if (empty_spot || previous_epoch > 0 && spot_archive.is_some()) && (previous_writer.as_deref().is_none_or(|id| id.trim().is_empty())
        || build_recovery_config(&config).is_err()
        || config.recovery.as_ref().is_none_or(|block| {
            block.get("economic_checkpoint").and_then(Json::as_bool) == Some(true)
                || ["account_witness", "venue_tape"].iter().any(|name| block.get(name)
                    .and_then(Json::as_str).is_some_and(|path| Path::new(path).try_exists().unwrap_or(true)))
        }))
    {
        return Err(EconError::Conflict { what: "unverified empty Spot writer or recovery inputs" });
    }
    let paper_prefix = client_session::previous(
        &config, &head, paper_stream_claimed, previous_epoch, previous_lease_digest,
    );
    let fresh_live = config.mode == Mode::Live && previous_epoch == 0;


    // 1. Static opening state. Management-path installs are not journalled; recovery
    //    replays the durable prefix on top of the same opening state that produced it.
    install_opening_state(&config, &mut core)?;
    let periodic_store = if let Some(options) = periodic_options {
        let recovery = build_recovery_config(&config)?;
        let admitted;
        let proof = if head.get("history_admission").is_some() {
            &head
        } else {
            let watermark_epoch = head.int_field("watermark_epoch")?;
            let request = protocol::message(protocol::JOURNAL_ADOPT_CHAIN)
                .set("stream_id", Json::str(&stream_id))
                .set("last_epoch", Json::int(watermark_epoch))
                .set("durable_prefix", Json::int(head.int_field("durable_prefix")?))
                .set("durable_digest", Json::str(head.str_field("durable_digest")?));
            write_frame(&mut journal_stream, &request)
                .map_err(|error| EconError::InvalidInput(format!("Journal admission request: {error}")))?;
            admitted = read_frame(&mut journal_stream)
                .map_err(|error| EconError::InvalidInput(format!("Journal admission response: {error}")))?;
            if admitted.str_field("type")? != protocol::JOURNAL_ADOPT_CHAIN
                || admitted.int_field("watermark_epoch")? != watermark_epoch
                || admitted.int_field("durable_prefix")? != head.int_field("durable_prefix")?
                || admitted.str_field("durable_digest")? != head.str_field("durable_digest")?
            {
                return Err(EconError::Conflict { what: "Journal did not admit the requested prefix" });
            }
            &admitted
        };
        if options.requires_identity_index() && proof.get("identity_index_enabled").and_then(Json::as_bool) != Some(true) {
            return Err(EconError::Conflict { what: "periodic economic checkpoint requires enabled Journal identity coverage" });
        }
        let pin = crate::journal::prefix::replay::Pin::from_journal(&stream_id, proof)?;
        let store = crate::economic_checkpoint::Store::new(
            recovery, pin, options, config.status_file.clone(), &core,
        )?;
        Some((store, core.clone()))
    } else {
        None
    };

    // Verify and replay the old prefix, then assign the new epoch before reconciling
    // independently observed facts. PostgreSQL remains owned by the Journal.
    let stop_present = config.stop_file.try_exists().unwrap_or(true);
    let restart = epoch > 1;
    if config.mode == Mode::Paper && config.product == Product::Perpetual && !restart {
        let mono = authority.now();
        let logical = LogicalTime::new(timeline.clone(), start_wall.saturating_add(mono.ticks_ns.saturating_sub(start_mono)));
        core.record_opening_paper_margin(&logical, &mono)?;
    }
    #[cfg(feature = "polymarket-native")]
    let mut prediction_startup = prediction_startup::Startup::default();
    let mut startup_conflict_clients = BTreeSet::new();
    let mut binance_startup = crate::binance::StartupConstraints::default();
    let mut spot_history_pin = None;
    let mut economic_restore_complete = !restart;
    let mut restore = RestoreState {
        epoch,
        restore_complete: !restart,
        personal_liability_only: false,
        personal_review_ready: false,
        held_orders: BTreeSet::new(),
        pending_cut: None,
        reason: if restart {
            "RESTORE_NOT_ATTEMPTED".to_string()
        } else {
            "FRESH_START_NO_RESTORE_REQUIRED".to_string()
        },
        durable_prefix: 0,
        durable_digest: None,
        correction_end: 0,
        reconciled_in_memory: !restart,
        diagnostics: None,
        previous_writer,
        current_writer,
    };
    if restart {
        let recovery_diagnostics_path = config.status_file.with_extension("recovery.json");
        match build_recovery_config(&config) {
            Ok(recovery_config) => {
                let account_witness = config.recovery.as_ref()
                    .map(recovery::WitnessFile::configured).transpose()?.flatten();
                let external_account_declared = config.recovery.as_ref().and_then(|r| r.get("account_authority"))
                    .is_some_and(|v| v.as_str() != Some("CLOSED_LOCAL_SIMULATOR"));
                // The loopback simulated Spot adapter only books its own fills against static opening balances.
                // External settlement, native venues and margin accounts need an independent account cut.
                let closed_simulator = matches!(config.mode, Mode::Paper | Mode::Backtest)
                    && config.product == Product::Spot && config.binance.is_none()
                    && config.venue_addr.parse::<std::net::SocketAddr>().is_ok_and(|s| s.ip().is_loopback())
                    && !external_account_declared && account_witness.is_none();
                let account_source = if closed_simulator {
                    paper_prefix.and_then(|p| p.range).map_or(recovery::RecoveryAccount::ClosedLocalSimulator,
                        recovery::RecoveryAccount::LocalPaperRange)
                } else {
                    recovery::RecoveryAccount::External(account_witness)
                };
                // A configured read-only database can be reachable and still be a copy
                // of the wrong lane or an older backup. Pin replay to the active Journal.
                let verified_head = u64::try_from(head.int_field("durable_prefix")?)
                    .map_err(|_| EconError::Unsupported("negative Journal head"))?;
                let verified_digest = Digest::parse_hex(head.str_field("durable_digest")?)?;
                // Startup-only pilot: keep default/full-replay compatibility until the
                // economic image + tail path has passed real restart acceptance.
                let checkpoint_enabled = config.recovery.as_ref().and_then(|block| block.get("economic_checkpoint"))
                    .and_then(Json::as_bool) == Some(true);
                #[cfg(all(test, feature = "paper-fee-fixtures"))]
                let first_fee_opening = recovery::paper_first_adapter::enabled().then(|| core.clone());
                let restored = if let Some((store, _)) = &periodic_store {
                    recovery::restore_with_periodic_checkpoint(store, &mut core, epoch, &authority, account_source)
                } else if checkpoint_enabled {
                    if config.mode != Mode::Paper || !ordinary || writer_lease.is_none() {
                        Err(EconError::Conflict { what: "economic checkpoint requires exclusive ordinary Paper restart" })
                    } else {
                        recovery::restore_with_economic_checkpoint(&recovery_config, &mut core, epoch, &authority, account_source,
                            (verified_head, verified_digest), &config.status_file.with_extension("economic-checkpoint.json"))
                    }
                } else {
                    let native_read_only = matches!(config.mode, Mode::Live | Mode::LiveControlled)
                        && (config.binance.is_some() || config.polymarket.is_some())
                        && config.recovery.as_ref().and_then(|row| row.get("venue_tape"))
                            .and_then(|value| value.as_str()).map_or(true, |path| !Path::new(path).exists());
                    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
                    if (empty_spot || spot_archive.is_some()) && (!native_read_only || !recovery::empty_spot::native_inputs_only(&recovery_config, account_witness)) {
                        return Err(EconError::Conflict { what: "external evidence precludes empty Spot recovery" });
                    }
                    if native_read_only && config.binance.is_some() {
                        let native = config.binance.as_ref().expect("checked native config");
                        let mut collect = |kernel: &myrmeon_core::core::EconomicCore| {
                            let report = crate::binance::collect_recovery_report(&config, native, kernel, &authority, &mut binance_startup)?;
                            #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
                            let report = {
                                let mut report = report;
                                if binance_startup.requires_history_check {
                                    independent_spot::recheck_replayed_history(&config, kernel, &authority, epoch,
                                        (verified_head, verified_digest), &mut spot_history_pin, &mut report);
                                }
                                report
                            };
                            Ok(report)
                        };
                        #[cfg(not(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures")))]
                        let empty_result = None;
                        #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
                        let empty_result = if empty_spot {
                            let blocked = recovery::empty_spot::quarantine(
                                &recovery_config, &mut core, epoch, &authority, &mut collect,
                            )?;
                            if !recovery::empty_spot::native_inputs_only(&recovery_config, account_witness) {
                                return Err(EconError::Conflict { what: "external evidence changed during empty Spot recovery" });
                            }
                            if let Some(archive) = &spot_archive {
                                archive.check_first(&core)?;
                            }
                            Some(blocked)
                        } else if let Some(archive) = &spot_archive {
                            Some(archive.advance(&config, &recovery_config, &mut core, epoch, &authority, (verified_head, verified_digest))?)
                        } else { None };
                        match empty_result {
                            Some(blocked) => Ok(blocked),
                            None => recovery::restore_with_clock_collected_report(
                                &recovery_config, &mut core, epoch, &authority, account_source,
                                Some((verified_head, verified_digest)), recovery::RecoveryProbe::Native(&mut collect),
                            ),
                        }
                    } else if let Some(_native) = config.polymarket.as_ref() {
                        #[cfg(feature="polymarket-native")]
                        {
                            let mut restore_pm = |probe| recovery::restore_with_clock_collected_report(
                                &recovery_config, &mut core, epoch, &authority, account_source,
                                Some((verified_head, verified_digest)), probe,
                            );
                            if native_read_only {
                                restore_pm(recovery::RecoveryProbe::Native(&mut |kernel| {
                                    prediction_startup.collect(&config, _native, kernel)
                                }))
                            } else {
                                restore_pm(recovery::RecoveryProbe::ValidateTape(&mut |kernel| {
                                    prediction_startup.validate_tape(&config, _native, kernel)
                                }))
                            }
                        }
                        #[cfg(not(feature="polymarket-native"))]
                        {
                            recovery::restore_with_clock(&recovery_config, &mut core, epoch, &authority, account_source,
                                Some((verified_head, verified_digest)))
                        }
                    } else {
                        let pin = Some((verified_head, verified_digest));
                        #[cfg(all(test, feature = "capital-controlled-fixtures"))]
                        let probe = rv5_paused_fills::PEER.with(|peer| peer.borrow_mut().take()).map(|report| {
                            assert_eq!(config.mode, Mode::LiveControlled);
                            assert_eq!(config.account, "synthetic");
                            assert!(config.venue_addr.starts_with("127.0.0.1:"));
                            recovery::restore_with_clock_collected_report(
                                &recovery_config, &mut core, epoch, &authority,
                                recovery::RecoveryAccount::ClosedLocalSimulator, pin,
                                recovery::RecoveryProbe::Native(&mut |_| Ok(report.clone())),
                            )
                        });
                        #[cfg(not(all(test, feature = "capital-controlled-fixtures")))]
                        let probe = None;
                        probe.unwrap_or_else(|| recovery::restore_with_clock(
                            &recovery_config, &mut core, epoch, &authority, account_source, pin))
                    }
                };
                // The private fixture may veto an otherwise valid outbox
                // after replay. No discarded observation may reach Journal.
                #[cfg(all(test, feature = "paper-fee-fixtures"))]
                if !restored.as_ref().is_ok_and(|o| o.restore_complete) {
                    if let Some(opening) = first_fee_opening {
                        core = opening;
                    }
                }
                match restored {
                    Ok(outcome) => {
                        startup_conflict_clients = outcome.monitor_quarantine()?;
                        let managed_personal_recovery = outcome.narrow_personal_recovery_eligible()
                            && config.managed_personal_resource_scope();
                        let accepted = outcome.restore_complete || managed_personal_recovery;
                        economic_restore_complete = accepted;
                        restore.restore_complete = accepted;
                        restore.personal_liability_only = managed_personal_recovery;
                        restore.reason = if managed_personal_recovery {
                            PERSONAL_RECOVERY_REASON.into()
                        } else {
                            outcome.reason.clone()
                        };
                        restore.durable_prefix = outcome.durable_prefix;
                        restore.durable_digest = Some(outcome.durable_digest.hex());
                        restore.reconciled_in_memory = accepted;
                        restore.correction_end = core.seq();
                        restore.diagnostics = Some(restore.with_proof(outcome.diagnostics)
                            .set("status", Json::str(restore.recovery_status()))
                            .set("reason", Json::str(&restore.reason)));
                        let unverified_margin = outcome.durable_prefix > 0 && config.mode == Mode::Paper && core.paper_margin_policy_source() == "UNVERIFIED";
                        if outcome.durable_prefix > 0 && config.product == Product::Perpetual && (core.perp_params() != config.perp_margin || unverified_margin) {
                            economic_restore_complete=false;
                            restore.restore_complete=false;
                            restore.reconciled_in_memory=false;
                            restore.reason=if unverified_margin { "RESTORED_MARGIN_POLICY_UNVERIFIED" } else { "RESTORED_MARGIN_POLICY_MISMATCH" }.into();
                            let detail=restore.diagnostics.take().unwrap_or_else(Json::object)
                                .set("status",Json::str("BLOCKED")).set("reason",Json::str(&restore.reason))
                                .set("margin_policy_source", Json::str(core.paper_margin_policy_source()))
                                .set("restored_margin",if unverified_margin { Json::Null } else {core.perp_params().to_json()})
                                .set("configured_margin",config.perp_margin.to_json());
                            jsonutil::save(&recovery_diagnostics_path,&detail)?;
                            restore.diagnostics=Some(detail);
                        }
                    }
                    Err(err) => {
                        if err.to_string().contains("REINITIALIZE_REQUIRED") {
                            return Err(err);
                        }
                        economic_restore_complete = false;
                        restore.restore_complete = false;
                        restore.reason = "RESTORE_FAILED".to_string();
                        let diagnostics = Json::object()
                            .set("status", Json::str("BLOCKED"))
                            .set("reason", Json::str("RESTORE_FAILED"))
                            .set("error", Json::str(err.to_string()))
                            .set(
                                "stream_id",
                                Json::str(recovery::RecoveryConfig::stream_id_for_risk_domain(
                                    &config.risk_domain,
                                )),
                            )
                            .set("current_epoch", Json::int(epoch as i64))
                            .set("replay_through_epoch", Json::int((epoch - 1) as i64));
                        let _ = jsonutil::save(&recovery_diagnostics_path, &diagnostics);
                        restore.diagnostics = Some(diagnostics);
                    }
                }
            }
            Err(err) => {
                economic_restore_complete = false;
                restore.reason = "RECOVERY_CONFIG_INVALID".to_string();
                let diagnostics = Json::object()
                    .set("status", Json::str("BLOCKED"))
                    .set("reason", Json::str("RECOVERY_CONFIG_INVALID"))
                    .set("error", Json::str(err.to_string()))
                    .set("current_epoch", Json::int(epoch as i64));
                let _ = jsonutil::save(
                    &config.status_file.with_extension("recovery.json"),
                    &diagnostics,
                );
                restore.diagnostics = Some(diagnostics);
            }
        }
        #[cfg(feature = "polymarket-native")]
        if let Some(markets) = prediction_startup.diagnostics() {
            let detail = restore.diagnostics.take().unwrap_or_else(Json::object)
                .set("polymarket_markets", markets);
            jsonutil::save(&recovery_diagnostics_path, &detail)?;
            restore.diagnostics = Some(detail);
        }
    }

    core.record_shared_opportunity_origins(groups.iter().any(|g|g.rules.iter()
        .any(|r|r.rule.kind==myrmeon_core::coordination::RuleKind::OpportunityExclusive)));
    // Apply the local STOP policy after the durable prefix and target epoch are known.
    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    if spot_archive.is_some() {
        if !restart {
            core.set_stream_epoch(epoch);
            restore.reason = "CONTROLLED_SPOT_ARCHIVE_AWAITING_ZERO".into();
        }
        restore.restore_complete = false;
        restore.reconciled_in_memory = false;
        economic_restore_complete = false;
    }
    let core_was_stopped = core.is_stopped();
    let mut management_stopped = true;
    let locally_replayed = economic_restore_complete || order_isolation::candidate(&config, &restore);
    if locally_replayed {
        core.set_stream_epoch(epoch);
        if core.is_stopped() {
            // An emergency revoke on disk can be ahead of the maintenance
            // event after a crash. Preserve it on the verified replay prefix.
            if stop_present && core.stop_reason().is_some_and(EconomicCore::maintenance_stop) {
                let mono = authority.now();
                let logical = LogicalTime::new(timeline.clone(), start_wall.saturating_add(mono.ticks_ns.saturating_sub(start_mono)));
                shutdown::replay_local_emergency(&config, &mut core, &logical, &mono);
            }
            management_stopped = true;
        } else if stop_present {
            // A durable personal maintenance end can precede the atomic stop-file
            // archive by one crash. The exact Journal STOP→END pair and the still
            // present matching maintenance record prove that case; do not overwrite
            // its stop_sequence with a synthetic later STOP or release the gate here.
            if !personal::durable_maintenance_end_pending_archive(
                &config, &core, restore.durable_prefix,
            ) {
                let mono = authority.now();
                let logical = LogicalTime::new(timeline.clone(), start_wall.saturating_add(mono.ticks_ns.saturating_sub(start_mono)));
                if !shutdown::replay_local_emergency(&config, &mut core, &logical, &mono) {
                    core.stop("durable STOP on disk", &logical, &mono)?;
                }
            }
            management_stopped = true;
        } else if restart {
            // A restart always awaits an approved recovery before the lane may reopen.
            management_stopped = true;
        } else {
            management_stopped = false;
        }
    }
    if !economic_restore_complete {
        // Fail-closed: the core must not produce any event while the durable prefix is
        // unknown/unrestored, so no local STOP event is emitted in this mode.
        management_stopped = true;
    }

    let listener = bind(&config.bind)
        .map_err(|e| EconError::InvalidInput(format!("bind {}: {e}", config.bind)))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| EconError::InvalidInput(format!("local addr: {e}")))?;

    let (tx, rx) = mpsc::channel::<Event>();
    let (priority_tx, priority_rx) = mpsc::channel::<Event>();
    let urgent = UrgentIngress {
        tx: priority_tx, normal: tx.clone(),
        armed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let historical_read_pending = core.held_historical_input().is_some();
    let has_archives = core.archived_order_count() > 0 || historical_read_pending;
    let eviction_enabled = periodic_options.and_then(|options| options.eviction).is_some();
    if (has_archives || eviction_enabled) && (!groups.is_empty()
        || !periodic_options.is_some_and(|options| options.requires_identity_index())) {
        return Err(EconError::Conflict { what: "order archive requires a verified independent identity index and a single economic owner" });
    }
    let archive_reader = if has_archives || eviction_enabled {
        let (store, _) = periodic_store.as_ref().ok_or(EconError::Conflict { what: "historical order store unavailable" })?;
        let reader = store.archive_reader();
        core.set_historical_order_reader(reader.clone());
        Some(reader)
    } else { None };
    let mut archive_lane = order_archive::Lane::new(urgent.clone(), archive_reader, core.held_historical_input())?;
    let reader_ingress = Arc::new(ReaderIngressMetrics::default());
    // R9 02a: one bounded real-file verifier thread. The Service event loop only consumes
    // verification results; the actual trusted-root read-back happens off the hot loop.
    let (checkpoint_verify_tx, checkpoint_verify_rx) = mpsc::sync_channel::<CheckpointVerificationJob>(64);
    {
        let events = tx.clone();
        thread::spawn(move || {
            while let Ok(job) = checkpoint_verify_rx.recv() {
                let generation = job
                    .expected
                    .get("checkpoint_generation")
                    .and_then(Json::as_i64)
                    .unwrap_or(0)
                    .max(0) as u64;
                let outcome = verify_worker_checkpoint_file(&job.path, &job.expected);
                #[cfg(test)]
                paper_recovery_cuts::after_readback(&job, &outcome);
                if events
                    .send(Event::WorkerCheckpointVerified(CheckpointVerificationResult {
                        key: job.key,
                        owner_session: job.owner_session,
                        generation,
                        catch_up_expected: job.expected.get("catch_up_state_digest").is_some().then_some(job.expected),
                        outcome,
                    }))
                    .is_err()
                {
                    break;
                }
            }
        });
    }
    // 4. Both venue protocols feed the same economic report owner and actual Gateway.
    #[cfg(all(feature="interval",feature="polymarket-native"))]
    let mut rolling=None;
    let mut gateway_config = gateway::service_writer_config(
        // Epoch-qualified writer identity: a restarted process must never reuse the
        // previous run's writer id (the Core enforces a monotone writer sequence per
        // writer id, so a recycled PID must not alias an earlier writer).
        format!("gw-{}-e{epoch}", std::process::id()),
        config.mode,
        config.account.clone(),
        config.venue_addr.clone(),
        config.rate_capacity,
        config.rate_refill_per_second,
        core.auth_generation(),
        management_stopped,
        &config.status_file,
    );
    let writer_gate = gateway::PreparedGate::new(&gateway_config, &authority);
    let delivery = Arc::new(shutdown::Delivery::bound(&writer_gate));
    let venue_sink = Arc::new({
        let delivery = delivery.clone();
        let financial = archive_lane.sender.clone();
        let urgent = urgent.clone();
        let received_clock = authority.clone();
        move |event: adapter::VenueAdapterEvent| match event {
            adapter::VenueAdapterEvent::Reports(reports) => {
                #[cfg(test)]
                let reports = paper_recovery_cuts::stage_pair(reports);
                delivery.reports(reports, |report| {
                #[cfg(test)]
                paper_recovery_cuts::before_delivery(&report);
                #[cfg(all(test, feature = "paper-fee-fixtures"))]
                let report = crate::recovery::paper_first_adapter::deliver(report);
                financial.send(Event::VenueReport(report, received_clock.now()))
                })
            },
            adapter::VenueAdapterEvent::Link { connected } => urgent.send(Event::GatewayLink(connected)),
            adapter::VenueAdapterEvent::Error { code, .. } => {
                // These read-only native observers retry independently. Their order's
                // reservation and UNKNOWN disposition continue to be owned by Core.
                let event = match code.as_str() {
                    "BINANCE_RECOVERY_PENDING" | "POLYMARKET_RECOVERY_PENDING" | "POLYMARKET_RECONCILIATION_PENDING" => Event::GatewayObservation(code),
                    "VENUE_IDENTITY_CHANGED" | "VENUE_REPORT_PREFIX_INVALID" | "BAD_VENUE_REPORTS" | "VENUE_DISCONNECTED" => Event::GatewayError(code),
                    _ => Event::GatewayError("VENUE_PROTOCOL_ERROR".into()),
                };
                urgent.send(event)
            }
        }
    });
    #[cfg(feature = "polymarket-native")]
    let mut managed_redemption = None;
    #[cfg(feature = "polymarket-native")]
    let mut prediction_transport = None;
    let mut capital_venue_funding_verified = false;
    let mut capital_usdm_transport = None;
    let mut native_bound = None;
    let partial_observer: Option<recovery::PartialObserver> =
        if order_isolation::candidate(&config, &restore) {
            let financial = archive_lane.sender.clone();
            Some(Arc::new(move |proof| {
                let _ = financial.send(Event::RestoredPartialOpen(proof));
            }))
        } else { None };
    let mut personal_binance = None;
    let mut capital_usdm_scope = None;
    let mut observer=None;
    let (transport, simulated_venue, credential_writes): (Arc<dyn gateway::VenueTransport>, _, _) = match (&config.binance,&config.polymarket) {
        (Some(native),None) => {
            let expanded = config.binance_routes(&core)?;
            let venue = crate::binance::BinanceTransport::new(&expanded, native, venue_sink, restart)?;
            if client_session::native::enabled(&config) {
                let witness = venue.native_client_bound(&expanded, &core);
                if restart && (binance_startup.client_inventory.is_none()
                    || witness.as_ref().ok().and_then(|row| row.get("inventory"))
                        .map(Digest::of_json) != binance_startup.client_inventory
                    || !restore.reconciled_in_memory)
                {
                    // Preserve the completed read-only reconciliation even when
                    // the next writer cannot adopt this epoch. No lease rotation,
                    // Journal append or recovery permission follows this cut.
                    let blocked = restore.diagnostics.clone().unwrap_or_else(Json::object)
                        .set("status", Json::str("BLOCKED"))
                        .set("restore_reason", Json::str(&restore.reason))
                        .set("reason", Json::str("NATIVE_CLIENT_INVENTORY_UNVERIFIED"))
                        .set("writer_instance_id", Json::str(&writer_instance_id));
                    jsonutil::save(&config.status_file.with_extension("recovery.json"), &blocked)?;
                    return Err(EconError::Conflict { what: "NATIVE_CLIENT_INVENTORY_UNVERIFIED" });
                }
                native_bound = Some(witness?);
            }
            #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
            spot_receipts::start(&config, epoch, &venue)?;
            if config.personal_books() {personal_binance=Some(venue.clone());}
            if protection::watching(&config)? {observer=Some(venue.watch(&expanded));}
            if fresh_live || !restart && (config.controlled_fixture()
                || config.controlled_spot_digest.is_some() && config.opening_book.is_some()) {
                venue.verify_live_opening(&config)?;
            }
            if let Some(origin) = config.live_opening_digest { venue.bind_live_origin(fresh_live,origin)?; }
            if config.opening_book.is_some() {
                capital_venue_funding_verified = match config.product {
                    Product::Spot => venue.verify_capital_spot_fee_scope().is_ok(),
                    Product::Perpetual => {
                        let timing = capital::WalletScopeTiming::for_lane(&config);
                        let deadline = timing.deadline();
                        let initial = venue.verify_capital_usdm_scope(&config);
                        if initial.is_ok() { capital_usdm_scope = Some(deadline); }
                        capital_usdm_transport = Some(Arc::clone(&venue));
                        let verifier = Arc::downgrade(&venue);
                        let observed = config.clone();
                        let result = urgent.clone();
                        thread::spawn(move || {
                            use crate::binance::CapitalWalletEvidenceError::Unavailable;
                            let delay = |proof| match proof {
                                Ok(()) => timing.refresh,
                                Err(Unavailable { retry_after: Some(wait), .. }) => wait.max(timing.retry),
                                Err(_) => timing.retry,
                            };
                            let mut next = delay(initial);
                            loop {
                                thread::sleep(next);
                                let Some(venue) = verifier.upgrade() else { break; };
                                let deadline = timing.deadline();
                                let evidence = venue.verify_capital_usdm_scope(&observed);
                                next = delay(evidence);
                                if !result.send(Event::CapitalUsdMWalletScopeChecked(deadline, evidence)) { break; }
                            }
                        });
                        initial.is_ok()
                    }
                    Product::PredictionClaim => false,
                };
            }
            if restart && restore.durable_digest.is_some() {
                venue.resume_reviewed(&core, &startup_conflict_clients, binance_startup, partial_observer)?;
            }
            let writable = venue.credentials_allow_writes();
            (venue, None, writable)
        },
        #[cfg(feature="polymarket-native")]
        (None, Some(native)) => {
            let venue = prediction_startup.take_client(&config, native, &core)?.activate(venue_sink)?;
            prediction_transport = Some(venue.clone());
            #[cfg(feature="interval")]
            {
                rolling = controlled_series::rolling::open(
                    &config, venue.clone(), prediction_startup.rolling.take(), local_addr.to_string(),
                )?;
            }
            if protection::watching(&config)? {observer=Some(venue.watch());}
            managed_redemption = prediction_redemption::ManagedRedemption::prepare(&config, native, venue.clone())?;
            let verify_opening_funding = fresh_live || !restart
                && (config.controlled_fixture() || config.controlled_prediction_manual());
            if verify_opening_funding { venue.verify_live_opening(&config)?; }
            if !restart && config.controlled_prediction_manual() {
                venue.verify_capital_claim_funding(&config)?;
            }
            if let Some(origin) = config.live_opening_digest { venue.bind_live_origin(fresh_live,origin)?; }
            if config.opening_book.is_some() {
                capital_venue_funding_verified = verify_opening_funding || venue.verify_capital_claim_funding(&config).is_ok();
            }
            if restart && restore.durable_digest.is_some() {
                let pending = venue.resume_reviewed(
                    &core, &startup_conflict_clients, std::mem::take(&mut prediction_startup.resting),
                    partial_observer,
                )?;
                if !pending.is_empty() {
                    economic_restore_complete = false;
                    restore.block_prediction_monitors(&pending);
                }
            }
            let writable = venue.credentials_allow_writes();
            (venue, None, writable)
        },
        (None,None) => {
            let venue = adapter::VenueAdapter::connect(
                &adapter::VenueAdapterConfig::new(config.venue_addr.clone(), config.venue_token.clone(), boot.clone(), "trading-service"),
                Box::new(move |event| venue_sink(event)),
            )?;
            if !config.spot_instruments.is_empty() && !venue.multi_instrument {
                return Err(EconError::Unsupported("venue did not negotiate instrument-qualified frames"));
            }
            if let Some(binding) = &venue.execution_binding {
                config.verify_venue_binding(binding)?;
            }
            if config.single_contract.as_ref().is_some_and(|c| c.paper_qty.is_some())
                && (venue.execution_binding.is_none() || venue.fee_schedule.is_none()) {
                return Err(EconError::Unsupported("Paper single execution requires bound simulator and fee schedule"));
            }
            let received_policy = venue.fee_schedule.as_ref().map(|(_, basis)| basis)
                .unwrap_or(&myrmeon_core::event::SpotFeePolicy::Quote);
            if received_policy != &config.spot_fees || venue.fee_schedule.as_ref().is_some_and(|(rate, _)| rate.raw() > config.fee_bps.raw()) {
                return Err(EconError::InvalidInput("simulated venue fees outside the configured reservation policy".into()));
            }
            if config.paper_service_digest.is_some() {
                capital_venue_funding_verified = venue.execution_binding.is_some()
                    && venue.fee_schedule.is_some() && writer_lease.is_some();
            }
            if config.product == Product::Perpetual && !venue.perp_reduce_ioc {
                return Err(EconError::Unsupported("venue did not negotiate perpetual IOC constraints"));
            }
            (venue.transport(), Some(venue), true)
        }
        _=>return Err(EconError::Unsupported("native adapter configuration")),
    };
    // Commit the writer generation only after opening validation and adapter binding.
    // No order writer, Journal appender or Service client is active yet. A rejected
    // credential or invalid peer can be corrected and retried on the original lane.
    let epoch_record = config.epoch_record(epoch);
    let (client_session, epoch_record) = if client_session::native::enabled(&config) {
        if !paper_stream_claimed { return Err(EconError::Unsupported("native writer claim missing")); }
        // A pre-range controlled writer could close without a writer-lease
        // file. Identify only the owner of its exact replayed maintenance
        // STOP. The range still requires independent history and clean close.
        if previous_lease_digest.is_none() && restore.previous_writer.is_none()
            && config.mode == Mode::LiveControlled && epoch == 2 && core.client_range_head().is_none()
        {
            restore.previous_writer = client_session::native::restart::legacy_writer(&config, &core);
        }
        client_session::native::bind(
            &config, &mut core, &restore, previous_lease_digest, next_lease_owner.as_ref(), epoch_record,
            native_bound.as_ref().ok_or(EconError::Unsupported("native client history missing"))?,
        )?
    } else {
        client_session::bind(
            &config, &mut core, &restore, paper_prefix, next_lease_owner.as_ref(), epoch_record,
        )?
    };
    if paper_stream_claimed && paper_owner.is_none() {
        paper_owner = Some(client_session::registration::claim(&config, previous_epoch, &head, &mut journal_stream, &journal_welcome)?);
    }
    let epoch_record = match &paper_owner {
        Some(owner) => epoch_record.set(paper_namespace::FIELD, owner.pin()),
        None => epoch_record,
    };
    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    let epoch_record = match (&next_lease_owner, controlled_spot_config) {
        (Some(owner), Some(_)) => recovery::empty_spot::bind_owner(epoch_record, owner),
        _ => epoch_record,
    };
    if let (Some(lease), Some(owner)) = (writer_lease.as_mut(), next_lease_owner) {
        use std::io::Seek;
        let write = match &paper_handoff {
            Some(change) => change.prepare(&config, lease, &restore, &epoch_record)?,
            None => true,
        };
        if write {
            lease.rewind().and_then(|_| lease.set_len(0)).and_then(|_| lease.write_all(&owner.canonical_bytes()))
                .and_then(|_| lease.sync_all()).map_err(|e| EconError::InvalidInput(format!("writer lease: {e}")))?;
        }
    }
    #[cfg(feature="interval")]
    if previous_epoch == 0 {
        if let Some(opening) = &config.rolling_opening {
            jsonutil::save_durable(&config.status_file.with_extension("opening.json"), opening)?;
        }
    }
    jsonutil::save_durable(&epoch_path, &epoch_record)?;
    if let (Some(change), Some(lease)) = (&paper_handoff, writer_lease.as_mut()) {
        change.complete(&config, lease)?;
    }
    if let Some(owner) = &paper_owner {
        client_session::registration::complete(&config, owner)?;
    }
    management_stopped |= !credential_writes;
    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    if spot_archive.is_some() && !restart {
        // Register this stopped import lane's own first epoch. Never
        // recreate a missing predecessor during recovery.
        if epoch != 1 || last_epoch != 0 || credential_writes || !management_stopped
            || core.seq() != 0 || head.int_field("durable_prefix")? != 0
            || head.str_field("durable_digest")? != Digest::ZERO.hex() {
            return Err(EconError::Conflict { what: "archive opening is not empty" });
        }
        write_frame(&mut journal_stream, &protocol::journal_append(&stream_id, epoch, &[]))
            .map_err(|_| EconError::Unsupported("archive opening registration failed"))?;
        let response = read_frame(&mut journal_stream)
            .map_err(|_| EconError::Unsupported("archive opening registration reply lost"))?;
        let ack = protocol::journal_ack_from(&response)?;
        if ack.session_id != journal_welcome.str_field("session")? || ack.stream_id != stream_id
            || ack.epoch != epoch || ack.received_prefix != 0 || ack.durable_prefix != 0
            || ack.verified_digest != Digest::ZERO {
            return Err(EconError::Conflict { what: "unverified archive opening acknowledgement" });
        }
    }

    // 5. Journal transport + trusted outbox owner + Gateway actual writer.
    let journal_tx = spawn_journal_transport(
        config.clone(),
        boot.clone(),
        journal_stream,
        paper_owner,
        epoch,
        urgent.clone(),
    );
    // The single trusted producer-side owner of P/R/D and of the retained raw copies.
    let mut journal_outbox =
        JournalOutbox::new(format!("domain:{}", config.risk_domain), epoch);
    if let Some(digest) = restore.durable_digest.as_deref() {
        let durable_digest = myrmeon_core::ids::Digest::parse_hex(digest)
            .map_err(|e| EconError::InvalidInput(format!("durable digest: {e}")))?;
        journal_outbox.resume_from_durable(restore.durable_prefix, durable_digest)?;
    }
    // Adapter activation can change these facts after the gate is prepared.
    gateway_config.initial_stopped = management_stopped;
    gateway_config.initial_auth_generation = core.auth_generation();
    let writer_risk_domain = myrmeon_core::ids::RiskDomainId::new(config.risk_domain.clone())?;
    gateway_config.risk_domain = Some(writer_risk_domain);
    gateway_config.require_simulated_market = simulated_venue.is_some();
    #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    capital::cold_sale::BARRIER.with(|slot| gateway_config.test_barrier=slot.take());
    if config.binance.is_some() || config.polymarket.is_some() {
        gateway_config.send_workers = std::env::var("MYRMEON_EXEC_WRITERS").ok()
            .and_then(|v| v.parse().ok()).filter(|n| (1..=16).contains(n)).unwrap_or(4);
    }
    gateway_config.authorized_strategies = config
        .allocations
        .iter()
        .filter(|_| !config.archive_only())
        .map(|(strategy, _, _)| strategy.clone())
        .collect();
    let worker_gate = writer_gate.reports();
    let gateway = gateway::GatewayWriter::spawn_on(
        writer_gate, gateway_config,
        transport,
        authority.clone(),
        Box::new({
            let urgent = urgent.clone();
            let financial = archive_lane.sender.clone();
            let delivery = delivery.clone();
            move |event: gateway::GatewayEvent| match event {
                gateway::GatewayEvent::Fact(fact) => {
                    if !financial.send(Event::GatewayFact(fact)) { delivery.reject(); }
                }
                gateway::GatewayEvent::RefusedCancelOpen(proof) => {
                    if !financial.send(Event::RefusedCancelOpen(proof)) { delivery.reject(); }
                }
                gateway::GatewayEvent::TransportError(_) => {
                    delivery.reject();
                    let _ = urgent.send(Event::GatewayError("GATEWAY_WRITER_FAILED".into()));
                }
            }
        }),
    );
    for (owner, _) in core.ledger().strategies() {
        if core.strategy_identity_conflicted(owner) {
            gateway.fence_identity_conflict(owner);
        }
    }
    for (strategy, _, _) in config.allocations.iter().filter(|_|!config.archive_only()) {
        gateway.authorize_strategy(strategy.clone());
    }
    // The venue book publication path runs on its own thread from here on: market snapshots
    // are enqueued by the service loop but venue I/O never blocks Core/STOP/reports. The
    // Gateway keeps its own independent writer thread (sharing the venue stream's mutex by
    // adapter contract, so only the two writer threads can contend, never the service loop).
    let venue_market = simulated_venue.map(VenueMarketWriter::spawn);

    // Accept loop. The write half is owned by the session's independent writer thread; the
    // read half is drained by a dedicated reader thread. The service event loop only
    // receives parsed messages and never performs socket I/O.
    {
        let tx = tx.clone();
        #[cfg(all(feature="interval",feature="polymarket-native"))]
        let reader_token=rolling.as_ref().and_then(|s|s.reader_token.clone());
        #[cfg(not(all(feature="interval",feature="polymarket-native")))]
        let reader_token:Option<String>=None;
        let token = config.token.clone();
        let boot_for_accept = boot.clone();
        let capital_auth_config = config.opening_book.as_ref().map(|_| Arc::new(config.clone()));
        let urgent = urgent.clone();
        let reader_ingress = Arc::clone(&reader_ingress);
        thread::spawn(move || {
            for (ordinal,incoming) in listener.incoming().enumerate() {
                let session_id = ordinal as u64 + 1;
                let Ok(mut stream) = incoming else { continue };
                let token = token.clone();
                let reader_token=reader_token.clone();
                let boot = boot_for_accept.clone();
                let tx = tx.clone();
                let urgent = urgent.clone();
                let reader_ingress = Arc::clone(&reader_ingress);
                let capital_auth_config = capital_auth_config.clone();
                let worker_gate = worker_gate.clone();
                thread::spawn(move || {
                    if set_timeouts(&stream, 600_000, 60_000).is_err() {
                        return;
                    }
                    let mut managed_reader=false;
                    let mut capital_capability = None;
                    let Ok(hello) = handshake_server_if(&mut stream, &boot, |hello| {
                        let Ok(presented) = hello.str_field("token") else { return false; };
                        if hello.str_field("role") == Ok(crate::credentials::capital_access::ROLE) {
                            capital_capability = capital_auth_config.as_ref().and_then(|config|
                                crate::credentials::capital_access::authenticate(config, presented).ok());
                            return capital_capability.is_some();
                        }
                        managed_reader=hello.str_field("role").ok().and_then(|r|PeerRole::parse(r).ok())==Some(PeerRole::Reader)
                            && reader_token.as_ref().is_some_and(|t|myrmeon_core::sha256::constant_time_eq(presented.as_bytes(),t.as_bytes()));
                        managed_reader || myrmeon_core::sha256::constant_time_eq(presented.as_bytes(), token.as_bytes())
                    }) else {
                        return;
                    };
                    let role = match hello.str_field("role") {
                        Ok(crate::credentials::capital_access::ROLE) => PeerRole::Control,
                        Ok(text) => match PeerRole::parse(text) {
                            Ok(role) => role,
                            Err(_) => return,
                        },
                        Err(_) => return,
                    };
                    let Ok(mut read_stream) = stream.try_clone() else {
                        return;
                    };
                    // Keep acceptance, commands and EOF on the same FIFO for each
                    // control session, including clients that pipeline commands.
                    let send = |event| {
                        if role == PeerRole::Control { urgent.send(event) } else { tx.send(event).is_ok() }
                    };
                    let closed=Arc::new(std::sync::atomic::AtomicBool::new(false));
                    if !send(Event::SessionAccepted(session_id, role, managed_reader, stream, capital_capability,closed.clone())) {
                        return;
                    }
                    loop {
                        match myrmeon_platform::ipc::read_frame_with_wire_bytes(&mut read_stream) {
                            Ok((value, wire_bytes)) => {
                                let kind = value.str_field("type").unwrap_or("");
                                let sample = if role == PeerRole::Reader && matches!(kind,
                                    protocol::MARKET_CUT | protocol::MARKET_EVENT) {
                                    let Some(sample) = reader_ingress.try_queued(wire_bytes) else {
                                        // This marker follows the Reader's accepted FIFO prefix. The
                                        // urgent mailbox still handles STOP and Journal progress.
                                        closed.store(true,std::sync::atomic::Ordering::Release);
                                let _ = send(Event::ReaderIngressOverflow {
                                            session_id, frame_kind: kind.to_string(), wire_bytes,
                                        });
                                        let _ = read_stream.shutdown(std::net::Shutdown::Both);
                                        break;
                                    };
                                    Some(sample)
                                } else { None };
                                #[cfg(test)]
                                let queued = if role == PeerRole::Worker && kind == protocol::DECISION_PROPOSAL {
                                    paper_recovery_cuts::proposal_ingress(session_id, &value)
                                } else { None };
                                if !send(Event::Session(session_id, value, sample)) {
                                    break;
                                }
                                #[cfg(test)]
                                if let Some(second) = queued {
                                    paper_recovery_cuts::second_queued(&second);
                                }
                            }
                            Err(_) => {
                                if role == PeerRole::Worker {
                                    worker_gate.worker_eof(&closed);
                                } else {
                                    closed.store(true, std::sync::atomic::Ordering::Release);
                                }
                                let _ = send(Event::SessionClosed(session_id));
                                break;
                            }
                        }
                    }
                });
            }
        });
    }

    // Runtime assembly.
    let run_id = trace_run_id
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| config.logical_run.clone());
    let mut domains = MultiDomain::new(
        format!("myrmeon-trading-service-{}", std::process::id()),
        timeline.clone(),
    )?;
    // I05: install the real execution lane(s) through the trusted multi-domain path. The
    // opening/recovered Core (opening state + replayed durable prefix + adopted stream epoch
    // + durable STOP) is substituted into the installed lane after the real-account route
    // was validated; `replace_core` re-verifies that route and never resets the lane ledger.
    let trusted_lanes = vec![trusted_lane];
    let installed_domains = install_trusted_lanes(&mut domains, trusted_lanes)?;
    let risk_domain = installed_domains
        .into_iter()
        .next()
        .ok_or_else(|| EconError::InvalidInput("no configured execution domain installed".into()))?;
    if !groups.is_empty() {
        let policy=parent_policy(&groups);
        let path=config.status_file.with_extension("parent-rules.json");
        if !restart {
            jsonutil::save_durable(&path,&policy)?;
        } else if locally_replayed {
            if let Ok(previous)=jsonutil::load(&path) {
                restore_group_claims(&risk_domain,&core,&groups,&policy,&previous);
            }
        }
    }
    // From here on COMPLETE means that every recovery fact is also in the PG prefix.
    if restart && restore.reconciled_in_memory && core.seq() > restore.durable_prefix {
        restore.correction_end = core.seq();
        restore.restore_complete = false;
        economic_restore_complete = false;
        restore.reason = "RECOVERY_CORRECTIONS_AWAIT_JOURNAL".into();
        restore.pending_cut = Some(recovery_review::Cut::capture(&core, epoch));
    }
    if let Some(diagnostics) = &restore.diagnostics {
        let status = restore.recovery_status();
        let _ = jsonutil::save(&config.status_file.with_extension("recovery.json"), &diagnostics.clone()
            .set("status", Json::str(status))
            .set("reason", Json::str(&restore.reason))
            .set("reconciled_in_memory", Json::Bool(restore.reconciled_in_memory))
            .set("correction_end", Json::int(restore.correction_end as i64))
            .set("verified_durable_prefix", Json::int(restore.durable_prefix as i64))
            .set("produced_prefix", Json::int(restore.durable_prefix as i64))
            .set("writer_instance_id", Json::str(writer_instance_id.clone())));
    }
    let restored_exit_stop = if restart && core_was_stopped && restore.reconciled_in_memory {
        operator::restored_exit_stop(&config, &core, restore.durable_prefix)
    } else {
        None
    };
    domains.replace_core(&risk_domain, core)?;
    let paper_stop_witness = paper_margin::stop_witness(&config);
    let economic_publisher = match periodic_store {
        Some((store, opening)) if locally_replayed || restore.reconciled_in_memory => {
            let publisher = store.spawn(opening)?;
            publisher.wake();
            Some(publisher)
        }
        _ => None,
    };
    bind_static_leases(&config, &gateway, restart);
    let single_execution = config.single_contract.as_ref().map(|contract| {
        let receipt = domains.core(&risk_domain).expect("installed execution domain")
            .worker_decision_history(&contract.strategy, &contract.version)
            .find(|record| record.original_proposal.as_ref().is_none_or(|proposal| {
                proposal.actions.iter().any(Action::is_placement)
            }))
            .map(|record| record.receipt.clone());
        // Recovery has durable evidence of consumption. Only the running epoch that first
        // takes a placement may release it on ACK; recovery reconciles existing responsibility.
        SingleExecution { armed_until_ns: None, paper_deadline_mono_ns: None, receipt, pending: None }
    });
    let mut runtime = Runtime {
        client_session,
        #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
        spot_opening_pin: None,
        #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
        spot_capital_head: Some(Digest::ZERO),
        #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
        spot_admissions: BTreeMap::new(),
        recovery_review: Default::default(),
        #[cfg(feature = "polymarket-native")]
        prediction_transport,
        #[cfg(all(feature="interval",feature="polymarket-native"))]
        rolling,
        #[cfg(feature = "interval")]
        interval_paper,
        #[cfg(feature="interval")]
        series_worker: None,
        protection:Default::default(),
        stop_durability:restored_exit_stop,
        shutdown: shutdown::State::new(archive_lane.sender.clone(), delivery),
        faults: faults::Context::beside(&config.status_file, Some(config.mode.as_str()),
            Some(config.scope.as_str()), Some(&config.logical_run)),
        journal_incident: None,
        journal_wait_since: None,
        margin_read_only,
        lifecycle: lifecycle::Manager::open(&config,local_addr.to_string())?,
        spot_history_pin,
        capital_owner: (config.opening_book.is_some()
            || config.paper_service_digest.is_some() && capital_venue_funding_verified).then(|| capital::Owner::new(
            local_addr.to_string(), tx.clone(), capital_venue_funding_verified, capital_usdm_scope,
            capital::owner_credential_binding(&config), capital_usdm_transport)),
        diagnostics:Diagnostics::new(),
        groups,
        config: config.clone(),
        domains,
        risk_domain,
        sessions: BTreeMap::new(),
        worker_by_strategy: BTreeMap::new(),
        worker_inputs: BTreeMap::new(),
        durable_workers: BTreeMap::new(),
        checkpoint_verify_tx,
        final_stops: BTreeMap::new(),
        durable_fences: BTreeMap::new(),
        restart_grants: BTreeMap::new(),
        single_execution,
        idle_revisions: None,
        personal: Default::default(),
        personal_gateway: Default::default(),
        operator_cancel: None,
        #[cfg(feature = "interval")]
        pending_series: VecDeque::new(),
        execution_books: BTreeMap::new(),
        execution_gaps: Default::default(),
        paper_mark: None,
        paper_stop_witness,
        execution_book_sources: BTreeMap::new(),
        execution_prices: ExecutionPriceCache::default(),
        last_cut_seq: 0,
        last_cut_seq_by_scope: BTreeMap::new(),
        last_cut_ref_by_scope: BTreeMap::new(),
        authorized_sources: config.market_sources.clone(),
        reader_sources: BTreeMap::new(),
        source_bindings: BTreeMap::new(),
        market_stats: MarketStats::default(),
        reader_ingress,
        economic_publisher,
        authority: authority.clone(),
        timeline,
        journal: journal_outbox,
        journal_tx,
        journal_awaiting_ack: None,
        journal_blocked: false,
        local_risk: risk_dispatch::LocalRisk::new(writer_lease.is_some()),
        journal_deferred: Vec::new(),
        journal_invalid_batch: false,
        journal_integrity_fault: None,
        journal_retry_after: None,
        journal_ack_rejections: BTreeMap::new(),
        gateway,
        venue_market,
        stopped: management_stopped,
        send_control: if !credential_writes { "CREDENTIAL_RECONCILIATION_ONLY" } else if stop_present || core_was_stopped { "PARENT_STOP" } else if restart { "AWAITING_SEND_GRANT" } else { "AUTHORIZED" },
        stopped_strategies: BTreeSet::new(),
        scoped_stops: ScopedStops::default(),
        gateway_reconciled_prefix: None,
        gateway_disconnected: false,
        historical_read_pending,
        backpressure: false,
        next_session: 1,
        start_mono,
        start_wall,
        logical_horizon: restore.diagnostics.as_ref().and_then(|d| d.get("installation_logical_time"))
            .and_then(|t| t.get("ticks_ns")).and_then(Json::as_i64).unwrap_or(0),
        pending_events: 0,
        admission_rejects: BTreeMap::new(),
        decision_refusals: DecisionRefusals::default(),
        last_status_write: std::time::Instant::now(),
        economic_restore_complete,
        restore: restore.clone(),
        trace: ServiceTrace::open(trace_dir.clone()),
        max_book_age_ns: match std::env::var_os("MYRMEON_EXEC_MAX_BOOK_AGE_NS") {
            None => None,
            Some(s) => Some(s.to_str().and_then(|s| s.parse::<i64>().ok()).filter(|n| *n > 0)
                .ok_or_else(|| EconError::InvalidInput("invalid MYRMEON_EXEC_MAX_BOOK_AGE_NS".into()))?),
        },
        run_id: run_id.clone(),
        writer_instance_id: writer_instance_id.clone(),
    };
    #[cfg(feature="polymarket-native")]
    if let Some(venue) = runtime.prediction_transport.clone().filter(|_| config.has_manual_book()) {
        capital::restore_ticket_markets(&mut runtime, venue)?;
    }
    if config.product == Product::Perpetual && config.binance.is_some() && runtime.capital_owner.is_some() {
        runtime.gateway.set_usdm_scope(capital_usdm_scope);
    }
    if let Some(venue)=personal_binance {
        capital::restore_symbols(&mut runtime,venue)?;
    }
    #[cfg(all(feature="interval",feature="polymarket-native"))]
    controlled_series::rolling::restore(&mut runtime)?;
    if restart {
        let (phase, reason) = if runtime.economic_restore_complete {
            ("PROGRESS_CONFIRMED", runtime.restore.progress_reason("DURABLE_REPLAY_AND_VENUE_RECONCILED"))
        } else if runtime.restore.reconciled_in_memory {
            ("WAITING", "RESTORE_CORRECTIONS_AWAIT_JOURNAL")
        } else {
            ("BLOCKED", "ECONOMIC_RESTORE_INCOMPLETE")
        };
        write_fault(&runtime, runtime.faults.observe("RECOVERY", "FINANCIAL_RECONCILIATION", phase, reason)
            .set("last_progress", journal_progress(&runtime))
            .set("evidence", runtime.restore.with_proof(Json::object()
                .set("gateway_stopped", Json::Bool(runtime.gateway.is_stopped())))));
    }
    // The first Journal WELCOME establishes R = verified absolute D; only a validated ACK
    // later moves D. This must happen before any produced event is handed to the transport.
    handle_journal_welcome(&mut runtime, &journal_welcome);
    #[cfg(feature = "polymarket-native")]
    recovery_review::initialize(&mut runtime);
    protection::init(&mut runtime,observer)?;
    exit_guard::restore(&mut runtime)?;
    // I04: accepted orders replayed without any actual-writer claim are ambiguous, not
    // silently pending. Hold each obligation explicitly until independent evidence arrives.
    {
        let mono = runtime.authority.now();
        let logical = runtime.visible_time(&mono, None);
        let pending: Vec<myrmeon_core::core::UnsubmittedOrderView> =
            runtime.core_mut().unsubmitted_orders();
        for view in pending {
            let evidence = Json::object()
                .set("schema", Json::str("myrmeon-restart-ambiguous/1"))
                .set("order_id", Json::str(view.order_id.hex()))
                .set("reason", Json::str("no actual-writer claim after replay"));
            match runtime.core_mut().hold_unknown_obligation(
                &view.order_id,
                myrmeon_core::core::AmbiguousDeliveryReason::OutcomeFactMissing,
                &evidence,
                &logical,
                &mono,
            ) {
                Ok(held) => runtime.diagnostics.append(runtime.config.status_file.with_extension("management.log"),
                    &Json::object()
                        .set("type", Json::str("I04_RESTART_UNKNOWN_HELD"))
                        .set("held", held.to_json()),
                ),
                Err(err) => runtime.diagnostics.append(runtime.config.status_file.with_extension("management.log"),
                    &Json::object()
                        .set("type", Json::str("I04_RESTART_HOLD_FAILED"))
                        .set("order_id", Json::str(view.order_id.hex()))
                        .set("error", Json::str(err.to_string())),
                ),
            }
        }
        flush_core_events(&mut runtime);
    }
    // Corrupt or contradictory evidence still blocks the lane.
    let load = load_strategy_stops(&mut runtime, restart);
    if let Err(err) = load {
        runtime.stopped = true;
        runtime.send_control = "UNKNOWN_CONTROL";
        runtime.gateway.stop();
        runtime.diagnostics.append(runtime.config.status_file.with_extension("management.log"), &Json::object().set("type", Json::str("REVOCATION_STATE_INVALID")).set("detail",Json::str(err.to_string())));
    }
    // Publish the startup STOP fact (if the local durable-STOP policy produced one) to the
    // Journal. It was produced only after recovery, so it continues the durable prefix.
    flush_core_events(&mut runtime);
    client_session::advance(&mut runtime, &[]);
    capital::refresh_risk_fence(&mut runtime);
    shutdown::restore_stop(&mut runtime);
    capital::restore_workers(&mut runtime);
    if restart {
        lifecycle::resume::receipt_recovery::observe(&mut runtime);
    }
    personal::bootstrap(&mut runtime)?;
    let ready = Json::object()
        .set("status", Json::str(if economic_restore_complete {
            "READY"
        } else {
            "BLOCKED"
        }))
        .set("bind", Json::str(local_addr.to_string()))
        .set("mode", Json::str(config.mode.as_str()))
        .set("perp_margin", if config.product == Product::Perpetual
            && (config.mode != Mode::Paper || runtime.core().paper_margin_policy_source() != "UNVERIFIED") {
            runtime.core().perp_params().to_json()
        } else { Json::Null })
        .set("scope", Json::str(config.scope.as_str().to_string()))
        .set("boot_namespace", Json::str(boot.clone()))
        .set("stopped", Json::Bool(runtime.stopped))
        .set(
            "economic_restore_complete",
            Json::Bool(economic_restore_complete),
        )
        .set("recovery_correction_end", Json::int(restore.correction_end as i64))
        .set("reconciled_in_memory", Json::Bool(restore.reconciled_in_memory))
        .set("restore_reason", Json::str(restore.reason.clone()))
        .set("paper_stream_claimed", Json::Bool(paper_stream_claimed))
        .set(if client_session::native::enabled(&runtime.config) { "native_client_ids" } else { "paper_client_ids" }, client_session::status(&runtime))
        .set("restore_epoch", Json::int(epoch as i64))
        .set("previous_writer", restore.previous_writer.as_ref().map(Json::str).unwrap_or(Json::Null))
        .set("current_writer", restore.current_writer.as_ref().map(Json::str).unwrap_or(Json::Null))
        .set("started_utc_ns", Json::int(start_wall))
        .set("durable_prefix", Json::int(restore.durable_prefix as i64))
        .set(
            "recovery_approval_file",
            match &config.recovery_approval_file {
                Some(path) => Json::str(path.to_string_lossy().to_string()),
                None => Json::Null,
            },
        )
        .set(
            "market_sources",
            Json::array(
                config
                    .market_sources
                    .iter()
                    .map(MarketSource::to_json)
                    .collect(),
            ),
        )
        .set("run_id", Json::str(run_id.clone()))
        .set(
            "trace_enabled",
            Json::Bool(trace_dir.as_deref().is_some_and(|value| !value.trim().is_empty())),
        )
        .set("pid", Json::int(std::process::id() as i64));
    let ready = runtime.restore.with_proof(ready)
        .set("writer_instance_id", Json::str(writer_instance_id.clone()));
    let _ = jsonutil::save(&config.ready_file, &ready);
    write_status(&runtime);

    let mut maintenance = MaintenanceDeadline::new(Instant::now());
    loop {
        #[cfg(all(test, feature = "capital-controlled-fixtures"))]
        rv5_paused_fills::OBSERVER.with(|observer| {
            if let Some(probe) = observer.borrow().as_ref() { probe(&mut runtime); }
        });
        #[cfg(test)]
        lifecycle::overlap::poll(&runtime)?;
        #[cfg(all(test, feature = "paper-fee-fixtures"))]
        paper_recovery_cuts::continuous_first_fee(&mut runtime)?;
        // A Journal ACK or an explicit recovery operation can complete a blocked
        // startup. Resolve inherited waits before accepting another request.
        personal::bootstrap(&mut runtime)?;
        if maintenance.take_due(Instant::now()) {
            journal_retry_tick(&mut runtime);
            shutdown::advance(&mut runtime);
            #[cfg(all(feature="interval",feature="polymarket-native"))]
            if runtime.rolling.is_some() && !runtime.shutdown.active(){ controlled_series::rolling::poll(&mut runtime)?; }
            #[cfg(feature = "interval")]
            if runtime.interval_paper.is_some() && runtime.economic_restore_complete
                && (!runtime.stopped || controlled_series::awaiting_window(&runtime)) && !runtime.core().is_stopped() && !journal_admission_blocked(&runtime)
                && runtime.core().next_interval_registration().is_some_and(|due| runtime.authority.utc_now_ns()>=due)
            {
                let mono=runtime.authority.now();
                let logical=LogicalTime::new(runtime.timeline.clone(),runtime.authority.utc_now_ns());
                runtime.core_mut().stage_interval_pair(&logical,&mono)?;
                flush_core_events(&mut runtime);
            }
            protection::tick(&mut runtime);
        #[cfg(feature="interval")]
        controlled_series::check_resume(&mut runtime);
            if runtime.last_status_write.elapsed() >= Duration::from_millis(500) {
                if !runtime.economic_restore_complete && !runtime.restore.personal_review_ready && runtime.restore.reconciled_in_memory
                    && runtime.journal.durable_prefix() >= runtime.restore.correction_end
                    && runtime.journal_integrity_fault.is_none() && !runtime.journal_invalid_batch
                {
                    publish_recovery_progress(&mut runtime);
                }
                // Retry an eligible PAPER reservation when the outbox becomes idle.
                client_session::advance(&mut runtime, &[]);
                recovery_review::poll(&mut runtime);
                operator::expire_exits(&mut runtime);
                operator::finish_if_clear(&mut runtime);
                write_status(&runtime);
                runtime.last_status_write = Instant::now();
            }
            lifecycle::poll_workers(&mut runtime, &tx);
            capital::maintenance(&mut runtime);
            independent_spot::poll(&mut runtime);
            personal::advance(&mut runtime);
            durable_maintenance(&mut runtime);
            if eviction_enabled && !runtime.shutdown.active() { order_archive::retire_batch(&mut runtime); }
        }
        #[cfg(feature = "polymarket-native")]
        if let Some(redemption) = &mut managed_redemption {
            redemption.tick(&mut runtime);
            runtime.shutdown.redemption_pending = redemption.drain_pending();
        }
        risk_dispatch::schedule(&mut runtime, &urgent);
        let next = match priority_rx.try_recv() {
            Ok(event) => Ok(event),
            Err(_) => match archive_lane.next(&mut runtime) {
                Some(event) => Ok(event),
                None => rx.recv_timeout(maintenance.wait_timeout(Instant::now())),
            },
        };
        let next = match next {
            Ok(Event::ReaderIngressOverflow { session_id, frame_kind, wire_bytes }) => {
                #[cfg(feature = "interval")]
                if let Some(pin) = runtime.interval_paper.as_mut() {
                    pin.fence_series_books(None, true, &runtime.gateway);
                }
                runtime.market_stats.gap_events += 1;
                // A discarded frame may contain an execution gap even when
                // the last accepted price came from another Reader.
                independent_spot::invalidate(&mut runtime);
                let instruments: Vec<_> = runtime.execution_book_sources.iter()
                    .filter(|(_, (owner, _))| *owner == session_id)
                    .map(|(instrument, _)| instrument.clone()).collect();
                for instrument in instruments {
                    runtime.execution_books.remove(&instrument);
                    protection::loss::price(&mut runtime,&instrument);
                    runtime.execution_book_sources.remove(&instrument);
                    runtime.execution_prices.invalidate_instrument(&instrument);
                }
                write_fault(&runtime, runtime.faults.observe("READER", "SERVICE_INGRESS",
                    "DISCONNECTED", "READER_INGRESS_CAPACITY")
                    .set("last_progress", Json::object().set("last_market_cut", Json::int(runtime.last_cut_seq as i64)))
                    .set("evidence", Json::object().set("session", Json::int(session_id as i64))
                        .set("first_rejected_frame_type", Json::str(frame_kind))
                        .set("first_rejected_wire_bytes", Json::int(wire_bytes as i64))));
                Ok(Event::SessionClosed(session_id))
            }
            Ok(Event::HistoricalOrderLoaded(result)) => match archive_lane.completed(&mut runtime, result) {
                Some(event) => Ok(event),
                None => continue,
            },
            other => other,
        };
        match next {
            Ok(Event::HistoricalOrderLoaded(_)) => unreachable!("lookup completion consumed above"),
            Ok(Event::ReaderIngressOverflow { .. }) => unreachable!("Reader overflow consumed above"),
            Ok(Event::FinancialReady) => archive_lane.drained_wake(),
            Ok(Event::WritersDrained) => runtime.shutdown.writers_drained(),
            Ok(Event::ReportsDrained(result)) => runtime.shutdown.reports_drained(result),
            Ok(Event::UrgentIngressReady) => urgent.armed.store(false, Ordering::Release),
            Ok(Event::ManagedWorkerLaunched(id, ticket, result)) => lifecycle::launched(&mut runtime, id, ticket, result),
            Ok(Event::CapitalVerified(verified)) => capital::verified(&mut runtime, verified),
            Ok(Event::CapitalExtensionVerified(v)) => capital::extension::verified(&mut runtime, v),
            Ok(Event::CapitalUsdMWalletScopeChecked(deadline, evidence)) => capital::usd_m_wallet_scope_checked(&mut runtime, deadline, evidence),
            Ok(Event::CapitalUsdMFunding(revision, evidence)) => capital::usd_m_funding_result(&mut runtime, revision, evidence),
            Ok(Event::CapitalWorkerLaunched(id, ticket, result)) => capital::launched(&mut runtime, id, ticket, result),
            Ok(Event::WorkerCheckpointVerified(result)) => on_worker_checkpoint_verified(&mut runtime, result),
            Ok(Event::Session(id, message, sample)) => {
                if let Some(sample) = sample {
                    sample.dispatched();
                }
                handle_session_message(&mut runtime, id, &message);
                if runtime.shutdown.committed() { break; }
            }
            Ok(Event::VenueReport(report, mono)) =>
                handle_venue_report(&mut runtime, &mut archive_lane, report, mono),
            Ok(Event::RestoredPartialOpen(proof)) =>
                recovery_review::observed_partial(&mut runtime, proof),
            Ok(Event::RefusedCancelOpen(proof)) => {
                // The refusal and observation share a FIFO. A fill or terminal
                // may win the race. Recheck ownership and exact quantity now.
                let mono = runtime.authority.now();
                let logical = runtime.visible_time(&mono, None);
                let applied = install_refused_cancel_open(&mut runtime, &proof, &logical, &mono);
                if applied {
                    runtime.observe_scoped_responsibility(proof.order);
                    capital::refresh_risk_fence(&mut runtime);
                    flush_core_events(&mut runtime);
                } else {
                    write_fault(&runtime, runtime.faults.observe("GATEWAY", "ORDER_TRANSPORT",
                        "OBSERVED", "CANCEL_OPEN_PROOF_NOT_APPLIED")
                        .set("evidence", Json::object().set("logical_order_id", Json::str(proof.order.hex()))));
                }
            }
            Ok(Event::GatewayFact(fact)) => {
                let mono=runtime.authority.now();
                let logical=runtime.visible_time(&mono,None);
                // An ambiguous attempt fences the shared cut until Core has
                // accounted for it. A known writer fact identifies one order.
                independent_spot::writer_observed(&mut runtime, fact.logical_order_id);
                if runtime.config.mode == Mode::Paper && fact.kind == myrmeon_core::event::TransportKind::ProvenNotSent {
                    lifecycle::resume::close_failed_review(&mut runtime);
                }
                let result = order_isolation::writer_fact(&mut runtime, &fact, &logical, &mono);
                let applied = result.is_ok();
                if applied && runtime.config.mode == Mode::Paper && fact.kind == myrmeon_core::event::TransportKind::ProvenNotSent {
                    lifecycle::resume::record_unsent(&mut runtime, fact.logical_order_id);
                }
                if let Err(err) = result {
                    if runtime.core().archived_id_known(fact.logical_order_id) {
                        runtime.backpressure = true;
                    }
                    // Keep UNKNOWN/report facts: a transport fact that cannot install is
                    // recorded, never silently dropped.
                    runtime.diagnostics.append(runtime.config.status_file.with_extension("install-errors.log"),
                        &Json::object()
                            .set("kind", Json::str(fact.kind.as_str()))
                            .set("order", Json::str(fact.logical_order_id.hex()))
                            .set("writer_seq", Json::int(fact.writer_sequence as i64))
                            .set("error", Json::str(faults::reason(&err))),
                    );
                    write_fault(&runtime, runtime.faults.observe("GATEWAY", "ORDER_TRANSPORT",
                        "BLOCKED", "TRANSPORT_FACT_INSTALL_FAILED")
                        .set("evidence", Json::object().set("logical_order_id", Json::str(fact.logical_order_id.hex()))));
                } else {
                    use myrmeon_core::event::TransportKind as K;
                    let disposition = match fact.kind {
                        K::ProvenNotSent => Some(("ORDER", "PROVEN_NOT_SENT")),
                        K::CancelProvenNotSent => Some(("CANCEL", "PROVEN_NOT_SENT")),
                        K::PossiblySent => Some(("ORDER", "UNKNOWN")),
                        K::CancelPossiblySent => Some(("CANCEL", "UNKNOWN")),
                        K::CancelRefused => Some(("CANCEL", "REFUSED")),
                        _ => None,
                    };
                    if let Some((operation, disposition)) = disposition {
                        write_fault(&runtime, runtime.faults.observe("GATEWAY", "ORDER_TRANSPORT",
                            "OBSERVED", fact.kind.as_str())
                            .set("order_disposition", Json::str(disposition))
                            .set("evidence", Json::object()
                                .set("logical_order_id", Json::str(fact.logical_order_id.hex()))
                                .set("operation", Json::str(operation))
                                .set("writer_sequence", Json::int(fact.writer_sequence as i64))));
                    }
                }
                let replay = archive_lane.replaying_previous_writer();
                if !replay {
                    runtime.shutdown.applied_writer(applied, fact.writer_sequence);
                }
                archive_lane.financial_result(&mut runtime, applied, &logical, &mono);
                order_isolation::finish_writer(&mut runtime, &fact, applied, replay);
            }
            Ok(Event::RiskRecorded(result)) => risk_dispatch::complete(&mut runtime, result),
            Ok(Event::JournalWelcome(welcome)) => {
                handle_journal_welcome(&mut runtime, &welcome);
            }
            Ok(Event::JournalAckFrame(frame)) => {
                handle_journal_ack_frame(&mut runtime, &frame);
                #[cfg(all(test, feature = "paper-fee-fixtures"))]
                paper_recovery_cuts::observed_zero_ack(&runtime);
            }
            Ok(Event::JournalSessionLost) => {
                handle_journal_session_lost(&mut runtime);
            }
            Ok(Event::JournalError(reason)) => handle_journal_error(&mut runtime, reason),
            Ok(Event::GatewayLink(connected)) => {
                // The adapter enqueues verified missing reports before this recovery edge.
                // Changing transport availability does not modify any financial or STOP grant.
                runtime.gateway_disconnected = true;
                capital::refresh_risk_fence(&mut runtime);
                runtime.gateway_reconciled_prefix = connected.then(|| runtime.core().seq());
                if connected { confirm_gateway_recovery(&mut runtime); }
                else { write_fault(&runtime, runtime.faults.observe("GATEWAY", "VENUE_TRANSPORT", "INTERRUPTED", "VENUE_LINK_LOST")
                    .set("last_progress", journal_progress(&runtime))); }
                write_status(&runtime);
            }
            Ok(Event::GatewayObservation(reason)) => {
                write_fault(&runtime, runtime.faults.observe("GATEWAY", "VENUE_RECONCILIATION", "INTERRUPTED", &reason));
            }
            Ok(Event::GatewayError(reason)) => {
                runtime.shutdown.delivery.reject();
                runtime.backpressure = true;
                capital::refresh_risk_fence(&mut runtime);
                write_fault(&runtime, runtime.faults.observe("GATEWAY", "VENUE_TRANSPORT",
                    "INTERRUPTED", &reason)
                    .set("last_progress", journal_progress(&runtime)));
                runtime.diagnostics.append(runtime.config.status_file.with_extension("install-errors.log"),
                    &Json::object()
                        .set("kind", Json::str("GATEWAY")),
                );
            }
            Ok(Event::SessionAccepted(id, role, _managed_reader, stream, capital_capability, _closed)) => {
                // Only the event loop can check the current Journal-confirmed
                // grant. Shut down both socket handles before any WELCOME.
                if capital_capability.as_ref().is_some_and(|cap| !accepts_capital_session(&runtime, role, cap)) {
                    _closed.store(true, std::sync::atomic::Ordering::Release);
                    let _ = shutdown_session_socket(&stream);
                    continue;
                }
                let session = Session {
                    reader_closed:_closed,
                    #[cfg(feature="interval")]
                    managed_reader:_managed_reader,
                    capital_capability,
                    durable_accepted_cursor: None,
                    managed_adoption: false,
                    clean_restore_only: false,
                    declared_window_ns:None,
                    execution_instrument: None,
                    id,
                    role,
                    writer: SessionWriter::spawn(stream, runtime.diagnostics.writer_retirement(
                        id, runtime.config.status_file.with_extension("writer-lifecycle.jsonl"))),
                    strategy: None,
                    buy_budget_authorized:false,
                    economic_inputs: false, callback_events:false, economic_mark: Default::default(),
                    native_rules:Vec::new(),
                    ioc_authorized:true,
                    manifest_digest: None,
                    strategy_version: None,
                    program_digest: None,
                    installed_auth_generation: None,
                    ready_generation: None,
                    subscriptions: Vec::new(),
                    subscription_aliases: BTreeSet::new(),
                    subscription_channels: BTreeSet::new(),
                };
                // The WELCOME frame is queued on the session's own writer thread; the
                // service event loop never writes socket bytes.
                send_to(
                    &session,
                    &protocol::message(protocol::WELCOME)
                        .set("session", Json::int(id as i64))
                        .set("role", Json::str(role.as_str())),
                );
                runtime.sessions.insert(id, session);
                runtime.next_session = runtime.next_session.max(id + 1);
            }
            Ok(Event::SessionClosed(id)) => {
                #[cfg(feature="interval")]
                if runtime.series_worker.as_ref().is_some_and(|owner|owner.id==id) {
                    if let Some(pin)=runtime.interval_paper.as_ref() {
                        runtime.gateway.fence_series_risk(&pin.strategy,
                            runtime.pending_series.iter().map(|(_, (order, ..))|order.logical_order_id));
                        runtime.protection.refresh_after_restart();
                    }
                }
                // EOF has no final GAP frame. Invalidate only books still owned by this Reader.
                #[cfg(feature="interval")]
                if runtime.interval_paper.is_some() {
                    let ended: Vec<_>=runtime.execution_book_sources.iter()
                        .filter(|(_, (owner,_))| *owner==id)
                        .map(|(symbol,_)|symbol.clone()).collect();
                    for symbol in ended {
                        let pin=runtime.interval_paper.as_mut().unwrap();
                        if pin.pair_book_ready(&symbol).is_none(){continue}
                        pin.fence_series_books(Some(&symbol),true,&runtime.gateway);
                        runtime.execution_book_sources.remove(&symbol);
                        runtime.execution_books.remove(&symbol);
                        runtime.execution_prices.invalidate_instrument(&symbol);
                        protection::loss::price(&mut runtime,&symbol);
                        runtime.market_stats.gap_events+=1;
                    }
                }
                if let Some(session) = runtime.sessions.remove(&id) {
                    let source = match session.role {
                        PeerRole::Reader => Some("READER"),
                        PeerRole::Worker => Some("WORKER"),
                        _ => None,
                    };
                    if let Some(source) = source {
                        write_fault(&runtime, runtime.faults.observe(source, "SERVICE_SESSION",
                            "DISCONNECTED", "SESSION_ENDED_CAUSE_UNKNOWN")
                            .set("last_progress", Json::object()
                                .set("last_market_cut", Json::int(runtime.last_cut_seq as i64)))
                            .set("evidence", Json::object().set("session", Json::int(id as i64))));
                    }
                    if session.strategy.as_ref().is_some_and(|strategy| capital::managed(&runtime, strategy)) {
                        capital::detached(&mut runtime, session);
                    } else {
                        lifecycle::detached(&mut runtime, session);
                    }
                }
                runtime.worker_by_strategy.retain(|_, session| *session != id);
                runtime.reader_sources.remove(&id);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    // Shutdown is outside the event loop. Give each session a bounded opportunity to
    // drain, then interrupt unresponsive transports and reap every writer independently.
    let mut retired_writers = Vec::new();
    for (_, mut session) in std::mem::take(&mut runtime.sessions) {
        if let Some(reaper) = session.writer.drain_and_close(Duration::from_secs(2)) {
            retired_writers.push(reaper);
        }
    }
    write_status(&runtime);
    let trace = runtime.trace.take();
    drop(archive_lane);
    runtime.gateway.shutdown();
    if let Some(venue_market) = runtime.venue_market { venue_market.shutdown(); }
    for reaper in retired_writers {
        let _ = reaper.join();
    }
    if let Some(trace) = trace {
        let report = trace.finish();
        runtime.diagnostics.append(runtime.config.status_file.with_extension("management.log"),
            &Json::object()
                .set("type", Json::str("TRACE"))
                .set("run_id", Json::str(runtime.run_id.clone()))
                .set("writer", report),
        );
    }
    Ok(())
}

#[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
mod transfer_observer;

#[cfg(test)]
mod tests {
    use super::*;
    use myrmeon_core::ids::{InstrumentId, VenueId};

    // Configuration parsing only. No venue client or service is started.
    const REVIEWED_ACCOUNT: &str = r#"{
            "mode":"LIVE","account_schema":"myrmeon-account/2","bind":"127.0.0.1:1111",
            "token":"fixture","control_token":"separate","boot_file":"boot","logical_run":"run",
            "timeline":"timeline","order_deadline_ns":500000,"client_namespace":"test",
            "domain":{"venue":"binance","domain_id":"d","risk_domain":"risk","product":"SPOT",
                      "instrument":"BTCUSDT","account":"example"},
            "venue":{"adapter":"BINANCE_NATIVE_LIVE","credential_ref":"example","credential_revision":1},
            "journal":{"addr":"127.0.0.1:2222","token":"test"},"recovery":{},
            "risk_contract_version":"myrmeon-risk/2","base":"BTC","quote":"USDT",
            "fee_bps":10,"balances":{"USDT":"50"},"capital":{"policy":"FIXED_CAPITAL","cap":"50"},
            "limits":{"max_order_notional":"50","min_order_notional":"0","max_in_flight_notional":"50",
                      "max_open_orders":COUNT,"price_band_bps":null},
            "ready_file":"ready","status_file":"status","stop_file":"stop",
            "execution_authorizations":[],"allocations":[{"strategy":"desk-tickets","asset":"USDT","amount":"50"}],
            "execution_risk":{"manual_operator":"private-operator","account_watch":true},
            "account_policy":{"schema":"personal-policy/1","sources":{"capital.cap":"EXPLICIT",
                "max_order_notional":"EXPLICIT","min_order_notional":"EXPLICIT","max_in_flight_notional":"EXPLICIT",
                "max_open_orders":"SOURCE","price_band_bps":"EXPLICIT"}}
        }"#;
    #[test]
    fn account_count_live_config_preserves_zero_and_exact_integers() {
        let template = REVIEWED_ACCOUNT;
        let dir = std::env::temp_dir().join(format!("account-count-{}-{}", std::process::id(), jsonutil::now_ns()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("service.json");
        let load = |source: &str, raw: &str| {
            std::fs::write(&path, template.replace("SOURCE", source).replace("COUNT", raw)).unwrap();
            ServiceConfig::load(&path).map(|config| config.limits.max_open_orders)
        };
        for source in ["DEFAULT", "EXPLICIT", "UNKNOWN"] {
            for count in [0, 2, 9_007_199_254_740_993, i64::MAX] {
                let result = load(source, &count.to_string());
                if let Ok(expected) = usize::try_from(count) {
                    assert_eq!(result.unwrap(), expected);
                } else {
                    assert!(result.is_err());
                }
            }
        }
        for invalid in ["-1", "9223372036854775808", "null", "false", "1.5"] {
            assert!(load("DEFAULT", invalid).is_err());
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[cfg(feature = "polymarket-native")]
    #[test]
    fn l5_manual_cash_uses_wallet_scope_independently_of_limit_text() {
        let dir = std::env::temp_dir().join(format!("wallet-scope-{}-{}", std::process::id(), jsonutil::now_ns()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("service.json");
        let template = REVIEWED_ACCOUNT.replace("COUNT", "2").replace("SOURCE", "DEFAULT")
            .replace("BTCUSDT", "outcome-A").replace("BTC", "outcome-A")
            .replace("USDT", "pUSD").replace("binance", "polymarket")
            .replace("BINANCE_NATIVE_LIVE", "POLYMARKET_NATIVE_LIVE")
            .replace("SPOT", "PREDICTION_CLAIM");
        for source in ["DEFAULT", "EXPLICIT", "UNKNOWN"] {
            for cap in ["50", "50.00000000", "120", "999999999999999999.99999999"] {
                let row = template.replace(r#""capital.cap":"EXPLICIT""#, &format!(r#""capital.cap":"{source}""#))
                    .replace(r#""cap":"50""#, &format!(r#""cap":"{cap}""#));
                for (scope, expected) in [
                    ("", false), (r#""wallet_scope":"PERSONAL","#, true),
                    (r#""wallet_scope":"UNKNOWN","#, false), (r#""wallet_scope":null,"#, false),
                ] {
                    std::fs::write(&path, row.replace(r#""sources":"#, &format!(r#"{scope}"sources":"#))).unwrap();
                    let config = ServiceConfig::load(&path).unwrap();
                    assert_eq!(config.personal_wallet_cash, expected, "{source} {cap} {scope}");
                    assert_eq!(config.capital.cap, Cash::parse(cap).unwrap());
                }
            }
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn maintenance_deadline_runs_under_continuous_ingress() {
        let start = Instant::now();
        let mut timer = MaintenanceDeadline::new(start);
        let (sender, receiver) = mpsc::channel();
        for event in 1..=200 { sender.send(event).unwrap(); }
        let mut due_at = Vec::new();
        // Every receive has data, at 5ms logical spacing. No idle/Timeout branch
        // is available to drive retries or periodic status publication.
        for expected in 1..=200 {
            let now = start + Duration::from_millis(expected * 5);
            if timer.take_due(now) { due_at.push(expected * 5); }
            assert_eq!(receiver.recv_timeout(timer.wait_timeout(now)).unwrap(), expected);
        }
        assert_eq!(due_at, (1..=20).map(|n| n * 50).collect::<Vec<_>>());
        assert!(due_at.contains(&200), "the ACK retry backoff becomes eligible despite continuous messages");
        assert!(due_at.contains(&500), "periodic status receives an opportunity without an idle gap");
    }

    #[test]
    fn maintenance_deadline_bounds_idle_wait_and_does_not_catch_up_in_a_burst() {
        let start = Instant::now();
        let mut timer = MaintenanceDeadline::new(start);
        assert_eq!(timer.wait_timeout(start + Duration::from_millis(49)), Duration::from_millis(1));
        assert!(!timer.take_due(start + Duration::from_millis(49)));
        let delayed = start + Duration::from_secs(10);
        assert_eq!(timer.wait_timeout(delayed), Duration::ZERO);
        assert!(timer.take_due(delayed));
        assert!(!timer.take_due(delayed), "one delayed event-loop pass must not repeat all missed ticks");
        assert_eq!(timer.wait_timeout(delayed), Duration::from_millis(50));
    }

    fn source_binding(
        venue: &str,
        product: Product,
        channel: ChannelKind,
        depth: u32,
        scope: &str,
    ) -> SourceBinding {
        SourceBinding {
            alias: format!("{}-{}", venue, channel.as_str().to_lowercase()),
            venue: VenueId::new(venue).unwrap(),
            product,
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            channel,
            schema_version: "test-wire/1".into(),
            required_fields: vec!["bids".into(), "asks".into()],
            required_depth: depth,
            freshness_ns: 0,
            authorized_scope: scope.into(),
        }
    }

    fn market_source(venue: &str, product: Product, channels: &[ChannelKind]) -> MarketSource {
        MarketSource {
            venue: venue.into(),
            product,
            instrument: "BTCUSDT".into(),
            authorized_scope: "data:controlled:read".into(),
            channels: channels.to_vec(),
        }
    }

    pub(super) fn market_frame(sequence: usize) -> Json {
        Json::object()
            .set("type", Json::str("MARKET_CUT"))
            .set("seq", Json::int(sequence as i64))
            // A realistic frame size so OS socket buffers cannot silently absorb the whole
            // burst: the slow session's writer must really block on the socket.
            .set("pad", Json::str("x".repeat(4096)))
    }

    fn control_frame() -> Json {
        Json::object()
            .set("type", Json::str("STOP_ACK"))
            .set("status", Json::str("STOPPED"))
    }

    #[test]
    fn recovery_proof_survives_correction_ack_without_widening_authority() {
        let mut state = RestoreState { epoch: 2, personal_liability_only: true,
            reconciled_in_memory: true, ..Default::default() };
        assert_eq!(state.recovery_status(), "AWAITING_JOURNAL");
        for durable in [false, true] {
            state.restore_complete = durable;
            let projected = state.with_proof(Json::object());
            assert_eq!(projected.str_field("recovery_basis").unwrap(), "PERSONAL_LIABILITY_ONLY");
            assert!(projected.bool_field("current_resources_required").unwrap());
        }
        assert_eq!(state.recovery_status(), "LIABILITY_RECOVERED");
        assert_eq!(state.progress_reason("RESTORE_CORRECTIONS_DURABLE"), PERSONAL_RECOVERY_REASON);
        state.personal_liability_only = false;
        assert_eq!(state.progress_reason("RESTORE_CORRECTIONS_DURABLE"), "RESTORE_CORRECTIONS_DURABLE");
        assert!(state.with_proof(Json::object()).get("recovery_basis").is_none());
        assert_eq!(state.recovery_status(), "RESTORED");
    }

    #[test]
    fn market_sources_default_to_the_execution_lane() {
        let sources = parse_market_sources(
            &Json::object(),
            "sim",
            Product::Spot,
            "BTCUSDT",
        )
        .unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].scope(), "sim-BTCUSDT");
        assert!(sources[0].channels.contains(&ChannelKind::BookSnapshot));
        assert!(sources[0].channels.contains(&ChannelKind::PerpFunding));
        // Explicit public market sources are always data-scope bound.
        let configured = Json::object().set(
            "market_sources",
            Json::array(vec![Json::object()
                .set("venue", Json::str("binance-usdm"))
                .set("product", Json::str("PERP"))
                .set("instrument", Json::str("BTCUSDT"))
                .set("authorized_scope", Json::str("data:perp:read"))
                .set(
                    "channels",
                    Json::array(vec![Json::str("PERP_FUNDING")]),
                )]),
        );
        let sources =
            parse_market_sources(&configured, "sim", Product::Spot, "BTCUSDT").unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].product, Product::Perpetual);
        assert_eq!(sources[0].channels, vec![ChannelKind::PerpFunding]);
    }

    #[test]
    fn authorization_is_separate_from_execution_and_reports_named_reasons() {
        let spot = market_source(
            "binance-spot",
            Product::Spot,
            &[ChannelKind::BookSnapshot, ChannelKind::Trade],
        );
        let perp = market_source(
            "binance-usdm",
            Product::Perpetual,
            &[ChannelKind::PerpFunding, ChannelKind::PerpMark],
        );
        let sources = vec![spot, perp];
        // The Spot lane may consume authorized Perp funding market data...
        assert_eq!(
            authorize_binding_in(
                &sources,
                &source_binding(
                    "binance-usdm",
                    Product::Perpetual,
                    ChannelKind::PerpFunding,
                    0,
                    "data:controlled:read",
                )
            ),
            Ok(())
        );
        // ...but nothing here grants another product/instrument/channel/scope.
        assert_eq!(
            authorize_binding_in(
                &sources,
                &source_binding(
                    "binance-usdm",
                    Product::Perpetual,
                    ChannelKind::PerpFunding,
                    0,
                    "data:other:read",
                )
            ),
            Err("UNAUTHORIZED_DATA_SCOPE")
        );
        assert_eq!(
            authorize_binding_in(
                &sources,
                &source_binding(
                    "binance-usdm",
                    Product::Perpetual,
                    ChannelKind::Trade,
                    0,
                    "data:controlled:read",
                )
            ),
            Err("UNAUTHORIZED_CHANNEL")
        );
        assert_eq!(
            authorize_binding_in(
                &sources,
                &source_binding(
                    "binance-coinm",
                    Product::Perpetual,
                    ChannelKind::PerpFunding,
                    0,
                    "data:controlled:read",
                )
            ),
            Err("UNAUTHORIZED_SOURCE")
        );
    }

    #[test]
    fn session_writer_frames_are_the_frozen_ipc_frames() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let accept = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            SessionWriter::spawn(stream, None)
        });
        let mut client = TcpStream::connect(addr).unwrap();
        set_timeouts(&client, 10_000, 10_000).unwrap();
        let mut writer = accept.join().unwrap();
        let frame = protocol::status_report("PAPER", false, 1, 0, 0, 0, 0, 0, 0);
        assert!(writer.send_market(&frame));
        let received = read_frame(&mut client).expect("writer emits the frozen header+json frame");
        assert_eq!(received, frame);
        writer.close();
    }

    pub(super) fn writer_test_pair() -> (SessionWriter, TcpStream, TcpStream) {
        writer_test_pair_with_audit(None)
    }

    fn writer_test_pair_with_audit(audit: Option<WriterRetirementAudit>) -> (SessionWriter, TcpStream, TcpStream) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (socket, _) = listener.accept().unwrap();
        let read_clone = socket.try_clone().unwrap();
        set_timeouts(&peer, 5_000, 5_000).unwrap();
        (SessionWriter::spawn(socket, audit), peer, read_clone)
    }

    pub(super) fn assert_writer_peer_closed(peer: &mut TcpStream) {
        use std::io::Read;
        let mut byte = [0u8; 1];
        match peer.read(&mut byte) {
            Ok(0) => {},
            Err(error) if matches!(error.kind(), std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted | std::io::ErrorKind::NotConnected
                | std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::BrokenPipe) => {},
            other => panic!("peer must observe transport closure, not a timeout or data: {other:?}"),
        }
    }

    #[test]
    fn session_writer_abort_closes_socket_with_live_read_clone() {
        let (mut writer, mut peer, _read_clone) = writer_test_pair();
        assert!(writer.close(), "shutdown is attempted on the actual shared socket");
        assert_writer_peer_closed(&mut peer);
        assert!(wait_session_writer(&writer.shared, Duration::from_secs(5)), "writer completion is observed");
        assert!(!writer.send_market(&Json::object().set("seq", Json::int(1))));
        let backlog = writer.backlog();
        assert_eq!(backlog.get("writer_exited").and_then(Json::as_bool), Some(true));
        assert_eq!(backlog.get("aborted").and_then(Json::as_bool), Some(true));
    }

    #[test]
    fn session_writer_graceful_close_drains_frames_and_closes_read_clone() {
        let (mut writer, mut peer, _read_clone) = writer_test_pair();
        for seq in 0..64 {
            assert!(writer.send_market(&Json::object().set("seq", Json::int(seq))));
        }
        let reaper = writer.drain_and_close(Duration::from_secs(5)).unwrap();
        for seq in 0..64 {
            assert_eq!(read_frame(&mut peer).unwrap().int_field("seq").unwrap(), seq);
        }
        assert_writer_peer_closed(&mut peer);
        reaper.join().unwrap();
        assert!(wait_session_writer(&writer.shared, Duration::from_secs(1)));
        assert_eq!(writer.shared.metrics.discarded_market_on_close.load(Ordering::Relaxed), 0);
        assert_eq!(writer.shared.metrics.market_written.load(Ordering::Relaxed), 64);
    }

    fn queue_nonreading_writer(writer: &SessionWriter, peer: &TcpStream) {
        // Test-only: require an actually pending send rather than relying on
        // Windows' adaptive loopback buffering to fill at a particular burst size.
        #[cfg(windows)]
        {
            socket2::SockRef::from(&**writer.socket.as_ref().unwrap()).set_send_buffer_size(0).unwrap();
            socket2::SockRef::from(peer).set_recv_buffer_size(8192).unwrap();
        }
        #[cfg(not(windows))]
        let _ = peer;
        // More than the ordinary loopback TCP windows. These are legal frames, but the
        // peer deliberately never consumes them. The test never relies on a tiny header
        // write being split by the operating system.
        let frame = Json::object().set("payload", Json::str("x".repeat(128 * 1024)));
        for _ in 0..128 {
            assert!(writer.send_market(&frame));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let written = writer.shared.metrics.market_written.load(Ordering::Relaxed);
            thread::sleep(Duration::from_millis(100));
            let next = writer.shared.metrics.market_written.load(Ordering::Relaxed);
            let queued = writer.shared.outbox.lock().unwrap().market.len();
            if written == next && queued > 0 {
                #[cfg(windows)]
                if !writer.shared.metrics.overlapped_pending_now.load(Ordering::Acquire) {
                    assert!(Instant::now() < deadline, "Windows cancellation test must actually reach pending IO");
                    continue;
                }
                #[cfg(windows)]
                eprintln!("session_writer pending witnessed: total={}", writer.shared.metrics.overlapped_pending_total.load(Ordering::Relaxed));
                break;
            }
            assert!(Instant::now() < deadline, "non-reading peer must leave a stable write backlog");
        }
    }

    #[test]
    fn session_writer_abort_interrupts_nonreading_peer_without_closing_sibling() {
        let (mut writer, peer, _read_clone) = writer_test_pair();
        let (mut sibling, mut sibling_peer, _sibling_read_clone) = writer_test_pair();
        queue_nonreading_writer(&writer, &peer);
        // A half-close is the real SessionClosed trigger while the peer's receive half
        // remains open. close must interrupt that receive-side blocked writer too.
        peer.shutdown(std::net::Shutdown::Write).unwrap();
        assert!(writer.close());
        assert!(wait_session_writer(&writer.shared, Duration::from_secs(5)), "abort releases the blocked writer");
        assert!(writer.shared.metrics.discarded_market_on_close.load(Ordering::Relaxed) > 0);
        assert_eq!(writer.shared.metrics.market_bytes_queued.load(Ordering::Relaxed), 0);
        assert_eq!(writer.shared.metrics.market_enqueued_total.load(Ordering::Relaxed),
            writer.shared.metrics.market_written.load(Ordering::Relaxed)
                + writer.shared.metrics.discarded_market_on_close.load(Ordering::Relaxed));
        let frame = Json::object().set("still_alive", Json::Bool(true));
        assert!(sibling.send_market(&frame));
        assert_eq!(read_frame(&mut sibling_peer).unwrap(), frame);
        sibling.close();
    }

    #[test]
    fn session_writer_graceful_close_deadline_cancels_nonreading_peer() {
        let (mut writer, _peer, _read_clone) = writer_test_pair();
        queue_nonreading_writer(&writer, &_peer);
        let reaper = writer.drain_and_close(Duration::from_millis(50)).unwrap();
        assert!(wait_session_writer(&writer.shared, Duration::from_secs(5)), "graceful timeout must retire the writer");
        reaper.join().unwrap();
        assert_eq!(writer.backlog().get("aborted").and_then(Json::as_bool), Some(true));
        assert!(writer.shared.metrics.discarded_market_on_close.load(Ordering::Relaxed) > 0);
        assert_eq!(writer.backlog().get("close_reason").and_then(Json::as_str), Some("SHUTDOWN_DRAIN_TIMEOUT"));
    }

    #[test]
    fn session_writer_retirement_persists_abort_reason_and_discard_counts() {
        let path = std::env::temp_dir().join(format!(
            "myrmeon-session-retirement-{}-{}.jsonl", std::process::id(), jsonutil::now_ns()
        ));
        let diagnostics = Diagnostics::new();
        let (mut writer, _peer, _read_clone) = writer_test_pair_with_audit(
            diagnostics.writer_retirement(17, path.clone())
        );
        queue_nonreading_writer(&writer, &_peer);
        assert!(writer.close_with_reason("STRATEGY_STOP"));
        assert!(wait_session_writer(&writer.shared, Duration::from_secs(5)));
        drop(diagnostics); // Drains the existing diagnostics FIFO before reading evidence.
        let text = std::fs::read_to_string(&path).unwrap();
        let rows: Vec<_> = text.lines().collect();
        assert_eq!(rows.len(), 1);
        let row = Json::parse(rows[0]).unwrap();
        assert_eq!(row.str_field("type").unwrap(), "SESSION_WRITER_RETIRED");
        assert_eq!(row.int_field("session").unwrap(), 17);
        assert_eq!(row.str_field("reason").unwrap(), "STRATEGY_STOP");
        assert_eq!(row.get("writer_exited").and_then(Json::as_bool), Some(true));
        assert_eq!(row.get("aborted").and_then(Json::as_bool), Some(true));
        assert_eq!(row.int_field("market_enqueued").unwrap(), 128);
        assert!(row.int_field("discarded_market_on_close").unwrap() > 0);
        assert_eq!(row.int_field("market_enqueued").unwrap(),
            row.int_field("market_written").unwrap() + row.int_field("discarded_market_on_close").unwrap());
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn session_writer_windows_repeated_cancel_requests_retire_once() {
        for _ in 0..3 {
            let (mut writer, _peer, _read_clone) = writer_test_pair();
            queue_nonreading_writer(&writer, &_peer);
            let started = Instant::now();
            let a = writer.shared.clone();
            let b = writer.shared.clone();
            let ta = thread::spawn(move || abort_session_outbox(&a, "TEST_CANCEL"));
            let tb = thread::spawn(move || abort_session_outbox(&b, "TEST_CANCEL"));
            ta.join().unwrap();
            tb.join().unwrap();
            // Independent cancellation must work even before shutdown(Both).
            assert!(wait_session_writer(&writer.shared, Duration::from_secs(5)),
                "latched cancel signal must reap the pending operation");
            assert!(!writer.shared.metrics.overlapped_pending_now.load(Ordering::Acquire));
            assert!(writer.shared.metrics.discarded_market_on_close.load(Ordering::Relaxed) > 0);
            assert_eq!(writer.shared.metrics.market_enqueued_total.load(Ordering::Relaxed),
                writer.shared.metrics.market_written.load(Ordering::Relaxed)
                    + writer.shared.metrics.discarded_market_on_close.load(Ordering::Relaxed));
            assert_eq!(writer.backlog().get("close_reason").and_then(Json::as_str), Some("TEST_CANCEL"));
            eprintln!("session_writer repeated cancellation completion_ms={}", started.elapsed().as_millis());
            // Completion observed, join the real thread (not just a detached handle).
            writer.handle.take().unwrap().join().unwrap();
            writer.close();
        }
    }

    #[test]
    fn session_writer_healthy_slow_peer_keeps_fifo_without_abort() {
        let (mut writer, mut peer, _read_clone) = writer_test_pair();
        let payload = "p".repeat(128 * 1024);
        for seq in 0..64 {
            assert!(writer.send_market(&Json::object().set("seq", Json::int(seq)).set("payload", Json::str(&payload))));
        }
        // Active, healthy session: deliberately slow consumption, no close or
        // send timeout to force it out of the lane.
        for seq in 0..64 {
            thread::sleep(Duration::from_millis(10));
            let frame = read_frame(&mut peer).unwrap();
            assert_eq!(frame.int_field("seq").unwrap(), seq);
            assert_eq!(frame.str_field("payload").unwrap(), payload.as_str());
        }
        let reaper = writer.drain_and_close(Duration::from_secs(5)).unwrap();
        reaper.join().unwrap();
        assert_eq!(writer.shared.metrics.market_written.load(Ordering::Relaxed), 64);
        assert_eq!(writer.shared.metrics.discarded_market_on_close.load(Ordering::Relaxed), 0);
        assert_eq!(writer.backlog().get("aborted").and_then(Json::as_bool), Some(false));
        assert_writer_peer_closed(&mut peer);
    }

    #[test]
    fn session_writer_retirement_does_not_keep_diagnostics_alive() {
        let diagnostics = Diagnostics::new();
        let audit = diagnostics.writer_retirement(1, PathBuf::from("unused-writer-retirement.jsonl")).unwrap();
        let (done_tx, done_rx) = mpsc::channel();
        let dropper = thread::spawn(move || {
            drop(diagnostics);
            done_tx.send(()).unwrap();
        });
        done_rx.recv_timeout(Duration::from_secs(5))
            .expect("an outstanding writer audit must not keep the diagnostics receiver alive");
        dropper.join().unwrap();
        let (mut writer, _peer, _read_clone) = writer_test_pair();
        audit.record(&writer.shared);
        assert_eq!(audit.pending.load(Ordering::Relaxed), 0);
        assert_eq!(audit.failed.load(Ordering::Relaxed), 1);
        writer.close();
    }

    #[test]
    fn slow_worker_backlog_is_observable_and_never_blocks_other_sessions() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let total = 2000usize;
        let acceptor = thread::spawn(move || {
            let (slow, _) = listener.accept().unwrap();
            let (fast, _) = listener.accept().unwrap();
            (SessionWriter::spawn(slow, None), SessionWriter::spawn(fast, None))
        });
        let slow_client = TcpStream::connect(addr).unwrap();
        let fast_client = TcpStream::connect(addr).unwrap();
        let (mut slow_writer, mut fast_writer) = acceptor.join().unwrap();

        // Worker B (fast consumer) is unaffected by Worker A.
        let fast_handle = thread::spawn(move || {
            let mut client = fast_client;
            set_timeouts(&client, 20_000, 20_000).unwrap();
            let mut seen = Vec::new();
            while seen.len() < total {
                match read_frame(&mut client) {
                    Ok(value) => {
                        if value.str_field("type").unwrap_or("") == "MARKET_CUT" {
                            seen.push(value.int_field("seq").unwrap() as usize);
                        }
                    }
                    Err(_) => break,
                }
            }
            seen
        });

        // Burst while Worker A is not reading at all: enqueueing is non-blocking.
        let started = Instant::now();
        for sequence in 0..total {
            assert!(fast_writer.send_market(&market_frame(sequence)));
            assert!(slow_writer.send_market(&market_frame(sequence)));
        }
        let enqueue_elapsed = started.elapsed();
        assert!(
            enqueue_elapsed < Duration::from_secs(10),
            "service-thread enqueue must never wait on a slow socket: {enqueue_elapsed:?}"
        );

        // The slow Worker's backlog is observable: queued events/bytes and queue age.
        let backlog = slow_writer.backlog();
        let queued = backlog.int_field("market_queued").unwrap();
        assert!(queued > 0, "slow worker backlog is observable: {backlog:?}");
        assert!(
            backlog.int_field("peak_market_queued").unwrap() >= queued,
            "peak backlog gauge is reported"
        );
        assert!(
            backlog.int_field("market_queued_bytes").unwrap() > 0,
            "queued bytes are reported"
        );
        assert!(
            backlog.int_field("oldest_market_age_ns").unwrap() > 0,
            "oldest queued age is reported"
        );

        // STOP / Core / report frames are queued at priority and overtake the backlog.
        assert!(slow_writer.send_control(&control_frame()));

        let slow_handle = thread::spawn(move || {
            let mut client = slow_client;
            set_timeouts(&client, 20_000, 20_000).unwrap();
            let mut market = Vec::new();
            let mut control_at = None;
            while market.len() < total {
                let value = match read_frame(&mut client) {
                    Ok(value) => value,
                    Err(_) => break,
                };
                match value.str_field("type").unwrap_or("") {
                    "STOP_ACK" => control_at = Some(market.len()),
                    _ => market.push(value.int_field("seq").unwrap() as usize),
                }
            }
            (market, control_at)
        });

        let fast_seen = fast_handle.join().unwrap();
        assert_eq!(
            fast_seen,
            (0..total).collect::<Vec<_>>(),
            "Worker B receives the complete ordered burst while Worker A is blocked"
        );
        let (slow_market, control_at) = slow_handle.join().unwrap();
        assert_eq!(
            slow_market,
            (0..total).collect::<Vec<_>>(),
            "slow Worker backlog retains every market frame in order: never dropped, coalesced or latest-substituted"
        );
        let control_at = control_at.expect("STOP/control frame is delivered");
        assert!(
            control_at < total,
            "control/STOP frame overtakes the remaining market backlog (control_at={control_at})"
        );
        slow_writer.close();
        fast_writer.close();
    }
}

// ---------------------------------------------------------------------------------------
// I05 service-merge evidence: trusted real-lane installation + authenticated routing
// ---------------------------------------------------------------------------------------
//
// These exercise the exact helpers the service path uses (`core_config_from_service`,
// `trusted_domain_config`, `install_trusted_lanes`, `authenticated_session`) plus the real
// `MultiDomain` owner. The configured live ServiceConfig remains single-lane; the batch
// installation/routing path is proven with N trusted lanes here. A duplicate real-account
// route (a supposed "second domain" for one real account) is refused atomically.
#[cfg(test)]
mod i05_merge_tests {
    use super::*;
    use myrmeon_core::core::{cut_ref, proposal_for};
    use myrmeon_core::event::Action;
    use myrmeon_core::fixed::Qty;
    use myrmeon_core::ids::{
        ChannelId, DecisionKey, DecisionSlot, Digest, InstrumentId, LogicalRunId, Side, TriggerKey,
        VenueId,
    };
    use myrmeon_core::time::{AuthorityClock, AuthorityClockHandle, LogicalTime, TimelineId};

    const TIMELINE: &str = "tl-i05-service-test";

    #[test]
    fn contract_review_requires_contiguous_empty_decisions() {
        assert!(review_revision_current(4, 4, None));
        assert!(review_revision_current(4, 7, Some((4, 7))));
        assert!(review_revision_current(6, 7, Some((4, 7))));
        assert!(!review_revision_current(4, 7, None)); // new writer
        assert!(!review_revision_current(4, 8, Some((4, 7)))); // economic event after
        assert!(!review_revision_current(4, 8, Some((5, 8)))); // economic event before
        assert!(!review_revision_current(9, 8, Some((4, 8))));
    }

    #[cfg(feature = "polymarket-native")]
    mod prediction_registry {
        include!("service/prediction_registry_tests.rs");
    }

    mod operator_sim {
        include!("service/operator_sim_tests.rs");
        mod worker_eof_tests {
            include!("service/worker_eof_tests.rs");
        }
        mod shared_paper_stop_tests {
            include!("service/shared_paper_stop_tests.rs");
        }
        include!("service/journal_admission_tests.rs");
        mod paper_client_renewal {
            include!("service/client_session/renewal_tests.rs");
        }
        mod paper_client_handoff {
            include!("service/client_session/handoff_tests.rs");
        }
        include!("service/account_format_tests.rs");
        include!("service/exit_journal_tests.rs");
        include!("service/exit_guard_tests.rs");
        include!("service/risk_dispatch_tests.rs");
    }

    #[test]
    fn paper_split_settlement_policy_is_pinned_before_first_fill() {
        let mut config = service_config("fee-policy", "simulated", "BTCUSDT");
        let old = config.epoch_record(1);
        assert!(old.get("paper_fee_policy").is_none());
        config.split_buy_fee = true;
        let pinned = config.epoch_record(1);
        assert_eq!(pinned.str_field("paper_fee_policy"), Ok("SPLIT_BUY_TERMINAL_V1"));
        assert_eq!(pinned, old.set("paper_fee_policy", Json::str("SPLIT_BUY_TERMINAL_V1")));
        let dir = std::env::temp_dir().join(format!("fee-policy-{}-{}", std::process::id(), jsonutil::now_ns()));
        std::fs::create_dir(&dir).unwrap();
        config.status_file = dir.join("status.json");
        let path = config.status_file.with_extension("epoch");
        std::fs::write(&path, pinned.canonical_bytes()).unwrap();
        assert_eq!(config.read_epoch().unwrap(), 1);
        config.split_buy_fee = false;
        assert!(config.read_epoch().is_err());
        assert_eq!(std::fs::read(&path).unwrap(), pinned.canonical_bytes());
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn account_format_rejects_retired_openings_and_preserves_epoch_evidence() {
        let live = Json::object().set("mode", Json::str("LIVE"));
        assert!(ServiceConfig::require_current_opening(&live).unwrap_err().to_string().contains("REINITIALIZE_REQUIRED"));
        let current = live.set("account_schema", Json::str(ACCOUNT_SCHEMA));
        ServiceConfig::require_current_opening(&current).unwrap();
        for mode in ["PAPER", "LIVE_CONTROLLED", "LIVE"] {
            let old = current.clone().set("mode", Json::str(mode)).set("capital_management", Json::Bool(false));
            assert!(ServiceConfig::require_current_opening(&old).unwrap_err().to_string().contains("REINITIALIZE_REQUIRED"));
        }
        let mut config = service_config("format", "synthetic", "BTCUSDT");
        let dir = std::env::temp_dir().join(format!("account-format-{}-{}", std::process::id(), jsonutil::now_ns()));
        std::fs::create_dir(&dir).unwrap();
        config.status_file = dir.join("status.json");
        config.opening_book = Some(OpeningBook::DeskTickets);
        let (owner, version) = crate::history::live_identity(&dir, &config).unwrap();
        assert_eq!(owner.as_str(), "desk-tickets");
        assert!(version.is_none());
        config.opening_book = None;
        assert!(crate::history::live_identity(&dir, &config).is_err());
        let path = config.status_file.with_extension("epoch");
        assert_eq!(config.read_epoch().unwrap(), 0);
        std::fs::write(&path, b"7").unwrap();
        assert!(config.read_epoch().unwrap_err().to_string().contains("REINITIALIZE_REQUIRED"));
        assert_eq!(std::fs::read(&path).unwrap(), b"7");
        let current = config.epoch_record(7).canonical_bytes();
        std::fs::write(&path, &current).unwrap();
        assert_eq!(config.read_epoch().unwrap(), 7);
        config.account_origin = Digest::of(b"other account");
        assert!(!config.read_epoch().unwrap_err().to_string().contains("REINITIALIZE_REQUIRED"));
        assert_eq!(std::fs::read(&path).unwrap(), current);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn service_config(risk_domain: &str, account: &str, instrument: &str) -> ServiceConfig {
        let strategy = format!("strategy-{risk_domain}");
        ServiceConfig {
            #[cfg(feature = "interval")]
            interval_paper: None,
            #[cfg(feature="interval")]
            rolling_source: None,
            #[cfg(feature="interval")]
            rolling_opening: None,
            perp_margin: Default::default(),
            perp_hedge_mode: false,
            perp_execution_policies: Vec::new(),
            cut_deadline_ns: 5_000_000_000,
            execution_authorizations:Vec::new(),            fixed_usdm_books:false, spot_instruments: Default::default(),
            spot_fees: Default::default(),
            mode: Mode::Paper,
            bind: "127.0.0.1:0".into(),
            token: "test-token".into(),
            control_token: "test-control".into(),
            boot_file: PathBuf::from("boot-i05"),
            logical_run: "paper-i05".into(),
            timeline: TIMELINE.into(),
            domain_id: format!("dom-{risk_domain}"),
            risk_domain: risk_domain.into(),
            venue_name: "sim".into(),
            account: account.into(),
            instrument: instrument.into(),
            product: Product::Spot,
            base: "BTC".into(),
            quote: "USDT".into(),
            fee_bps: Bps(10),
            limits: RiskLimits {
                max_order_notional: Cash::parse("100000").unwrap(),
                min_order_notional: Cash::parse("1").unwrap(),
                max_in_flight_notional: Cash::parse("200000").unwrap(),
                max_open_orders: 64,
                max_position_notional: Cash::ZERO,
                max_account_position_notional: Cash::ZERO,
                price_band_bps: Some(Bps::ONE_HUNDRED_PERCENT),
            },
            capital: CapitalAuthorization::fixed(Cash::parse("100000").unwrap()),
            client_namespace: format!("{risk_domain}.run"),
            order_deadline_ns: 60_000_000_000,
            risk_contract_version: "risk/1".into(),
            personal_wallet_cash:false,
            execution_risk:None,
            balances: vec![("USDT".into(), Cash::parse("10000").unwrap())],
            allocations: vec![(
                strategy.clone(),
                "USDT".into(),
                Cash::parse("5000").unwrap(),
            )],
            inventory: Vec::new(),
            live_config_digest: None,
            paper_service_digest: None,
            live_opening_digest: None,
            account_origin: Digest::ZERO,
            split_buy_fee: false,
            live_programs: BTreeMap::new(),
            live_strategy_expiries: BTreeMap::new(),
            single_contract: None,
            venue_addr: "127.0.0.1:1".into(),
            venue_token: "venue-token".into(),
            binance: None,
            polymarket:None,
            journal_addr: "127.0.0.1:2".into(),
            journal_token: "journal-token".into(),
            ready_file: PathBuf::from("ready.json"),
            status_file: PathBuf::from("status.json"),
            stop_file: PathBuf::from("stop.json"),
            allow_auto_recovery: false,
            rate_capacity: 100,
            rate_refill_per_second: 100,
            scope: ScopeId::new(format!("sim-{instrument}")).unwrap(),
            recovery: None,
            recovery_approval_file: None,
            strategy_management: None,
            opening_book: None,
            controlled_spot_digest: None,
            controlled_prediction_digest: None,
            #[cfg(feature = "capital-controlled-fixtures")]
            capital_fixture: None,
            market_sources: Vec::new(),
        }
    }

    #[cfg(feature="interval")]
    #[test]
    fn interval_watch_keeps_held_expired_claims_across_a_full_day() {
        use myrmeon_core::core::IntervalPair;
        use crate::account_watch::{expired_flat,Snapshot};
        let mut c=service_config("day","synthetic","asset-0-0");
        c.product=Product::PredictionClaim;
        c.mode=Mode::Live;
        c.venue_name="polymarket".into();
        c.quote="pUSD".into();
        c.base=c.instrument.clone();
        c.spot_instruments.insert("asset-0-1".into(),("asset-0-1".into(),Default::default()));
        let tl=TimelineId::new(TIMELINE).unwrap();
        let mut core=configured_core(&c,&tl).unwrap();
        let clock=AuthorityClockHandle::new("test-day");
        let pair=|i:i64|IntervalPair{
            condition:format!("condition-{i}"),start_ns:(i+1)*1000,end_ns:(i+2)*1000,
            instruments:[0,1].map(|n|InstrumentId::new(format!("asset-{i}-{n}")).unwrap()),
            assets:[0,1].map(|n|(i*2+n+1).to_string())
        };
        core.prepare_rolling_pairs(StrategyId::new("synthetic").unwrap(),Digest::of(b"day"),pair(0),289000).unwrap();
        for i in 1..288 {
            core.queue_discovered_pair(pair(i),format!("proof-{i}")).unwrap();
            core.stage_interval_pair(&LogicalTime::new(tl.clone(),i*1000),&clock.now()).unwrap();
            let event=core.drain_events().pop().unwrap();
            core.acknowledge_interval_pair(&event).unwrap();
        }
        let held=AssetId::new("asset-1-1").unwrap();
        core.install_balance(&held,Cash::parse("1").unwrap()).unwrap();
        let mut all=Snapshot{retired:expired_flat(&core,0),..Default::default()};
        assert!(all.retired.is_empty());
        for a in &core.config().descriptor.settlement_assets {
            all.balance(a.as_str(),core.ledger().total(a).unwrap(),Cash::ZERO).unwrap();
        }
        assert_eq!(all.balances.len(),577);
        assert_eq!(all.compare(&core,None).unwrap(),None);
        all.balances.remove("asset-16-0");
        assert!(all.compare(&core,None).is_err());
        let mut view=Snapshot{retired:expired_flat(&core,287001),..Default::default()};
        assert_eq!(view.retired.len(),569);
        for name in ["asset-1-1","asset-286-0","asset-287-1"] {assert!(!view.retired.contains(name));}
        for a in &core.config().descriptor.settlement_assets {
            if !view.retired.contains(a.as_str()){
                view.balance(a.as_str(),core.ledger().total(a).unwrap(),Cash::ZERO).unwrap();
            }
        }
        assert_eq!(view.compare(&core,None).unwrap(),None);
        view.balances.remove(held.as_str());
        assert!(view.compare(&core,None).is_err());
        view.retired.insert(held.as_str().into());
        assert!(view.compare(&core,None).is_err());
    }

    #[test]
    fn independent_sale_lane_requires_matching_adapter_and_opening() {
        // Parse configuration only. No account is opened or contacted.
        let mut config = service_config("isolated", "book_7", "BTCUSDT");
        let reference = Json::object()
            .set("credential_ref", Json::str("book_7"))
            .set("credential_revision", Json::int(2));
        let local = reference.clone().set("adapter", Json::str("BINANCE_NATIVE_LOOPBACK"))
            .set("addr", Json::str("127.0.0.1:8001")).set("ca_der", Json::str("unused"));
        config.venue_name = "binance".into();
        config.mode = Mode::LiveControlled;
        config.binance = crate::binance::NativeConfig::from_target(&local, None).unwrap();
        config.account_origin = Digest::of(b"origin");
        config.controlled_spot_digest = Some(Digest::of(b"local"));
        assert!(!independent_spot::approved_lane(&config));
        config.opening_book = Some(OpeningBook::Static(strategy_of(&config)));
        assert!(independent_spot::approved_lane(&config));
        config.opening_book = Some(OpeningBook::DeskTickets);
        assert!(independent_spot::approved_lane(&config));
        config.mode = Mode::Live;
        config.live_config_digest = Some(Digest::of(b"native"));
        config.live_opening_digest = Some(config.account_origin);
        config.controlled_spot_digest = None;
        assert!(!independent_spot::approved_lane(&config));
        let official = reference.set("adapter", Json::str("BINANCE_NATIVE_LIVE"));
        config.binance = crate::binance::NativeConfig::from_target(
            &official, Some(crate::native_http::ProductionVenue::BinanceSpot),
        ).unwrap();
        assert!(independent_spot::approved_lane(&config));
        config.live_opening_digest = Some(Digest::of(b"other"));
        assert!(!independent_spot::approved_lane(&config));
        config.mode = Mode::LiveControlled;
        config.live_opening_digest = None;
        config.live_config_digest = None;
        config.controlled_spot_digest = Some(Digest::of(b"local"));
        assert!(!independent_spot::approved_lane(&config));
    }

    #[test]
    fn operator_recovery_requires_exact_private_binding() {
        let mut config = service_config("owner", "synthetic", "TEST");
        let timeline = TimelineId::new(TIMELINE).unwrap();
        let mut core = prepare_core(&config, &timeline);
        let owner = strategy_of(&config);
        let clock = AuthorityClockHandle::new("operator-restart");
        let before = core.to_state_json();
        core.drain_events();
        let record = Json::object().set("strategy",Json::str(owner.as_str()))
            .set("contract",Json::str("operator-example")).set("state",Json::str("REDUCING"))
            .set("started_ns",Json::int(1));
        core.change_risk("manual-reducing",0,"local-operator","REDUCE_ONLY",None,record,
            &LogicalTime::new(timeline,1), &clock.now()).unwrap();
        let mut recovered = EconomicCore::from_state_json(&before).unwrap();
        recovered.replay_events(&core.drain_events()).unwrap();
        assert!(operator::restore(&config,&recovered).is_err());
        config.product=Product::PredictionClaim;
        config.polymarket=Some(Json::object());
        config.mode=Mode::LiveControlled;
        config.execution_authorizations.push(myrmeon_core::strategy::ExecutionAuthorization::new(
            "operator-example", owner.clone(),"1",Digest::of(b"synthetic"),1,1).unwrap());
        config.execution_risk=Some(Json::object().set("manual_operator",Json::str("operator-example")));
        assert_eq!(operator::restore(&config,&recovered).unwrap(),Some(owner));
        config.execution_authorizations[0].authorization_ref="operator-other".into();
        assert!(operator::restore(&config,&recovered).is_err());
    }

    fn strategy_of(config: &ServiceConfig) -> StrategyId {
        StrategyId::new(config.allocations[0].0.clone()).unwrap()
    }

    #[test]
    fn consolidated_price_expiry_matches_old_retain() {
        let timeline = TimelineId::new("expiry-test").unwrap();
        let a = InstrumentId::new("BTCUSDT").unwrap();
        let b = InstrumentId::new("ETHUSDT").unwrap();
        let id = |n: usize| Digest::of(format!("price-{n}").as_bytes());
        let row = |instrument: &InstrumentId, deadline: i64| {
            let mut cut = cut_ref("sim-BTCUSDT", 1, &timeline).unwrap();
            cut.original_deadline_ns = deadline;
            ExecutionPrice { instrument: instrument.clone(), price: Price::parse("1").unwrap(),
                cut, market: None, book: None, paper_best_ask: None }
        };
        let mut cache = ExecutionPriceCache::default();
        let mut old = BTreeMap::new();
        for n in 0..64 {
            let v = row(if n % 2 == 0 { &a } else { &b }, n as i64);
            old.insert(id(n), v.clone());
            cache.insert(id(n), v);
        }
        // Replace the same evidence key across instruments and expiration times.
        let replacement = row(&b, 100);
        old.insert(id(2), replacement.clone());
        cache.insert(id(2), replacement);
        for at in [0, 8, 9, 32, 100] {
            cache.expire_before(&a, at);
            old.retain(|_, v| v.instrument != a || v.cut.original_deadline_ns >= at);
            assert_eq!(cache.prices.keys().collect::<Vec<_>>(), old.keys().collect::<Vec<_>>());
        }
        cache.invalidate_instrument(&b);
        old.retain(|_,v| v.instrument != b);
        assert_eq!(cache.prices.keys().collect::<Vec<_>>(), old.keys().collect::<Vec<_>>());
        assert!(cache.expiry.is_empty());
    }

    #[test]
    fn queued_decision_can_revalue_inventory_without_moving_its_pin() {
        let timeline = TimelineId::new("owner-clock").unwrap();
        let mut newer = cut_ref("sim-BTCUSDT", 2, &timeline).unwrap();
        newer.logical_time = LogicalTime::new(timeline.clone(), 110);
        newer.available_at_ns = 112;
        newer.original_deadline_ns = 120;
        let trigger = LogicalTime::new(timeline.clone(), 100);
        let visible = |horizon, now| valuation_time(&newer, &timeline, horizon, now);
        assert!(!protocol::execution_cut_visible_at(&newer, &trigger));
        assert_eq!(visible(100, 111), None);
        assert_eq!(visible(100, 112), Some(112));
        assert_eq!(visible(100, 120), Some(120));
        assert_eq!(visible(100, 121), None);
        assert_eq!(visible(115, 100), None);
        assert_eq!(visible(115, 111), None);
        assert_eq!(visible(115, 112), Some(115));
        assert_eq!(visible(121, 112), None);
        assert_eq!(valuation_time(&newer, &TimelineId::new("other").unwrap(), 100, 113), None);
        assert_eq!(trigger.ticks_ns, 100);
    }

    #[test]
    fn typed_execution_ticket_preserves_observation_and_exact_pin() {
        let timeline = TimelineId::new("typed-test").unwrap();
        let cut = cut_ref("sim-BTCUSDT", 1, &timeline).unwrap();
        let pin = Digest::of(b"price evidence");
        let wrong = Digest::of(b"another evidence");
        let at = cut.original_deadline_ns + 1;
        let payload = Json::object().set("execution_observed_ns", Json::int(at))
            .set("execution_timeline", Json::str(timeline.as_str()))
            .set("execution_ref", Json::str(pin.hex()));
        let (time, parsed) = typed_execution_evidence(&payload,&cut).unwrap();
        assert_eq!(time.ticks_ns,at);
        assert!(!protocol::execution_cut_visible_at(&cut,&time));
        assert!(typed_execution_matches(parsed,&[pin]));
        assert!(!typed_execution_matches(parsed,&[wrong]));
        assert!(!typed_execution_matches(parsed,&[]));
        assert!(!typed_execution_matches(parsed,&[pin,wrong]));
        let absent = payload.clone().set("execution_ref", Json::Null);
        assert!(!typed_execution_matches(typed_execution_evidence(&absent,&cut).unwrap().1,&[pin]));
        assert!(typed_execution_evidence(&Json::object(),&cut).is_none());
        assert!(typed_execution_evidence(&payload.clone().set("execution_timeline", Json::str("wrong")),&cut).is_none());
        assert!(typed_execution_evidence(&payload.set("execution_observed_ns", Json::int(cut.available_at_ns - 1)),&cut).is_none());
    }

    #[test]
    fn controlled_venue_binds_opaque_instruments_and_account_to_settlement_units() {
        let mut cfg = service_config("risk", "account", "opaque-A");
        cfg.spot_instruments.insert("opaque-B".into(), ("ETH".into(), BTreeSet::new()));
        let binding = Json::parse(r#"{"venue":"sim","account":"account","product":"SPOT",
            "quote":"USDT","base_by_instrument":{"opaque-A":"BTC","opaque-B":"ETH"}}"#).unwrap();
        cfg.verify_venue_binding(&binding).unwrap();
        assert!(cfg.verify_venue_binding(&binding.clone().set("quote", Json::str("BTC"))).is_err());
        assert!(cfg.verify_venue_binding(&binding.clone().set("product", Json::str("PERP"))).is_err());
        assert!(cfg.verify_venue_binding(&binding.clone().set("account", Json::str("other"))).is_err());
        cfg.spot_instruments.get_mut("opaque-B").unwrap().0 = "X".into();
        assert!(cfg.verify_venue_binding(&binding).is_err());
    }

    /// Prepare the opening-state Core exactly like `run` does before installing the lane.
    fn prepare_core(config: &ServiceConfig, timeline: &TimelineId) -> EconomicCore {
        let mut core = EconomicCore::new(
            core_config_from_service(config).unwrap(),
            timeline.clone(),
        )
        .unwrap();
        core.set_auth_generation(1);
        for (asset, amount) in &config.balances {
            core.install_balance(&AssetId::new(asset.clone()).unwrap(), *amount)
                .unwrap();
        }
        for (strategy, asset, amount) in &config.allocations {
            core.allocate(
                &StrategyId::new(strategy.clone()).unwrap(),
                &AssetId::new(asset.clone()).unwrap(),
                *amount,
            )
            .unwrap();
        }
        for (strategy, asset, qty, cost) in &config.inventory {
            core.allocate_inventory(
                &StrategyId::new(strategy.clone()).unwrap(),
                &AssetId::new(asset.clone()).unwrap(),
                *qty,
                *cost,
            )
            .unwrap();
        }
        core
    }

    #[test]
    #[ignore = "requires a completed isolated verify_current_joint_financial.py process run"]
    fn current_joint_pg_and_venue_restore_agrees_with_independent_fifo_at_every_open_lot() {
        let run = PathBuf::from(std::env::var_os("MYRMEON_C4_JOINT_RUN").expect("MYRMEON_C4_JOINT_RUN"));
        let service = ServiceConfig::load(&run.join("configs/service.json")).unwrap();
        let recovery = build_recovery_config(&service).unwrap();
        // A disposable fixture may explicitly select the isolated test port.
        let expected_port = match std::env::var("MYRMEON_TEST_PG_PORT").as_deref() {
            Ok("55436") => 55436,
            Ok("55432") | Err(std::env::VarError::NotPresent) => 55432,
            _ => panic!("unexpected joint fixture port"),
        };
        assert_eq!((recovery.pg.host.as_str(), recovery.pg.port), ("127.0.0.1", expected_port));
        let oracle = jsonutil::load(&run.join("verified.json")).unwrap();
        let timeline = TimelineId::new(service.timeline.clone()).unwrap();
        let mut core = prepare_core(&service, &timeline);
        let restored = recovery::restore_economic_state(&recovery, &mut core, 2).unwrap();
        assert!(restored.restore_complete, "{}", restored.reason);
        assert_eq!(restored.durable_prefix, oracle.int_field("journal_events").unwrap() as u64);
        assert_eq!(core.orders().count(), oracle.int_field("orders").unwrap() as usize);
        assert!(core.orders().all(|(_, order)| !core.order_obligation_open(order)));
        let strategy = StrategyId::new(service.allocations[0].0.clone()).unwrap();
        let book = core.ledger().strategy(&strategy).unwrap();
        let decimal = |key| Cash::parse(oracle.str_field(key).unwrap()).unwrap();
        for (asset, key) in [(core.config().base.clone(),"settled_base"), (core.config().quote.clone(),"settled_quote")] {
            let balance = book.assets.balance(&asset);
            assert_eq!(balance.free, decimal(key));
            assert_eq!((balance.reserved,balance.settlement_due), (Cash::ZERO,Cash::ZERO));
        }
        assert_eq!(book.fees_paid, decimal("quote_fees"));
        assert_eq!(book.realized_pnl, decimal("realized_pnl"));
        let lots = oracle.get("fifo_lots").unwrap().as_array().unwrap();
        assert_eq!(book.lots.len(), lots.len());
        for (lot, expected) in book.lots.iter().zip(lots) {
            assert_eq!(lot.asset, core.config().base);
            assert_eq!(lot.qty, Cash::parse(expected.str_field("qty").unwrap()).unwrap());
            assert_eq!(lot.cost, Cash::parse(expected.str_field("cost").unwrap()).unwrap());
        }
        println!("PG durable prefix {}, terminal orders {}, recovered FIFO lots {}, fees {}, realized PnL {}",
            restored.durable_prefix, core.orders().count(), book.lots.len(), book.fees_paid, book.realized_pnl);
    }

    fn install_lanes(
        configs: &[ServiceConfig],
    ) -> Result<(MultiDomain, Vec<RiskDomainId>, TimelineId)> {
        let timeline = TimelineId::new(TIMELINE)?;
        let mut domains = MultiDomain::new("myrmeon-trading-service-i05-test", timeline.clone())?;
        let trusted = configs
            .iter()
            .map(trusted_domain_config)
            .collect::<Result<Vec<_>>>()?;
        let installed = install_trusted_lanes(&mut domains, trusted)?;
        for (index, domain) in installed.iter().enumerate() {
            let core = prepare_core(&configs[index], &timeline);
            domains.replace_core(domain, core)?;
        }
        Ok((domains, installed, timeline))
    }

    fn proposal_for_lane(
        config: &ServiceConfig,
        slot: u32,
        price: &str,
        qty: &str,
    ) -> DecisionProposal {
        let timeline = TimelineId::new(TIMELINE).unwrap();
        let strategy = strategy_of(config);
        let scope = format!("{}-{}", config.venue_name, config.instrument);
        let trigger = TriggerKey {
            mode: Mode::Paper,
            logical_run: LogicalRunId::new(config.logical_run.clone()).unwrap(),
            scope: ScopeId::new(scope.clone()).unwrap(),
            schedule_digest: Digest::of(b"i05-service-schedule"),
            channel: ChannelId::new("trade").unwrap(),
            canonical_occurrence_key: format!("trade:{slot}"),
        };
        let decision_key = DecisionKey {
            strategy_id: strategy.clone(),
            strategy_version: "1".into(),
            trigger_digest: trigger.digest(),
            predecessor_revision: 0,
            decision_slot: DecisionSlot(slot),
        };
        let cut = cut_ref(&scope, slot as u64 + 1, &timeline).unwrap();
        proposal_for(
            decision_key,
            trigger,
            cut,
            strategy,
            LogicalRunId::new(config.logical_run.clone()).unwrap(),
            1,
            0,
            vec![Action::PlaceIoc {
                venue: VenueId::new(config.venue_name.clone()).unwrap(),
                instrument: InstrumentId::new(config.instrument.clone()).unwrap(),
                product: config.product,
                side: Side::Buy,
                price: Price::parse(price).unwrap(),
                qty: Qty::parse(qty).unwrap(),
            }],
        )
    }

    fn place_actions(config: &ServiceConfig, instrument: &str, venue: &str) -> Vec<Action> {
        vec![Action::PlaceIoc {
            venue: VenueId::new(venue.to_string()).unwrap(),
            instrument: InstrumentId::new(instrument.to_string()).unwrap(),
            product: config.product,
            side: Side::Buy,
            price: Price::parse("100").unwrap(),
            qty: Qty::parse("1").unwrap(),
        }]
    }

    #[test]
    fn single_configured_domain_installs_real_lane_and_authorizes_configured_strategies() {
        let config = service_config("risk-i05-a", "acct-i05-a", "BTCUSDT");
        let (domains, installed, _timeline) =
            install_lanes(std::slice::from_ref(&config)).unwrap();
        assert_eq!(installed.len(), 1);
        assert_eq!(domains.domains().count(), 1);
        let lane = domains.lane(&installed[0]).expect("installed lane");
        // The prepared/recovered Core (opening state) was substituted into the real lane.
        let quote = lane
            .core()
            .ledger()
            .strategy(&strategy_of(&config))
            .expect("strategy book")
            .assets
            .balance(&AssetId::new("USDT").unwrap());
        assert_eq!(quote.free.to_canonical(), "5000");
        assert_eq!(lane.route().account.as_str(), "acct-i05-a");
        assert_eq!(
            lane.core().config().descriptor.instrument.as_str(),
            "BTCUSDT"
        );
        assert_eq!(
            domains.authorized_strategies(&installed[0]),
            vec![strategy_of(&config)]
        );
        // The trusted authenticated session uses the transport session id + trusted account
        // and lane generation, not a Worker-declared domain.
        let session = authenticated_session(&config, 7, &strategy_of(&config), 1).unwrap();
        assert_eq!(session.account.as_str(), "acct-i05-a");
        assert_eq!(session.session_identity, "transport-session:7");
        let proposal = proposal_for_lane(&config, 0, "100", "1");
        assert_eq!(
            domains.route_authenticated(&session, &proposal).unwrap(),
            installed[0]
        );
    }

    #[test]
    fn multi_domain_trusted_install_proves_n_lanes_and_rejects_wrong_worker_domains() {
        // Two real accounts => two independent authoritative ledgers (never an API-key alias).
        let a = service_config("risk-i05-a", "acct-i05-a", "BTCUSDT");
        let b = service_config("risk-i05-b", "acct-i05-b", "BTCUSDT");
        let (mut domains, installed, _timeline) = install_lanes(&[a.clone(), b.clone()]).unwrap();
        assert_eq!(domains.domains().count(), 2);
        assert_eq!(installed.len(), 2);

        let session_a = authenticated_session(&a, 11, &strategy_of(&a), 1).unwrap();
        let session_b = authenticated_session(&b, 12, &strategy_of(&b), 1).unwrap();
        let proposal_a = proposal_for_lane(&a, 0, "100", "1");
        let proposal_b = proposal_for_lane(&b, 1, "100", "1");
        assert_eq!(
            domains.route_authenticated(&session_a, &proposal_a).unwrap(),
            installed[0]
        );
        assert_eq!(
            domains.route_authenticated(&session_b, &proposal_b).unwrap(),
            installed[1]
        );

        // Wrong real scope from an authenticated session: wrong instrument, wrong venue,
        // wrong strategy tag, wrong real account, stale authorization generation.
        let mut wrong_instrument = proposal_a.clone();
        wrong_instrument.actions = place_actions(&a, "ETHUSDT", "sim");
        assert!(domains
            .route_authenticated(&session_a, &wrong_instrument)
            .is_err());
        let mut wrong_venue = proposal_a.clone();
        wrong_venue.actions = place_actions(&a, "BTCUSDT", "elsewhere");
        assert!(domains
            .route_authenticated(&session_a, &wrong_venue)
            .is_err());
        assert!(domains
            .route_authenticated(&session_a, &proposal_b)
            .is_err());
        let wrong_account = AuthenticatedSession::new(
            strategy_of(&a),
            "transport-session:13",
            AccountId::new("acct-i05-b").unwrap(),
            1,
        )
        .unwrap();
        assert!(domains
            .route_authenticated(&wrong_account, &proposal_a)
            .is_err());
        let mut stale = proposal_a.clone();
        stale.auth_generation = 2;
        assert!(domains.route_authenticated(&session_a, &stale).is_err());

        // A rejected route installs no economic responsibility in either lane.
        assert_eq!(
            domains
                .lane(&installed[0])
                .unwrap()
                .core()
                .orders()
                .count(),
            0
        );
        assert_eq!(
            domains
                .lane(&installed[1])
                .unwrap()
                .core()
                .orders()
                .count(),
            0
        );

        // Correct authenticated admissions land in their own lane and keep separate streams.
        let logical = LogicalTime::new(TimelineId::new(TIMELINE).unwrap(), 1_000);
        let clock = AuthorityClockHandle::new("boot-i05-service-test");
        let admission_a = domains
            .admit_authenticated(
                &session_a,
                &proposal_a,
                &logical,
                &clock.now(),
                Some(Price::parse("100").unwrap()),
            )
            .unwrap();
        assert_eq!(admission_a.risk_domain, installed[0]);
        assert_eq!(
            admission_a.admission.disposition(),
            &myrmeon_core::event::Disposition::Accepted
        );
        let admission_b = domains
            .admit_authenticated(
                &session_b,
                &proposal_b,
                &logical,
                &clock.now(),
                Some(Price::parse("100").unwrap()),
            )
            .unwrap();
        assert_eq!(admission_b.risk_domain, installed[1]);
        assert_eq!(domains.metrics().authenticated_routed_decisions, 2);
        let batches = domains.drain_events();
        assert_eq!(batches.len(), 2, "one batch per independent Journal stream");
        for batch in &batches {
            assert_eq!(
                batch.journal_stream_id,
                myrmeon_core::multidomain::journal_stream_id(&batch.risk_domain)
            );
            assert!(batch
                .events
                .iter()
                .all(|event| event.domain_id == batch.risk_domain));
        }
        assert!(batches.iter().any(|batch| batch.risk_domain == installed[0]));
        assert!(batches.iter().any(|batch| batch.risk_domain == installed[1]));
    }

    #[test]
    fn perpetual_service_registration_has_one_real_margin_owner_and_preserves_spot_sharing() {
        let mut perp=service_config("margin-one","account-futures","BTCUSDT-PERP");
        perp.product=Product::Perpetual;
        perp.allocations=vec![("alpha".into(),"USDT".into(),Cash::parse("100").unwrap()),("beta".into(),"USDT".into(),Cash::parse("100").unwrap())];
        perp.inventory.clear();
        assert!(trusted_lane_for_boot(&perp,false).is_err());
        let (legacy,read_only)=trusted_lane_for_boot(&perp,true).unwrap();
        assert!(read_only && legacy.authorizations.is_empty());
        let identity=Json::object().set("account",Json::str("futures-account"));
        assert!(validate_margin_account(Product::Perpetual,&identity).is_ok());
        assert!(validate_margin_account(Product::Perpetual,&identity.clone().set("margin_account",Json::str("futures-account"))).is_ok());
        assert!(validate_margin_account(Product::Perpetual,&identity.set("margin_account",Json::str("shared-parent"))).is_err());
        let mut domains=MultiDomain::new("registration",TimelineId::new(TIMELINE).unwrap()).unwrap();
        let failed=install_trusted_lanes(&mut domains,vec![trusted_domain_config(&perp).unwrap()]).unwrap_err();
        assert!(failed.to_string().contains("one authorized strategy"));
        assert_eq!(domains.domains().count(),0);
        let mut spot=service_config("spot-one","account-spot","BTCUSDT");
        spot.allocations=perp.allocations.clone();spot.inventory.clear();
        let spot_id=install_trusted_lanes(&mut domains,vec![trusted_domain_config(&spot).unwrap()]).unwrap().remove(0);
        assert_eq!(domains.authorized_strategies(&spot_id).len(),2);
        perp.allocations.pop();
        let perp_id=install_trusted_lanes(&mut domains,vec![trusted_domain_config(&perp).unwrap()]).unwrap().remove(0);
        assert_eq!(domains.authorized_strategies(&perp_id),vec![StrategyId::new("alpha").unwrap()]);
        let mut alias=perp.clone();alias.risk_domain="alias-margin-two".into();
        alias.allocations[0].0="beta".into();
        assert!(install_trusted_lanes(&mut domains,vec![trusted_domain_config(&alias).unwrap()]).is_err());
        assert_eq!(domains.domains().count(),2);
        println!("actual trusted Service registration: second Perp owner rejected; alias route rejected; Spot owners=2, independent Perp owners=1");
    }

    #[test]
    fn trusted_install_rejects_a_second_ledger_for_one_real_account_atomically() {
        let a = service_config("risk-i05-a", "acct-i05-a", "BTCUSDT");
        // Same real venue/account/product/instrument route, different risk-domain id: an
        // alias is not isolation and must be refused.
        let alias = service_config("risk-i05-a-alias", "acct-i05-a", "BTCUSDT");
        let timeline = TimelineId::new(TIMELINE).unwrap();
        let mut domains = MultiDomain::new("myrmeon-trading-service-i05-atomic", timeline).unwrap();
        let trusted = vec![
            trusted_domain_config(&a).unwrap(),
            trusted_domain_config(&alias).unwrap(),
        ];
        let error = install_trusted_lanes(&mut domains, trusted).unwrap_err();
        assert!(
            error.to_string().contains("one real account ledger"),
            "expected the real-account ledger refusal, got {error}"
        );
        assert_eq!(
            domains.domains().count(),
            0,
            "atomic install: no partial lane/ledger was installed"
        );
        // A valid single lane still installs on the untouched multi-domain owner.
        let installed =
            install_trusted_lanes(&mut domains, vec![trusted_domain_config(&a).unwrap()]).unwrap();
        assert_eq!(installed.len(), 1);
        assert_eq!(domains.domains().count(), 1);
        // An empty trusted batch is refused rather than silently starting an empty service.
        let mut empty =
            MultiDomain::new("myrmeon-trading-service-i05-empty", TimelineId::new(TIMELINE).unwrap())
                .unwrap();
        assert!(install_trusted_lanes(&mut empty, Vec::new()).is_err());
    }
}

#[cfg(test)]
mod recovery_grant_counterexamples {
    use super::*;
    #[test]
    fn invalid_bindings_and_concurrent_one_shot_budget() {
        let path=std::env::temp_dir().join(format!("myrmeon-grant-{}-{}.json",std::process::id(),jsonutil::now_ns()));
        let row=Json::object().set("approval_ref",Json::str("grant")).set("scope",Json::str("sim-BTCUSDT"));
        let save=|rows:Vec<Json>|jsonutil::save_durable(&path,&Json::object().set("schema",Json::str(APPROVAL_STORE_SCHEMA)).set("approvals",Json::array(rows))).unwrap();
        let consume=|| verify_and_consume_approval(&path,"grant",&ScopeId::new("sim-BTCUSDT").unwrap(),Mode::Paper,"lane","domain:lane","trial",100);
        for (key,invalid) in [("mode",Json::int(2)),("risk_domain",Json::Null),("stream_id",Json::array(vec![])),("expires_at_ns",Json::str("later")),("used",Json::int(-1)),("max_uses",Json::int(0))] {
            save(vec![row.clone().set(key,invalid)]);
            assert!(matches!(consume(),Err(ApprovalFailure::StoreInvalid)),"{key}");
        }
        save(vec![row.clone(),row.clone()]);
        assert!(matches!(consume(),Err(ApprovalFailure::StoreInvalid)));
        save(vec![row.clone().set("expires_at_ns",Json::int(100))]);
        assert!(matches!(consume(),Err(ApprovalFailure::Expired)));
        save(vec![row]);
        let successes=std::thread::scope(|scope| {
            let threads: Vec<_>=(0..8).map(|_|scope.spawn(consume)).collect();
            threads.into_iter().filter_map(|thread|thread.join().unwrap().ok()).count()
        });
        assert_eq!(successes,1);
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_file(path.with_added_extension("lock")).unwrap();
    }
}

#[cfg(test)]
mod diagnostic_writer_tests {
    use super::*;

    #[test]
    fn fault_sink_failure_is_counted_and_status_remains_writable() {
        let dir = std::env::temp_dir().join(format!("myrmeon-fault-sink-{}-{}", std::process::id(), jsonutil::now_ns()));
        let blocked = dir.join("faults.jsonl");
        std::fs::create_dir_all(&blocked).unwrap();
        let status = dir.join("status.json");
        let diagnostics = Diagnostics::new();
        let failed = diagnostics.failed.clone();
        diagnostics.post(Diagnostic::Fault(blocked.clone(), Json::object()));
        diagnostics.snapshot(status.clone(), &Json::object().set("advancing", Json::Bool(true)));
        drop(diagnostics);
        assert_eq!(failed.load(Ordering::Relaxed), 1);
        assert_eq!(jsonutil::load(&status).unwrap().bool_field("advancing"), Ok(true));
        std::fs::remove_file(status).unwrap();
        std::fs::remove_dir(blocked).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn stopped_diagnostic_sink_does_not_hold_up_its_single_writer_caller() {
        let dir=std::env::temp_dir().join(format!("myrmeon-diag-{}-{}",std::process::id(),jsonutil::now_ns()));
        std::fs::create_dir_all(&dir).unwrap();
        let path=dir.join("management.jsonl");
        let status=dir.join("status.json");
        let (entered_tx,entered_rx)=mpsc::channel();
        let (resume_tx,resume_rx)=mpsc::channel();
        let logs=Diagnostics::new();
        logs.post(Diagnostic::PauseSink(entered_tx,resume_rx));
        entered_rx.recv_timeout(Duration::from_secs(5)).expect("actual writer reached sink");
        // The real diagnostics owner cannot make any progress until this caller
        // explicitly releases it, so successful return does not depend on timing.
        for n in 1..=64 {
            logs.append(path.clone(),&Json::object().set("sequence",Json::int(n)));
        }
        logs.post(Diagnostic::Snapshot(status.clone(),Json::object().set("stopped",Json::Bool(true))));
        assert_eq!(logs.pending.load(Ordering::Relaxed),66);
        assert!(!path.exists() && !status.exists());
        let failed=logs.failed.clone();
        resume_tx.send(()).unwrap();
        drop(logs);
        assert_eq!(failed.load(Ordering::Relaxed),0);
        let observed:Vec<_>=std::fs::read_to_string(&path).unwrap().lines()
            .map(|row|Json::parse(row).unwrap().int_field("sequence").unwrap()).collect();
        assert_eq!(observed,(1..=64).collect::<Vec<_>>());
        assert!(jsonutil::load(&status).unwrap().bool_field("stopped").unwrap());
        std::fs::remove_file(path).unwrap();std::fs::remove_file(status).unwrap();std::fs::remove_dir(dir).unwrap();
    }
}

#[cfg(test)]
mod repair_image_subscription_tests {
    use super::*;
    use myrmeon_core::event::Level;
    use myrmeon_core::fixed::Qty;
    use myrmeon_core::market::{Continuity, MarketPayload};
    use myrmeon_core::time::{LogicalTime, TimelineId};

    #[test]
    fn repair_image_requires_delta_and_snapshot_from_same_reader_at_declared_depth() {
        let delta = SourceBinding {
            alias: "delta".into(),
            venue: myrmeon_core::ids::VenueId::new("binance-spot").unwrap(),
            product: Product::Spot,
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            channel: ChannelKind::BookDelta,
            schema_version: "wire/1".into(),
            required_fields: vec!["best_bid".into()],
            required_depth: 1,
            freshness_ns: 0,
            authorized_scope: "data:public:binance-spot".into(),
        };
        let snapshot = SourceBinding {
            alias: "snapshot".into(),
            channel: ChannelKind::BookSnapshot,
            ..delta.clone()
        };
        let level = |price| Level {price: Price::from_raw(price), qty: Qty::from_raw(1)};
        let image = NormalizedMarketEvent {
            binding: snapshot.clone(),
            kind: ChannelKind::BookSnapshot,
            schema_version: snapshot.schema_version.clone(),
            native_occurrence_id: "snapshot:2".into(),
            source_generation: 2,
            source_sequence: 2,
            occurred_at_ns: Some(2),
            received_at_ns: 2,
            available_at_ns: 2,
            logical_time: LogicalTime::new(TimelineId::new("test").unwrap(), 2),
            provenance: "test".into(),
            rules_version: "test".into(),
            continuity: Continuity::complete(),
            payload: MarketPayload::Book {
                image: None,
                is_snapshot: true,
                bids: vec![level(100)],
                asks: vec![level(101)],
                update_id: Some(2),
            },
        };
        let mut other_delta = delta.clone();
        other_delta.alias = "other-reader-delta".into();
        assert!(!subscription_matches_repair_image(&delta, &image, &[snapshot.clone(), other_delta]));
        let bindings = [snapshot, delta.clone()];
        assert!(subscription_matches_repair_image(&delta, &image, &bindings));
        let mut deep = delta.clone();
        deep.required_depth = 2;
        assert!(!subscription_matches_repair_image(&deep, &image, &bindings));
    }
}

#[cfg(test)]
mod round9_worker_history_tests {
    use super::*;

    #[test]
    fn round9_durable_cursor_not_queue_length_controls_eviction() {
        let mut history = WorkerInputHistory::default();
        assert!(history.configure(true, (4, 4096)));
        history.session = 7;
        for _ in 0..4 { assert!(history.record(7, b"{\"type\":\"MARKET_EVENT\"}").is_some()); }
        assert_eq!(history.after(0).unwrap().len(), 4);
        assert!(!history.acknowledge(6, 2));
        assert!(!history.acknowledge(7, 5));
        assert_eq!(history.frames.len(), 4);
        assert!(history.acknowledge(7, 2));
        assert_eq!(history.frames.len(), 2);
        assert!(history.after(1).is_none());
        assert!(history.acknowledge(7, 1)); // delayed duplicate does not regress
        assert_eq!(history.durable_cursor, 2);
        assert!(history.record(7, b"{\"type\":\"DECISION_RECEIPT\"}").is_some());
        assert!(history.record(7, b"{\"type\":\"MARKET_CUT\"}").is_some());
        let bytes = history.bytes;
        assert!(history.record(7, b"{\"type\":\"MARKET_EVENT\"}").is_none());
        assert!(history.exhausted);
        assert_eq!(history.cursor, 6);
        assert_eq!(history.bytes, bytes);
        assert_eq!(history.frames.len(), 4);
        assert!(history.after(6).is_none());
        assert!(!history.acknowledge(7, 6));
    }

    #[test]
    fn round9_byte_budget_never_truncates_recovery_suffix() {
        let mut history = WorkerInputHistory::default();
        assert!(history.configure(true, (1024, 100)));
        history.session = 7;
        let first = history.record(7, b"{\"x\":1}").unwrap();
        assert!(history.record(7, &vec![b'x'; 120]).is_none()); // malformed input is not a cursor
        assert_eq!(history.cursor, 1);
        let mut large = b"{\"x\":\"".to_vec(); large.extend(std::iter::repeat_n(b'x', 120)); large.extend_from_slice(b"\"}");
        assert!(history.record(7, &large).is_none());
        assert!(history.exhausted);
        assert_eq!(history.frames.front().unwrap().as_ref(), first.as_ref());
    }

    #[test]
    fn round9_reader_ingress_rejects_both_budgets_and_releases_after_dispatch() {
        let queue = Arc::new(ReaderIngressMetrics::default());
        let accepted: Vec<_> = (0..READER_INGRESS_FRAMES).map(|_| queue.try_queued(64).unwrap()).collect();
        assert!(queue.try_queued(64).is_none());
        assert_eq!(queue.frames.load(Ordering::Relaxed), READER_INGRESS_FRAMES);
        drop(accepted);
        let whole = queue.try_queued(READER_INGRESS_WIRE_BYTES as usize).unwrap();
        assert!(queue.try_queued(1).is_none());
        assert_eq!(queue.frames.load(Ordering::Relaxed), 1);
        whole.dispatched();
        let status = queue.status();
        assert_eq!(status.int_field("capacity_rejections"), Ok(2));
        assert_eq!(status.int_field("queued_frames"), Ok(0));
        assert_eq!(status.int_field("queued_wire_bytes"), Ok(0));
        assert_eq!(status.int_field("dispatched_frames"), Ok(1));
    }

    #[test]
    fn round9_legacy_recent_history_and_limits_preserved() {
        let mut history = WorkerInputHistory::default();
        assert!(history.configure(false, (2, 1024)));
        history.session = 3;
        for _ in 0..3 { assert!(history.record(3, b"{\"x\":1}").is_some()); }
        assert_eq!(history.cursor, 3);
        assert_eq!(history.after(1).unwrap().len(), 2);
        assert!(history.after(0).is_none());
        assert!(!history.configure(true, (2, 1024)));
        assert!(worker_history_limits(Some(&Json::object().set("worker_recovery_max_frames", Json::int(0)))).is_err());
        assert_eq!(worker_history_limits(None).unwrap(), (1024, 8 * 1024 * 1024));
    }
}

#[cfg(test)]
mod durable_worker_tests {
    use super::*;

    const TEST_SCOPE: &str = "scope-hex";
    const TEST_STRATEGY: &str = "strategy-a";
    const TEST_EPOCH: u64 = 3;
    const TEST_OWNER_SESSION: u64 = 9;
    const TEST_AUTH_GENERATION: u64 = 5;

    fn test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "myrmeon-durable-{tag}-{}-{}",
            std::process::id(),
            jsonutil::now_ns()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn test_manifest() -> Digest {
        Digest::of(b"manifest")
    }

    fn test_program() -> Digest {
        Digest::of(b"program")
    }

    fn test_identity() -> DurableWorkerIdentity {
        DurableWorkerIdentity {
            scope: TEST_SCOPE.into(),
            strategy: TEST_STRATEGY.into(),
            manifest: test_manifest().hex(),
            program: Some(test_program().hex()),
            service_epoch: TEST_EPOCH,
            owner_session: TEST_OWNER_SESSION,
            auth_generation: TEST_AUTH_GENERATION,
        }
    }

    fn managed_pending_digest() -> String {
        crate::worker::receipts::pending_digest(&std::collections::BTreeMap::new()).hex()
    }

    fn managed_receipt_digest() -> String {
        Digest::of_json(&Json::array(vec![Json::str("decision-a")])).hex()
    }

    fn managed_metadata(cursor: u64, accepted: u64, clean_close: bool) -> Json {
        let receipts = Digest::of_json(&Json::array(vec![Json::str("decision-a")]));
        let resume = Json::object()
            .set("scope", Json::str(TEST_SCOPE))
            .set("paper_recovery_policy", Json::str("DETERMINISTIC_COMPONENTS"))
            .set("service_epoch", Json::int(TEST_EPOCH as i64))
            .set("input_cursor", Json::int(cursor as i64))
            .set("owner_session", Json::int(TEST_OWNER_SESSION as i64))
            .set("auth_generation", Json::int(TEST_AUTH_GENERATION as i64))
            .set("program_digest", Json::str(test_program().hex()))
            .set("accepted_cursor", Json::int(accepted as i64))
            .set("pending_decisions", Json::object())
            .set("pending_digest", Json::str(managed_pending_digest()))
            .set("receipt_digest", Json::str(receipts.hex()))
            .set("clean_close", Json::Bool(clean_close));
        recovery::StrategyPrivateState {
            strategy_instance: TEST_STRATEGY.into(),
            manifest_digest: Some(test_manifest()),
            state_schema: "myrmeon-state/1".into(),
            state_digest: Digest::ZERO,
            warmup_samples: 4,
            accepted_cursor: accepted,
            raw_state: Vec::new(),
        }
        .to_metadata_json()
        .set("resume", resume)
    }

    /// Commit a real Worker-style checkpoint file under `dir` and return the exact
    /// versioned commit acknowledgement the Worker would have sent.
    fn commit_checkpoint(dir: &Path, generation: u64, cursor: u64, accepted: u64, clean_close: bool) -> Json {
        let raw = Json::object().set("samples", Json::int(cursor as i64)).canonical_bytes();
        crate::worker_checkpoint::PreparedCheckpoint::new(
            managed_metadata(cursor, accepted, clean_close),
            raw,
        )
        .encode_generation(generation)
        .unwrap()
        .commit(&dir.join(crate::worker_checkpoint::MANAGED_PRIVATE_STATE_FILE))
        .unwrap()
        .ack
        .expect("managed checkpoint emits the versioned commit extension")
    }

    fn frame_bytes(seq: u64) -> Vec<u8> {
        format!("{{\"worker_input_cursor\":{seq},\"type\":\"MARKET_EVENT\",\"seq\":{seq}}}").into_bytes()
    }

    fn history_with_frames(frames: usize) -> Arc<Mutex<WorkerInputHistory>> {
        let history = Arc::new(Mutex::new(WorkerInputHistory::default()));
        {
            let mut locked = history.lock().unwrap();
            assert!(locked.configure(true, (1024, 8 * 1024 * 1024)));
            locked.session = TEST_OWNER_SESSION;
            for seq in 0..frames {
                let frame = format!("{{\"type\":\"MARKET_EVENT\",\"seq\":{seq}}}");
                assert!(locked.record(TEST_OWNER_SESSION, frame.as_bytes()).is_some());
            }
        }
        history
    }

    fn empty_supervisor(dir: &Path, history: Arc<Mutex<WorkerInputHistory>>) -> DurableWorkerSupervisor {
        DurableWorkerSupervisor::new(test_identity(), dir.to_path_buf(), history, 1024, 8 * 1024 * 1024)
            .unwrap()
    }

    fn supervisor(dir: &Path, history: Arc<Mutex<WorkerInputHistory>>) -> DurableWorkerSupervisor {
        let owner = empty_supervisor(dir, history.clone());
        for (index, frame) in history.lock().unwrap().after(0).unwrap().iter().enumerate() {
            assert!(owner.suffix.lock().unwrap().append(index as u64 + 1, frame));
        }
        owner
    }

    #[test]
    fn paper_pending_checkpoint_cannot_pass_missing_or_unremovable_suffix() {
        for missing in [true, false] {
            let dir = test_dir("pending-checkpoint");
            let history = history_with_frames(2);
            let mut owner = if missing {
                empty_supervisor(&dir, history.clone())
            } else {
                supervisor(&dir, history.clone())
            };
            let ack = commit_checkpoint(&dir, 1, 2, 0, false);
            let AckDecision::Verify(job) = owner.submit_checkpoint_ack(&ack, 0, false) else { panic!("verify") };
            let result = verified_result(job.key.clone(), 1, run_job(&job));
            assert!(result.outcome.is_ok());
            if !missing {
                let mut suffix = owner.suffix.lock().unwrap();
                suffix.flush().unwrap();
                // Force a deletion error without modifying the saved segment.
                suffix.active.as_mut().unwrap().path = dir.clone();
            }
            let reply = owner.on_verification_result(&result, Instant::now()).unwrap();
            assert_eq!(reply.str_field("reason"), Ok("CHECKPOINT_SUFFIX_UNAVAILABLE"));
            assert!(owner.fence.is_some() && owner.delivery.is_none());
            assert_eq!(owner.verified_input_cursor, 0);
            assert_eq!(history.lock().unwrap().after(0).unwrap().len(), 2);
            assert_eq!(owner.suffix.lock().unwrap().counters.evicted, 0);
            assert!(matches!(owner.submit_checkpoint_ack(&ack, 0, false), AckDecision::Rejected(_)));
            assert!(owner.tick(Instant::now() + CHECKPOINT_REPLY_INTERVAL * 2).0.is_empty());
        }
    }

    fn verified_result(key: DurableWorkerKey, generation: u64, outcome: std::result::Result<Json, String>) -> CheckpointVerificationResult {
        CheckpointVerificationResult { key, owner_session: TEST_OWNER_SESSION, generation, catch_up_expected: None, outcome }
    }

    fn run_job(job: &CheckpointVerificationJob) -> std::result::Result<Json, String> {
        verify_worker_checkpoint_file(&job.path, &job.expected)
    }

    fn verified_generation(supervisor: &DurableWorkerSupervisor) -> i64 {
        supervisor.status_json().get("verified").unwrap().int_field("generation").unwrap()
    }

    fn verified_cursor(supervisor: &DurableWorkerSupervisor) -> i64 {
        supervisor.status_json().get("verified").unwrap().int_field("input_cursor").unwrap()
    }

    fn service_counter(supervisor: &DurableWorkerSupervisor, key: &str) -> i64 {
        supervisor.status_json().get("service_counters").unwrap().int_field(key).unwrap()
    }

    fn pending_refusal_frame() -> Json {
        protocol::receipt_message(&DecisionReceipt {
            decision_key: "fixture-key".into(),
            disposition: Disposition::Rejected {
                code: lifecycle::resume::UNSENT_COMMIT_PENDING.into(),
            },
            accepted_cursor: 28,
            economic_revision: 6,
            order_refs: Vec::new(),
        })
    }

    #[test]
    fn paper_pending_refusal_syncs_the_ordered_prefix_before_delivery() {
        use super::tests::{market_frame, writer_test_pair};
        let dir = test_dir("pending-refusal");
        let history = history_with_frames(0);
        let owner = supervisor(&dir, history.clone());
        let (mut writer, mut peer, _reader) = writer_test_pair();
        writer.ordered_worker_inputs = true;
        *writer.shared.worker_history.lock().unwrap() = Some((TEST_OWNER_SESSION, history.clone()));
        *writer.shared.durable_suffix.lock().unwrap() = Some((TEST_OWNER_SESSION, owner.suffix.clone()));
        let root = dir.join("input-suffix");
        assert!(writer.send_market(&market_frame(1)));
        assert!(writer.send_control(&protocol::message(protocol::DECISION_RECEIPT)));
        for n in 1..=2 {
            assert_eq!(read_frame(&mut peer).unwrap().int_field("worker_input_cursor"), Ok(n));
        }
        assert_eq!(InputSuffixStore::read_meta(&root).unwrap(), None);
        assert!(writer.send_market(&market_frame(3)));
        let refusal = pending_refusal_frame();
        let payload = Digest::of(b"competing-proposal");
        assert!(writer.send_pending_refusal(&refusal, payload));
        assert_eq!(read_frame(&mut peer).unwrap().int_field("worker_input_cursor"), Ok(3));
        assert_eq!(read_frame(&mut peer).unwrap(), refusal.set("worker_input_cursor", Json::int(4)));
        assert_eq!(InputSuffixStore::read_meta(&root).unwrap(), Some((4, 4)));
        assert_eq!(history.lock().unwrap().durable_cursor, 0);
        let expected = history.lock().unwrap().after(0).unwrap();
        let mut reopened = InputSuffixStore::open(&root, 1024, 8 << 20).unwrap();
        assert_eq!(reopened.recover_after(0).unwrap().frames, expected);
        {
            let mut h = history.lock().unwrap();
            let mut rows = vec![];
            let replay = h.after(3).unwrap();
            assert!(h.replay_refusals(3, &replay, &mut rows, 2 << 20).is_none());
            assert!(rows.is_empty());
            assert!(h.replay_refusals(3, &expected[..1], &mut rows, 0).is_none());
            assert!(h.replay_refusals(3, &[], &mut rows, 0).is_none());
            h.replay_refusals(3, &replay, &mut rows, 0).unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].get("receipt"), pending_refusal_frame().get("receipt"));
            assert_eq!(rows[0].str_field("payload_digest").unwrap(), payload.hex());
            assert!(h.replay_refusals(3, &replay, &mut rows, 0).is_none());
            assert_eq!(rows.len(), 1);
            let mut past = Vec::new();
            h.replay_refusals(4, &[], &mut past, 0).unwrap();
            assert!(past.is_empty());
            assert!(h.acknowledge(TEST_OWNER_SESSION, 3));
            assert_eq!(h.pending_refusals.len(), 1);
            assert!(h.acknowledge(TEST_OWNER_SESSION, 4));
            assert!(h.pending_refusals.is_empty());
        }
        writer.close();
    }

    #[test]
    fn paper_pending_refusal_metadata_failure_closes_without_send_or_checkpoint_credit() {
        use super::tests::{market_frame, writer_test_pair};
        let dir = test_dir("pending-refusal-failed");
        let history = history_with_frames(0);
        let mut owner = supervisor(&dir, history.clone());
        let (mut writer, mut peer, _reader) = writer_test_pair();
        writer.ordered_worker_inputs = true;
        *writer.shared.worker_history.lock().unwrap() = Some((TEST_OWNER_SESSION, history.clone()));
        let refusal = pending_refusal_frame();
        assert!(!writer.send_pending_refusal(&refusal, Digest::of(b"proposal")));
        assert_eq!(history.lock().unwrap().cursor, 0);
        *writer.shared.durable_suffix.lock().unwrap() = Some((TEST_OWNER_SESSION, owner.suffix.clone()));
        assert!(writer.send_market(&market_frame(1)));
        assert_eq!(read_frame(&mut peer).unwrap().int_field("worker_input_cursor"), Ok(1));
        let ack = commit_checkpoint(&dir, 1, 1, 0, false);
        let AckDecision::Verify(job) = owner.submit_checkpoint_ack(&ack, 0, false) else { panic!("verify") };
        let result = verified_result(job.key.clone(), 1, run_job(&job));
        assert!(result.outcome.is_ok());
        // Force the metadata rename to fail after the segment has been written.
        let root = dir.join("input-suffix");
        std::fs::create_dir(InputSuffixStore::meta_path(&root)).unwrap();
        assert!(writer.send_pending_refusal(&refusal, Digest::of(b"proposal")));
        assert!(wait_session_writer(&writer.shared, Duration::from_secs(5)));
        super::tests::assert_writer_peer_closed(&mut peer);
        {
            let mut suffix = owner.suffix.lock().unwrap();
            assert_eq!(suffix.fence_reason(), Some("SUFFIX_FLUSH_FAILED"));
            assert_eq!((suffix.flushed_cursor, suffix.last_cursor), (0, 2));
            assert_eq!(suffix.counters.flushed, 0);
            let path = suffix.active.as_ref().unwrap().path.clone();
            let bytes = std::fs::read(&path).unwrap();
            assert!(!bytes.is_empty());
            assert!(suffix.flush().is_err());
            assert!(suffix.evict_through(2).is_err());
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        }
        let response = owner.on_verification_result(&result, Instant::now()).unwrap();
        assert!(response.canonical_string().contains("CHECKPOINT_SUFFIX_UNAVAILABLE"));
        assert_eq!(owner.verified_input_cursor, 0);
        assert_eq!(history.lock().unwrap().after(0).unwrap().len(), 2);
        writer.close();
    }

    #[test]
    fn round9_adoption_refuses_partial_confirmation_and_exhausted_history() {
        let mut h = WorkerInputHistory { cursor: 12, ..Default::default() };
        let fact = Json::object().set("instance", Json::str("a")).set("version", Json::int(1));
        assert!(h.record_model_confirmation(std::slice::from_ref(&fact), 8));
        let proposal = Json::object().set("model_input_cursor", Json::int(9))
            .set("model_adoptions", Json::array(vec![fact.clone().set("confirmed_input_cursor", Json::int(8))]));
        assert!(h.model_proposal_matches(&proposal));
        let fresh = fact.clone().set("instance", Json::str("b"));
        let conflict = fact.set("model_digest", Json::str("different"));
        assert!(!h.record_model_confirmation(&[fresh, conflict], 10));
        assert!(h.model_proposal_matches(&proposal));
        h.exhausted = true;
        assert!(!h.model_proposal_matches(&proposal));
    }

    #[test]
    fn round9_final_adoption_verified_file_is_an_exact_ordered_suffix_input() {
        use super::tests::{market_frame, writer_test_pair};
        let dir = test_dir("model-ordering");
        let history = history_with_frames(0);
        let mut supervisor = supervisor(&dir, history.clone());
        let (mut writer, mut peer, _reader) = writer_test_pair();
        writer.ordered_worker_inputs = true;
        *writer.shared.worker_history.lock().unwrap() = Some((TEST_OWNER_SESSION, history.clone()));
        *writer.shared.durable_suffix.lock().unwrap() = Some((TEST_OWNER_SESSION, supervisor.suffix.clone()));
        assert!(writer.send_market(&market_frame(1)));
        assert_eq!(read_frame(&mut peer).unwrap().int_field("worker_input_cursor"), Ok(1));
        let base = managed_metadata(1, 0, false);
        let fact = Json::object().set("instance", Json::str("learner"))
            .set("component", Json::str("online.candle@2")).set("semantic_version", Json::str("2"))
            .set("scope", Json::str(TEST_SCOPE)).set("manifest_digest", Json::str(test_manifest().hex()))
            .set("payload_generation", Json::int(1)).set("adoption_cursor", Json::int(1))
            .set("model_digest", Json::str(Digest::of(b"model").hex()))
            .set("batch_digest", Json::str(Digest::of(b"batch").hex())).set("candidate_id", Json::str(Digest::of(b"candidate").hex()))
            .set("version", Json::int(1));
        let id = crate::worker_adoption::fact_id(&fact).unwrap();
        let fact = fact.set("adoption_id", Json::str(id));
        let resume = base.get("resume").unwrap().clone().set("model_adoptions", Json::array(vec![fact.clone()]));
        let ack = crate::worker_checkpoint::PreparedCheckpoint::new(base.set("resume", resume), b"{}".to_vec())
            .encode_generation(2).unwrap().commit(&supervisor.state_file).unwrap().ack.unwrap();
        let AckDecision::Verify(job) = supervisor.submit_checkpoint_ack(&ack, 0, false) else { panic!("verify expected") };
        let wrong = job.expected.clone().set("model_adoptions_digest", Json::str(Digest::ZERO.hex()));
        assert!(verify_worker_checkpoint_file(&job.path, &wrong).is_err());
        let result = verified_result(job.key.clone(), 2, run_job(&job));
        let reply = supervisor.on_verification_result(&result, Instant::now()).unwrap();
        assert_eq!(reply.str_field("schema"), Ok("myrmeon-worker-checkpoint-verified/2"));
        assert!(writer.send_market(&market_frame(2)));
        assert!(writer.send_control(&reply));
        assert!(writer.send_market(&market_frame(4)));
        assert_eq!(read_frame(&mut peer).unwrap().int_field("worker_input_cursor"), Ok(2));
        let ordered = read_frame(&mut peer).unwrap();
        assert_eq!(ordered.int_field("worker_input_cursor"), Ok(3));
        assert_eq!(ordered.get("model_adoptions"), Some(&Json::array(vec![fact])));
        assert_eq!(read_frame(&mut peer).unwrap().int_field("worker_input_cursor"), Ok(4));
        let original = history.lock().unwrap().after(1).unwrap();
        supervisor.suffix.lock().unwrap().flush().unwrap();
        let mut reopened = InputSuffixStore::open(&dir.join("input-suffix"), 1024, 8 << 20).unwrap();
        assert_eq!(reopened.recover_after(1).unwrap().frames, original);
        assert_eq!(Json::parse(std::str::from_utf8(&original[1]).unwrap()).unwrap(), ordered);
        writer.close();
    }


    #[test]
    fn catch_up_checkpoint_outbox_holds_more_than_a_worker_fifo_until_control() {
        use super::tests::{market_frame, writer_test_pair};
        let (mut writer, mut peer, _reader) = writer_test_pair();
        let barrier = protocol::message("MANAGED_WORKER_CATCH_UP");
        assert!(writer.send_market(&market_frame(1)));
        assert!(writer.enqueue_encoded(encode_frame(&barrier).into(), true, false, None, true));
        assert_eq!(read_frame(&mut peer).unwrap(), market_frame(1));
        assert_eq!(read_frame(&mut peer).unwrap(), barrier);
        for n in 2..=1027 { assert!(writer.send_market(&market_frame(n))); }
        let reply = protocol::message("WORKER_CHECKPOINT_VERIFIED");
        assert!(writer.send_control(&reply));
        assert_eq!(read_frame(&mut peer).unwrap(), reply);
        assert_eq!(writer.shared.outbox.lock().unwrap().market.len(), 1026);
        writer.release_catch_up();
        for n in 2..=1027 { assert_eq!(read_frame(&mut peer).unwrap(), market_frame(n)); }
        writer.close();
    }

    #[test]
    fn catch_up_checkpoint_pins_report_file_and_terminal_attempt() {
        for failure in ["timeout", "queue", "digest", "anchor", "pending", "receipt", "valid"] {
            let dir = test_dir(failure);
            let history = history_with_frames(3);
            let mut owner = supervisor(&dir, history.clone());
            owner.catch_up = Some(CatchUpCheckpoint::AwaitingReport);
            let raw = b"{}".to_vec();
            let pending = Json::object().set("schema", Json::str("myrmeon-worker-pending-identity/1"))
                .set("pending_decisions", Json::object());
            let receipts = Json::object().set("schema", Json::str("myrmeon-worker-receipt-identity/1"))
                .set("last_decision_key", Json::str("decision-a")).set("accepted_cursor", Json::int(17))
                .set("receipts", Json::array(Vec::new()));
            let base = managed_metadata(2, 17, false);
            let resume = base.get("resume").unwrap().clone()
                .set("last_decision_key", Json::str("decision-a")).set("accepted_cursor", Json::int(17))
                .set("pending_decisions", Json::object())
                .set("pending_digest", Json::str(if failure == "pending" { Digest::ZERO } else { Digest::of_json(&pending) }.hex()))
                .set("receipt_digest", Json::str(if failure == "receipt" { Digest::ZERO } else { Digest::of_json(&receipts) }.hex()));
            let ack = crate::worker_checkpoint::PreparedCheckpoint::new(base.set("resume", resume), raw.clone())
                .encode_generation(3).unwrap().commit(&owner.state_file).unwrap().ack.unwrap();
            assert!(matches!(owner.submit_checkpoint_ack(&ack, 17, false), AckDecision::Rejected(_)));
            owner.catch_up_anchor = Some(if failure == "anchor" { "other" } else { "decision-a" }.into());
            owner.catch_up = Some(CatchUpCheckpoint::Reported { input: 2, accepted: 17,
                digest: if failure == "digest" { Digest::ZERO } else { Digest::of(&raw) } });
            for wrong in [ack.clone().set("accepted_cursor", Json::int(16)), ack.clone().set("input_cursor", Json::int(3)),
                ack.clone().set("clean_close", Json::Bool(true))] {
                assert!(matches!(owner.submit_checkpoint_ack(&wrong, 17, false), AckDecision::Rejected(_)));
            }
            let AckDecision::Verify(job) = owner.submit_checkpoint_ack(&ack, 17, false) else { panic!() };
            let different = ack.clone().set("checkpoint_generation", Json::int(4));
            assert!(matches!(owner.submit_checkpoint_ack(&different, 17, false), AckDecision::Rejected(_)));
            let mut result = verified_result(job.key.clone(), 3, run_job(&job));
            result.catch_up_expected = Some(job.expected.clone());
            if failure == "timeout" || failure == "queue" {
                if failure == "queue" { owner.fail_pending("CHECKPOINT_VERIFICATION_QUEUE_FULL"); }
                else {
                    owner.pending.as_mut().unwrap().attempts = CHECKPOINT_VERIFY_MAX_ATTEMPTS;
                    owner.tick(Instant::now() + Duration::from_secs(600));
                }
                assert!(matches!(owner.catch_up, Some(CatchUpCheckpoint::Failed)));
                assert!(matches!(owner.submit_checkpoint_ack(&ack, 17, false), AckDecision::Rejected(_)));
                assert!(owner.on_verification_result(&result, Instant::now()).is_none());
            } else {
                let reply = owner.on_verification_result(&result, Instant::now()).unwrap();
                assert_eq!(reply.str_field("type") == Ok("WORKER_CHECKPOINT_VERIFIED"), failure == "valid", "{failure}");
            }
            assert_eq!(history.lock().unwrap().durable_cursor, if failure == "valid" { 2 } else { 0 });
            drop(owner);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn task02_service_replacement_keeps_unflushed_suffix_and_persists_missing_replay() {
        use super::tests::{market_frame, writer_test_pair};
        let dir = test_dir("live-suffix-handoff");
        let history = history_with_frames(2);
        assert!(history.lock().unwrap().record(TEST_OWNER_SESSION, &encode_frame(&pending_refusal_frame())).is_some());
        let original = history.lock().unwrap().after(0).unwrap();
        let first = empty_supervisor(&dir, history.clone());
        assert!(first.suffix.lock().unwrap().append(1, &original[0]));
        assert_eq!(first.suffix.lock().unwrap().flushed_cursor, 0);
        let next_owner = TEST_OWNER_SESSION + 1;
        let mut identity = test_identity();
        identity.owner_session = next_owner;
        let (mut replacement, last) = first.replace_owner(identity, dir.clone(), history.clone(), 1).unwrap();
        assert_eq!(last, 1);
        assert!(Arc::ptr_eq(&first.suffix, &replacement.suffix));
        assert!(replacement.on_verification_result(&verified_result(first.key, 2, Ok(Json::Null)), Instant::now()).is_none());
        assert_eq!(service_counter(&replacement, "ack_old_owner"), 1);
        history.lock().unwrap().session = next_owner;
        let (mut writer, mut peer, _reader) = writer_test_pair();
        writer.ordered_worker_inputs = true;
        *writer.shared.worker_history.lock().unwrap() = Some((next_owner, history.clone()));
        *writer.shared.durable_suffix.lock().unwrap() = Some((next_owner, replacement.suffix.clone()));
        for (cursor, frame) in [2, 3].into_iter().zip(original.into_iter().skip(1)) {
            assert!(writer.enqueue_encoded(frame, false, false, Some((next_owner, cursor)), false));
        }
        assert!(writer.send_market(&market_frame(4)));
        for cursor in 2..=4 {
            assert_eq!(read_frame(&mut peer).unwrap().int_field("worker_input_cursor"), Ok(cursor));
        }
        assert_eq!(InputSuffixStore::read_meta(&dir.join("input-suffix")).unwrap(), Some((3, 3)));
        replacement.suffix.lock().unwrap().flush().unwrap();
        let mut reopened = InputSuffixStore::open(&dir.join("input-suffix"), 1024, 8 << 20).unwrap();
        assert_eq!(reopened.recover_after(0).unwrap().frames, history.lock().unwrap().after(0).unwrap());
        writer.close();
    }

    #[test]
    fn task03_stop_boundary_follows_ordered_market_and_refuses_late_numbered_receipts() {
        use super::tests::{market_frame, writer_test_pair};
        let history = history_with_frames(0);
        let (mut writer, mut peer, _reader) = writer_test_pair();
        writer.ordered_worker_inputs = true;
        *writer.shared.worker_history.lock().unwrap() = Some((TEST_OWNER_SESSION, history.clone()));
        assert!(writer.send_market(&market_frame(1)));
        assert!(writer.send_control(&protocol::message("FINAL_INPUT_BOUNDARY").set("input_cursor", Json::int(1))));
        assert!(writer.send_control(&protocol::message(protocol::DECISION_RECEIPT)));
        assert!(writer.send_market(&market_frame(2)));
        assert_eq!(read_frame(&mut peer).unwrap().int_field("worker_input_cursor"), Ok(1));
        let boundary = read_frame(&mut peer).unwrap();
        assert_eq!(boundary.str_field("type"), Ok("FINAL_INPUT_BOUNDARY"));
        assert!(boundary.get("worker_input_cursor").is_none());
        let terminal = protocol::message("WORKER_CHECKPOINT_VERIFIED");
        assert!(writer.send_control(&terminal));
        assert_eq!(read_frame(&mut peer).unwrap(), terminal);
        assert_eq!(history.lock().unwrap().cursor, 1);
        writer.close();
    }

    #[test]
    fn task02_service_real_file_verification_gates_watermark() {
        let dir = test_dir("gates");
        let ack = commit_checkpoint(&dir, 1, 3, 17, false);
        let history = history_with_frames(4);
        let mut supervisor = supervisor(&dir, history.clone());
        // The Service derives its own trusted-root locator; it never uses a Worker path.
        assert_eq!(supervisor.state_file, dir.join(crate::worker_checkpoint::MANAGED_PRIVATE_STATE_FILE));
        let AckDecision::Verify(job) = supervisor.submit_checkpoint_ack(&ack, 20, false) else {
            panic!("a real committed generation must be queued for real-file verification");
        };
        // No real-file verification yet: the durable watermark MUST NOT advance and the
        // retained suffix must not be evicted.
        assert_eq!(verified_generation(&supervisor), 0);
        assert_eq!(history.lock().unwrap().frames.len(), 4);
        let verified = run_job(&job).expect("the real committed file verifies");
        let reply = supervisor
            .on_verification_result(&verified_result(job.key, 1, Ok(verified)), Instant::now())
            .expect("verified reply");
        assert_eq!(reply.str_field("type").unwrap(), "WORKER_CHECKPOINT_VERIFIED");
        assert_eq!(reply.int_field("checkpoint_generation").unwrap(), 1);
        assert_eq!(reply.int_field("input_cursor").unwrap(), 3);
        assert_eq!(reply.str_field("file_name").unwrap(), "private-state.json");
        assert!(reply.bool_field("clean_close").unwrap() == false);
        assert_eq!(verified_generation(&supervisor), 1);
        assert_eq!(verified_cursor(&supervisor), 3);
        // Only the verified prefix is evicted; unverified frames are retained.
        assert_eq!(history.lock().unwrap().frames.len(), 1);
        assert_eq!(history.lock().unwrap().durable_cursor, 3);
        assert_eq!(service_counter(&supervisor, "watermark_advanced"), 1);
        assert_eq!(service_counter(&supervisor, "verify_ok"), 1);
        let status = supervisor.status_json();
        assert_eq!(status.get("verified").unwrap().int_field("accepted_cursor").unwrap(), 17);
        // All four writer inputs were persisted together. The readback covers
        // only three. Reopen the store to verify the fourth remains replayable.
        assert_eq!(status.get("suffix").unwrap().int_field("flushed_cursor").unwrap(), 4);
        let mut disk = InputSuffixStore::open(&dir.join("input-suffix"), 1024, 8 << 20).unwrap();
        assert_eq!(disk.recover_after(3).unwrap().frames, history.lock().unwrap().after(3).unwrap());
    }

    #[test]
    fn task02_service_tampered_or_missing_file_never_advances() {
        let dir = test_dir("tampered");
        let ack = commit_checkpoint(&dir, 1, 3, 17, false);
        let history = history_with_frames(4);
        let mut supervisor = supervisor(&dir, history.clone());
        let AckDecision::Verify(job) = supervisor.submit_checkpoint_ack(&ack, 20, false) else {
            panic!("queued");
        };
        // Flip one byte in the real committed file: the Service re-reads the bytes and
        // must reject the claimed digest/seal rather than trusting the Worker's ACK.
        let path = dir.join(crate::worker_checkpoint::MANAGED_PRIVATE_STATE_FILE);
        let mut bytes = std::fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        let failure = run_job(&job).expect_err("tampered bytes must not verify");
        assert!(failure.contains("digest") || failure.contains("seal") || failure.contains("size"), "{failure}");
        let reply = supervisor
            .on_verification_result(&verified_result(job.key, 1, Err(failure)), Instant::now())
            .expect("rejection reply");
        assert_eq!(reply.str_field("type").unwrap(), "WORKER_CHECKPOINT_REJECTED");
        assert_eq!(verified_generation(&supervisor), 0);
        assert_eq!(history.lock().unwrap().frames.len(), 4);
        assert_eq!(service_counter(&supervisor, "verify_failed"), 1);
        assert_eq!(service_counter(&supervisor, "watermark_advanced"), 0);
        // A missing file is equally fail-closed.
        std::fs::remove_file(&path).unwrap();
        let AckDecision::Verify(job) = supervisor.submit_checkpoint_ack(&ack, 20, false) else {
            panic!("queued again");
        };
        assert!(run_job(&job).is_err());
        assert_eq!(verified_generation(&supervisor), 0);
    }

    #[test]
    fn task02_service_generation_aba_duplicate_conflict_and_stale() {
        let dir = test_dir("aba");
        let ack_one = commit_checkpoint(&dir, 1, 3, 17, false);
        let history = history_with_frames(4);
        let mut supervisor = supervisor(&dir, history.clone());
        let AckDecision::Verify(job) = supervisor.submit_checkpoint_ack(&ack_one, 20, false) else {
            panic!("queued generation 1");
        };
        let outcome = run_job(&job);
        let result = verified_result(job.key, 1, outcome);
        supervisor.on_verification_result(&result, Instant::now()).unwrap();
        assert_eq!(verified_generation(&supervisor), 1);
        // A same-generation duplicate ACK is idempotent, not a new advance.
        let duplicate = supervisor.submit_checkpoint_ack(&ack_one, 20, false);
        let AckDecision::Duplicate(message) = duplicate else {
            panic!("duplicate generation must be idempotent");
        };
        assert_eq!(message.str_field("type").unwrap(), "WORKER_CHECKPOINT_VERIFIED");
        assert_eq!(verified_generation(&supervisor), 1);
        assert_eq!(service_counter(&supervisor, "ack_duplicate"), 1);
        // Same generation but different real-file content is a conflict: it must never
        // replace the confirmed generation (ABA guard).
        let conflicting = ack_one
            .clone()
            .set("file_digest", Json::str(Digest::of(b"other-bytes").hex()));
        let conflict = supervisor.submit_checkpoint_ack(&conflicting, 20, false);
        let AckDecision::Rejected(message) = conflict else {
            panic!("different content for the same generation is a conflict");
        };
        assert_eq!(message.str_field("reason").unwrap(), "CHECKPOINT_GENERATION_CONTENT_CONFLICT");
        assert_eq!(verified_generation(&supervisor), 1);
        assert_eq!(service_counter(&supervisor, "ack_conflict"), 1);
        // A newer generation advances only after its own real-file verification.
        let ack_two = commit_checkpoint(&dir, 2, 4, 18, false);
        let AckDecision::Verify(job) = supervisor.submit_checkpoint_ack(&ack_two, 20, false) else {
            panic!("queued generation 2");
        };
        supervisor
            .on_verification_result(&verified_result(job.key.clone(), 2, run_job(&job)), Instant::now())
            .unwrap();
        assert_eq!(verified_generation(&supervisor), 2);
        assert_eq!(verified_cursor(&supervisor), 4);
        // An old generation ACK can never advance nor regress the newer watermark.
        let stale = supervisor.submit_checkpoint_ack(&ack_one, 20, false);
        assert!(matches!(stale, AckDecision::Stale(_)));
        assert_eq!(verified_generation(&supervisor), 2);
        assert_eq!(verified_cursor(&supervisor), 4);
        assert_eq!(service_counter(&supervisor, "ack_stale"), 1);
    }

    #[test]
    fn task02_service_old_owner_ahead_and_identity_rejected() {
        let dir = test_dir("identity");
        let ack = commit_checkpoint(&dir, 1, 3, 17, false);
        let history = history_with_frames(4);
        let mut supervisor = supervisor(&dir, history);
        let old_owner = ack.clone().set("owner_session", Json::int(8));
        let AckDecision::Rejected(message) = supervisor.submit_checkpoint_ack(&old_owner, 20, false) else {
            panic!("old owner must be rejected");
        };
        assert_eq!(message.str_field("reason").unwrap(), "CHECKPOINT_OLD_OWNER");
        let ahead = ack.clone().set("input_cursor", Json::int(99));
        let AckDecision::Rejected(message) = supervisor.submit_checkpoint_ack(&ahead, 20, false) else {
            panic!("ahead cursor must be rejected");
        };
        assert_eq!(message.str_field("reason").unwrap(), "CHECKPOINT_INPUT_CURSOR_AHEAD");
        let accepted_ahead = ack.clone().set("accepted_cursor", Json::int(99));
        let AckDecision::Rejected(message) = supervisor.submit_checkpoint_ack(&accepted_ahead, 20, false) else {
            panic!("accepted cursor ahead of the Service Core must be rejected");
        };
        assert_eq!(message.str_field("reason").unwrap(), "CHECKPOINT_ACCEPTED_CURSOR_AHEAD");
        let wrong_manifest = ack.clone().set("manifest_digest", Json::str(Digest::of(b"other-manifest").hex()));
        let AckDecision::Rejected(message) = supervisor.submit_checkpoint_ack(&wrong_manifest, 20, false) else {
            panic!("manifest mismatch must be rejected");
        };
        assert_eq!(message.str_field("reason").unwrap(), "CHECKPOINT_IDENTITY_MISMATCH");
        let foreign_epoch = ack.clone().set("service_epoch", Json::int((TEST_EPOCH + 1) as i64));
        let AckDecision::Rejected(message) = supervisor.submit_checkpoint_ack(&foreign_epoch, 20, false) else {
            panic!("epoch mismatch must be rejected");
        };
        assert_eq!(message.str_field("reason").unwrap(), "CHECKPOINT_EPOCH_MISMATCH");
        let arbitrary_locator = ack.clone().set("file_name", Json::str("..\\escape.json"));
        let AckDecision::Rejected(message) = supervisor.submit_checkpoint_ack(&arbitrary_locator, 20, false) else {
            panic!("arbitrary locator must be rejected");
        };
        assert!(message.str_field("reason").unwrap().contains("CHECKPOINT_COMMIT_UNVERIFIED"));
        assert_eq!(verified_generation(&supervisor), 0);
        assert_eq!(service_counter(&supervisor, "ack_old_owner"), 1);
        assert_eq!(service_counter(&supervisor, "ack_ahead"), 1);
        assert_eq!(service_counter(&supervisor, "ack_accepted_cursor_ahead"), 1);
        assert_eq!(service_counter(&supervisor, "ack_identity_mismatch"), 3);
    }

    fn paused_checkpoint_fixture(dir: &Path) -> (DurableWorkerSupervisor, Json) {
        let mut owner = supervisor(dir, history_with_frames(4));
        let account = Json::object().set("cash_free", Json::str("199")).set("base_free", Json::str("1"))
            .set("position", Json::str("1")).set("projected_position", Json::str("1")).set("economic_revision", Json::int(41));
        let pending = Json::object().set("schema", Json::str("myrmeon-worker-pending-identity/1"))
            .set("pending_decisions", Json::object());
        let receipts = Json::object().set("schema", Json::str("myrmeon-worker-receipt-identity/1"))
            .set("last_decision_key", Json::str("decision-a")).set("accepted_cursor", Json::int(17))
            .set("receipts", Json::array(Vec::new()));
        let base = managed_metadata(3, 17, false).set("account", account.clone())
            .set("source_cuts", Json::array(vec![]))
            .set("dedup", Json::object().set("duplicate_events", Json::int(0))
                .set("stale_generation_events", Json::int(0)).set("window", Json::int(8192))
                .set("last_by_source", Json::object()).set("recent", Json::array(vec![])))
            .set("quality", Json::object().set("schema", Json::str("myrmeon-worker-gap-checkpoint/1"))
                .set("manifest", Json::str(test_manifest().hex())).set("gaps", Json::array(vec![]))
                .set("repairs", Json::object()));
        owner.paused_continuity = Some(crate::worker_checkpoint::paused_continuity_digest(&base).unwrap());
        let resume = base.get("resume").unwrap().clone()
            .set("last_decision_key", Json::str("decision-a")).set("accepted_cursor", Json::int(17))
            .set("pending_decisions", Json::object())
            .set("pending_digest", Json::str(Digest::of_json(&pending).hex()))
            .set("receipt_digest", Json::str(Digest::of_json(&receipts).hex()));
        let ack = crate::worker_checkpoint::PreparedCheckpoint::new(base.set("resume", resume), b"{}".to_vec())
            .encode_generation(1).unwrap().commit(&owner.state_file).unwrap().ack.unwrap();
        owner.catch_up_anchor = Some("decision-a".into());
        owner.catch_up = Some(CatchUpCheckpoint::AwaitingReady);
        assert!(matches!(owner.submit_checkpoint_ack(&ack, 20, false), AckDecision::Rejected(_)));
        assert!(owner.pending.is_none());
        owner.paused_account = Some(account);
        owner.catch_up = Some(CatchUpCheckpoint::AwaitingReport);
        assert!(matches!(owner.submit_checkpoint_ack(&ack, 20, false), AckDecision::Rejected(_)));
        assert!(owner.pending.is_none());
        owner.catch_up = Some(CatchUpCheckpoint::Reported { input: 3, accepted: 17, digest: Digest::of(b"{}") });
        (owner, ack)
    }

    #[test]
    fn shared_paper_same_generation_needs_the_reported_verification_job() {
        for change in ["early", "result", "foreign", "account", "history", "digest", "cursor", "anchor"] {
            let dir = test_dir(change);
            let (mut owner, ack) = paused_checkpoint_fixture(&dir);
            let report = owner.catch_up;
            let account = owner.paused_account.clone();
            if change == "early" {
                owner.catch_up = None;
                owner.paused_account = None;
            }
            let AckDecision::Verify(job) = owner.submit_checkpoint_ack(&ack, 20, false) else { panic!() };
            let mut result = verified_result(job.key.clone(), 1, Ok(run_job(&job).unwrap()));
            owner.catch_up = report;
            owner.paused_account = account;
            if change != "early" && change != "result" {
                result.catch_up_expected = Some(job.expected);
            }
            match change {
                "foreign" => result.catch_up_expected = Some(result.catch_up_expected.take().unwrap()
                    .set("file_digest", Json::str(Digest::ZERO.hex()))),
                "account" => owner.paused_account = Some(owner.paused_account.take().unwrap().set("cash_free", Json::str("198"))),
                "digest" => owner.catch_up = Some(CatchUpCheckpoint::Reported { input: 3, accepted: 17, digest: Digest::ZERO }),
                "cursor" => owner.catch_up = Some(CatchUpCheckpoint::Reported { input: 3, accepted: 18, digest: Digest::of(b"{}") }),
                "anchor" => owner.catch_up_anchor = None,
                "history" => owner.paused_continuity = None,
                _ => {}
            }
            let reply = owner.on_verification_result(&result, Instant::now()).unwrap();
            assert_eq!(reply.str_field("reason"), Ok("CATCH_UP_CHECKPOINT_BINDING_CHANGED"), "{change}");
            assert!(owner.pending.is_none() && owner.delivery.is_none());
            assert!(matches!(owner.catch_up, Some(CatchUpCheckpoint::Failed)));
            assert_eq!(owner.verified_generation, 0);
            assert_eq!(owner.history.lock().unwrap().durable_cursor, 0);
            assert!(owner.on_verification_result(&result, Instant::now()).is_none());
            assert!(matches!(owner.submit_checkpoint_ack(&ack, 20, false), AckDecision::Rejected(_)));
            drop(owner);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn shared_paper_no_account_refresh_without_original_input_history() {
        let dir = test_dir("paused-input-history");
        let (mut owner, ack) = paused_checkpoint_fixture(&dir);
        owner.paused_continuity = None;
        let AckDecision::Rejected(reply) = owner.submit_checkpoint_ack(&ack, 20, false) else { panic!() };
        assert_eq!(reply.str_field("reason"), Ok("PAUSED_INPUT_HISTORY_UNVERIFIED"));
        assert!(owner.pending.is_none() && owner.delivery.is_none());
        assert_eq!(owner.verified_generation, 0);
        drop(owner);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shared_paper_verified_file_cannot_arm_delivery_before_persisted_head() {
        let dir = test_dir("paused-reply-boundary");
        let (mut supervisor, ack) = paused_checkpoint_fixture(&dir);
        let AckDecision::Verify(job) = supervisor.submit_checkpoint_ack(&ack, 20, false) else {
            panic!("queued");
        };
        let now = Instant::now();
        let mut result = verified_result(job.key.clone(), 1, run_job(&job));
        result.catch_up_expected = Some(job.expected.clone());
        let reply = supervisor.on_verification_result(&result, now).unwrap();
        assert_eq!(reply.str_field("type"), Ok("WORKER_CHECKPOINT_VERIFIED"));
        assert!(supervisor.delivery.is_none());
        assert_eq!(service_counter(&supervisor, "reply_sent"), 0);
        assert!(supervisor.tick(now + CHECKPOINT_REPLY_INTERVAL * 2).0.is_empty());
        let AckDecision::Rejected(rejected) = supervisor.submit_checkpoint_ack(&ack, 20, false) else {
            panic!("a duplicate cannot publish an unbound acknowledgement");
        };
        assert_eq!(rejected.str_field("reason"), Ok("PAUSED_CHECKPOINT_NOT_PUBLISHED"));
        use crate::worker_checkpoint::matches_verified_file;
        matches_verified_file(&job.path, &reply).unwrap();
        let mut bytes = std::fs::read(&job.path).unwrap();
        bytes[0] ^= 1;
        std::fs::write(&job.path, &bytes).unwrap();
        assert!(matches_verified_file(&job.path, &reply).is_err());
        bytes[0] ^= 1;
        bytes.push(b' ');
        std::fs::write(&job.path, &bytes).unwrap();
        assert!(matches_verified_file(&job.path, &reply).is_err());
        std::fs::write(&job.path, &bytes[..bytes.len()-2]).unwrap();
        assert!(matches_verified_file(&job.path, &reply).is_err());
        drop(supervisor);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn task02_service_pending_slot_is_single_and_lost_reply_retry_is_bounded() {
        let dir = test_dir("bounded");
        let ack = commit_checkpoint(&dir, 1, 3, 17, false);
        let history = history_with_frames(4);
        let mut supervisor = supervisor(&dir, history);
        let AckDecision::Verify(job) = supervisor.submit_checkpoint_ack(&ack, 20, false) else {
            panic!("queued");
        };
        // A duplicate ACK while verification is pending must not enqueue a second read.
        let duplicate = supervisor.submit_checkpoint_ack(&ack, 20, false);
        assert!(matches!(duplicate, AckDecision::Duplicate(_)));
        assert_eq!(service_counter(&supervisor, "verify_queued"), 1);
        let now = Instant::now();
        supervisor
            .on_verification_result(&verified_result(job.key.clone(), 1, run_job(&job)), now)
            .unwrap();
        // Exactly one reply slot: no queue growth across retransmissions.
        let (messages, jobs) = supervisor.tick(now);
        assert!(messages.is_empty());
        assert!(jobs.is_none());
        let (messages, _) = supervisor.tick(now + CHECKPOINT_REPLY_INTERVAL * 2);
        assert_eq!(messages.len(), 1);
        let (messages, _) = supervisor.tick(now + CHECKPOINT_REPLY_INTERVAL * 4);
        assert_eq!(messages.len(), 1);
        let (messages, _) = supervisor.tick(now + CHECKPOINT_REPLY_INTERVAL * 8);
        assert!(messages.is_empty(), "retransmission is bounded, never an endless queue");
        assert_eq!(service_counter(&supervisor, "reply_retried"), 2);
        assert_eq!(service_counter(&supervisor, "reply_exhausted"), 1);
        // A timed-out verification is retried from the same single slot at most twice.
        let ack_two = commit_checkpoint(&dir, 2, 4, 18, false);
        let AckDecision::Verify(job) = supervisor.submit_checkpoint_ack(&ack_two, 20, false) else {
            panic!("queued second generation");
        };
        let retry_base = Instant::now();
        let first_retry = retry_base + CHECKPOINT_VERIFY_TIMEOUT + Duration::from_millis(1);
        let (_, retry) = supervisor.tick(first_retry);
        assert!(retry.is_some());
        let second_retry = first_retry + CHECKPOINT_VERIFY_TIMEOUT + CHECKPOINT_VERIFY_RETRY_INTERVAL
            + Duration::from_millis(2);
        let (_, retry) = supervisor.tick(second_retry);
        assert!(retry.is_some());
        let (messages, retry) = supervisor.tick(second_retry + CHECKPOINT_VERIFY_TIMEOUT + CHECKPOINT_VERIFY_RETRY_INTERVAL * 2 + Duration::from_millis(3));
        assert!(retry.is_none(), "verification retries are bounded");
        assert!(messages.iter().any(|message| message.str_field("type") == Ok("WORKER_CHECKPOINT_REJECTED")));
        assert_eq!(service_counter(&supervisor, "verify_timeout"), 1);
        assert_eq!(verified_generation(&supervisor), 1);
        let _ = job;
    }

    #[test]
    fn task02_service_numbered_stage_counters_are_separate() {
        let dir = test_dir("counters");
        let worker_counters = Json::object()
            .set("dirty", Json::int(3))
            .set("freeze", Json::int(2))
            .set("selected", Json::int(1))
            .set("encoded", Json::int(1))
            .set("file_committed", Json::int(1))
            .set("ack_verified", Json::int(0));
        let ack = commit_checkpoint(&dir, 1, 3, 17, false).set("worker_counters", worker_counters.clone());
        let history = history_with_frames(4);
        let mut supervisor = supervisor(&dir, history);
        let AckDecision::Verify(job) = supervisor.submit_checkpoint_ack(&ack, 20, false) else {
            panic!("queued");
        };
        supervisor
            .on_verification_result(&verified_result(job.key.clone(), 1, run_job(&job)), Instant::now())
            .unwrap();
        let status = supervisor.status_json();
        let relayed = status.get("worker_counters").unwrap();
        for key in ["dirty", "freeze", "selected", "encoded", "file_committed", "ack_verified"] {
            assert_eq!(relayed.int_field(key).unwrap(), worker_counters.int_field(key).unwrap());
        }
        let service = status.get("service_counters").unwrap();
        assert_eq!(service.int_field("ack_received").unwrap(), 1);
        assert_eq!(service.int_field("verify_ok").unwrap(), 1);
        assert_eq!(service.int_field("watermark_advanced").unwrap(), 1);
        // The two counter families do not alias each other.
        assert!(service.get("dirty").is_none());
        assert!(relayed.get("watermark_advanced").is_none());
    }

    #[test]
    fn task02_service_verification_is_consumed_off_the_calling_thread() {
        let dir = test_dir("offthread");
        let ack = commit_checkpoint(&dir, 1, 3, 17, false);
        let history = history_with_frames(4);
        let mut supervisor = supervisor(&dir, history);
        let AckDecision::Verify(job) = supervisor.submit_checkpoint_ack(&ack, 20, false) else {
            panic!("queued");
        };
        let caller = thread::current().id();
        let (sender, receiver) = mpsc::channel();
        let path = job.path.clone();
        let expected = job.expected.clone();
        let key = job.key.clone();
        let verifier = thread::spawn(move || {
            let outcome = verify_worker_checkpoint_file(&path, &expected);
            let _ = sender.send((thread::current().id(), verified_result(key, 1, outcome)));
        });
        let (verifier_thread, result) = receiver.recv_timeout(Duration::from_secs(10)).expect("background verification result");
        verifier.join().unwrap();
        assert_ne!(caller, verifier_thread, "the real-file read must not run on the Service event-loop thread");
        assert_eq!(result.outcome.as_ref().unwrap().str_field("schema").unwrap(), crate::worker_checkpoint::VERIFIED_SCHEMA);
        supervisor.on_verification_result(&result, Instant::now()).unwrap();
        assert_eq!(verified_generation(&supervisor), 1);
    }

    #[test]
    fn task02_service_suffix_persists_real_bytes_and_recovers_in_order() {
        let dir = test_dir("suffix");
        let suffix_root = dir.join("input-suffix");
        let mut store = InputSuffixStore::open(&suffix_root, 1024, 8 * 1024 * 1024).unwrap();
        for seq in 1..=5 {
            assert!(store.append(seq, &frame_bytes(seq)));
        }
        store.flush().unwrap();
        let recovery = store.recover_after(2).unwrap();
        assert_eq!(recovery.frames.len(), 3);
        for (offset, frame) in recovery.frames.iter().enumerate() {
            assert_eq!(frame.as_ref(), frame_bytes(3 + offset as u64).as_slice());
        }
        // A fresh instance (a different Service process) re-reads the real files and
        // replays exactly the same bytes in the same order.
        let mut reopened = InputSuffixStore::open(&suffix_root, 1024, 8 * 1024 * 1024).unwrap();
        let recovery = reopened.recover_after(0).unwrap();
        assert_eq!(recovery.frames.len(), 5);
        for (offset, frame) in recovery.frames.iter().enumerate() {
            assert_eq!(frame.as_ref(), frame_bytes(1 + offset as u64).as_slice());
        }
        assert_eq!(recovery.durable_end, 5);
        assert_eq!(recovery.last_appended, 5);
        // A crash-truncated final line is not accepted as data, and it is repaired so the
        // next append starts from a valid complete prefix.
        // Directory iteration may return suffix-meta.json before the input segment.
        let segment = reopened.active.as_ref().unwrap().path.clone();
        let mut bytes = std::fs::read(&segment).unwrap();
        bytes.extend_from_slice(b"{\"schema\":\"myrmeon-worker-input-suffix-line/1\",\"cursor\":6");
        std::fs::write(&segment, &bytes).unwrap();
        let mut reopened = InputSuffixStore::open(&suffix_root, 1024, 8 * 1024 * 1024).unwrap();
        assert_eq!(reopened.recover_after(0).unwrap().frames.len(), 5);
        assert!(reopened.append(6, &frame_bytes(6)));
        reopened.flush().unwrap();
        assert_eq!(reopened.recover_after(5).unwrap().frames.len(), 1);
    }

    #[test]
    fn task02_service_suffix_preserves_corrupt_records_and_checks_the_retained_prefix() {
        let root = test_dir("suffix-corrupt").join("input-suffix");
        let open = || InputSuffixStore::open(&root, 1024, 8 * 1024 * 1024);
        let mut store = open().unwrap();
        for n in 1..=2 { assert!(store.append(n, &frame_bytes(n))); }
        store.flush().unwrap();
        let path = root.join(suffix_segment_name(1));
        let first = suffix_line(1, &frame_bytes(1));
        let second = suffix_line(2, &frame_bytes(2));
        let good = std::fs::read(&path).unwrap();
        for bad in [
            [first.clone(), b"bad\n".to_vec()].concat(),
            [first.clone(), b"unfinished".to_vec()].concat(),
            [first.clone(), suffix_line(2, &frame_bytes(1))].concat(),
            [suffix_line(1, &frame_bytes(2)), second.clone()].concat(),
            [good.clone(), suffix_line(3, &frame_bytes(3))].concat(),
            [good.clone(), b"\n".to_vec()].concat(),
        ] {
            std::fs::write(&path, &bad).unwrap();
            assert!(store.recover_after(2).is_err());
            assert!(open().is_err());
            assert_eq!(std::fs::read(&path).unwrap(), bad);
        }
        std::fs::write(&path, &good).unwrap();
        let meta = InputSuffixStore::meta_path(&root);
        let saved = std::fs::read(&meta).unwrap();
        std::fs::remove_file(&meta).unwrap();
        assert!(open().is_err());
        std::fs::write(&meta, saved).unwrap();
        assert_eq!(open().unwrap().recover_after(1).unwrap().frames.len(), 1);
        store.evict_through(2).unwrap();
        let torn = root.join(suffix_segment_name(3));
        std::fs::write(&torn, b"{").unwrap();
        let mut after = open().unwrap();
        assert!(after.recover_after(1).is_err());
        assert!(after.recover_after(2).unwrap().frames.is_empty());
        assert!(after.append(3, &frame_bytes(3)));
        after.flush().unwrap();
        assert_eq!(open().unwrap().recover_after(2).unwrap().frames.len(), 1);
    }

    #[test]
    fn task02_service_suffix_budget_fences_only_the_affected_scope() {
        let affected_root = test_dir("suffix-budget-affected");
        let mut affected = InputSuffixStore::open_budgeted(&affected_root, 1024, 8 * 1024 * 1024, 2048).unwrap();
        let mut appended = 0u64;
        for seq in 1..=64 {
            if !affected.append(seq, &frame_bytes(seq)) {
                break;
            }
            appended = seq;
        }
        assert!(appended > 0 && appended < 64);
        assert_eq!(affected.fence_reason(), Some("SUFFIX_DISK_BUDGET_EXHAUSTED"));
        assert_eq!(affected.status_json().str_field("fenced").unwrap(), "SUFFIX_DISK_BUDGET_EXHAUSTED");
        // The frame that could not be persisted is NOT silently accepted: the caller can
        // fence only its own strategy while every other scope keeps recording.
        assert!(!affected.append(appended + 1, &frame_bytes(appended + 1)));
        let unaffected_root = test_dir("suffix-budget-unaffected");
        let mut unaffected = InputSuffixStore::open_budgeted(&unaffected_root, 1024, 8 * 1024 * 1024, 2048).unwrap();
        for seq in 1..=3 {
            assert!(unaffected.append(seq, &frame_bytes(seq)));
        }
        assert!(unaffected.flush().is_ok());
        assert!(unaffected.fence_reason().is_none());
    }

    #[test]
    fn task02_service_suffix_evicts_only_after_verified_watermark() {
        let dir = test_dir("suffix-evict");
        let suffix_root = dir.join("input-suffix");
        let mut store = InputSuffixStore::open(&suffix_root, 1024, 8 * 1024 * 1024).unwrap();
        for seq in 1..=600 {
            assert!(store.append(seq, &frame_bytes(seq)));
        }
        store.flush().unwrap();
        // Verified watermark at cursor 512: only the fully covered segment is removed,
        // and recovery below that boundary then refuses instead of pretending the
        // shortened prefix is still a complete deterministic history.
        store.evict_through(512).unwrap();
        let recovery = store.recover_after(512).unwrap();
        assert_eq!(recovery.frames.len(), 88);
        assert!(store.recover_after(0).is_err());
        assert!(store.recover_after(511).is_err());
        assert_eq!(store.status_json().int_field("evicted").unwrap(), 1);
        assert_eq!(store.status_json().int_field("flushed_cursor").unwrap(), 600);
    }

    #[test]
    fn task02_service_suffix_recovers_only_complete_durable_prefix() {
        let dir = test_dir("suffix-gap");
        let suffix_root = dir.join("input-suffix");
        let mut store = InputSuffixStore::open(&suffix_root, 1024, 8 * 1024 * 1024).unwrap();
        for seq in 1..=4 {
            assert!(store.append(seq, &frame_bytes(seq)));
        }
        store.flush().unwrap();
        assert!(store.append(5, &frame_bytes(5)));
        // Frame 5 is recorded in memory but not durable (crash before flush).
        let mut reopened = InputSuffixStore::open(&suffix_root, 1024, 8 * 1024 * 1024).unwrap();
        assert_eq!(reopened.recover_after(4).unwrap().frames.len(), 0);
        let gap = reopened.recover_after(5).expect_err("a checkpoint beyond the durable suffix must be refused");
        assert!(gap.to_string().contains("suffix"), "{gap}");
        // The clean boundary path makes every recorded frame durable first.
        assert!(reopened.append(5, &frame_bytes(5)));
        let (flushed, last) = reopened.flush_for_clean_boundary().unwrap();
        assert_eq!((flushed, last), (5, 5));
        let mut after_clean = InputSuffixStore::open(&suffix_root, 1024, 8 * 1024 * 1024).unwrap();
        assert_eq!(after_clean.recover_after(4).unwrap().frames.len(), 1);
        assert_eq!(after_clean.recover_after(5).unwrap().frames.len(), 0);
    }

    #[test]
    fn task02_service_suffix_recovery_is_bounded_by_the_recovery_cache() {
        let dir = test_dir("suffix-bound");
        let suffix_root = dir.join("input-suffix");
        let mut store = InputSuffixStore::open_budgeted(&suffix_root, 4, 8 * 1024 * 1024, 1024 * 1024).unwrap();
        for seq in 1..=10 {
            assert!(store.append(seq, &frame_bytes(seq)));
        }
        store.flush().unwrap();
        let bounded = store.recover_after(0).expect_err("more than the recovery frame budget must be refused");
        assert!(matches!(bounded, EconError::LimitExceeded { .. }));
    }

    // ---------------------------------------------------------------------------------
    // R9 task 03: normal STOP final boundary / verified final checkpoint / real PID exit,
    // abnormal fail-closed behaviour, and cross-Service clean restore from real files.
    // ---------------------------------------------------------------------------------

    fn final_boundary_message(cursor: u64, accepted: u64) -> Json {
        Json::object()
            .set("type", Json::str("FINAL_INPUT_BOUNDARY"))
            .set("schema", Json::str("myrmeon-final-input-boundary/1"))
            .set("scope", Json::str(TEST_SCOPE))
            .set("strategy", Json::str(TEST_STRATEGY))
            .set("manifest_digest", Json::str(test_manifest().hex()))
            .set("program_digest", Json::str(test_program().hex()))
            .set("service_epoch", Json::int(TEST_EPOCH as i64))
            .set("owner_session", Json::int(TEST_OWNER_SESSION as i64))
            .set("auth_generation", Json::int(TEST_AUTH_GENERATION as i64))
            .set("input_cursor", Json::int(cursor as i64))
            .set("accepted_cursor", Json::int(accepted as i64))
    }

    fn saved_resume(cursor: u64, accepted: u64, clean_close: bool) -> Json {
        Json::object()
            .set("scope", Json::str(TEST_SCOPE))
            .set("paper_recovery_policy", Json::str("DETERMINISTIC_COMPONENTS"))
            .set("service_epoch", Json::int(TEST_EPOCH as i64))
            .set("input_cursor", Json::int(cursor as i64))
            .set("accepted_cursor", Json::int(accepted as i64))
            .set("owner_session", Json::int(TEST_OWNER_SESSION as i64))
            .set("auth_generation", Json::int(TEST_AUTH_GENERATION as i64))
            .set("pending_digest", Json::str(managed_pending_digest()))
            .set("receipt_digest", Json::str(managed_receipt_digest()))
            .set("clean_close", Json::Bool(clean_close))
    }

    fn submit_and_verify(
        supervisor: &mut DurableWorkerSupervisor,
        ack: &Json,
        service_accepted_cursor: u64,
        generation: u64,
    ) -> Json {
        let AckDecision::Verify(job) = supervisor.submit_checkpoint_ack(ack, service_accepted_cursor, false) else {
            panic!("a valid committed generation must be queued for real-file verification");
        };
        let outcome = run_job(&job);
        supervisor
            .on_verification_result(&verified_result(job.key, generation, outcome), Instant::now())
            .expect("verification result must produce a reply")
    }

    #[cfg(windows)]
    fn spawn_real_exit(exit_code: i32) -> (Json, u32) {
        let mut child = std::process::Command::new("cmd")
            .args(["/C", &format!("exit {exit_code}")])
            .spawn()
            .expect("spawn a real child process");
        let pid = child.id();
        let status = child.wait().expect("wait for the real child process");
        (final_process_json(true, pid, &status), pid)
    }

    #[cfg(windows)]
    #[test]
    fn task03_normal_stop_needs_final_boundary_verified_checkpoint_and_pid_exit() {
        let dir = test_dir("final-normal");
        let mut supervisor = empty_supervisor(&dir, history_with_frames(3));
        {
            let suffix = supervisor.suffix().clone();
            let mut suffix = suffix.lock().unwrap();
            for seq in 1..=3 {
                assert!(suffix.append(seq, &frame_bytes(seq)));
            }
            assert_eq!(suffix.flush_for_clean_boundary().unwrap(), (3, 3));
        }
        assert!(supervisor.begin_final_boundary(final_boundary_message(3, 17), 3, 17));
        // A normal coalesced (non clean-close) commit never completes the final proof.
        let ordinary = commit_checkpoint(&dir, 1, 3, 17, false);
        let reply = submit_and_verify(&mut supervisor, &ordinary, 20, 1);
        assert_eq!(reply.str_field("type").unwrap(), "WORKER_CHECKPOINT_VERIFIED");
        assert!(supervisor.final_checkpoint.is_none());
        // The clean-close final commit at the exact boundary is verified from the real file.
        let final_ack = commit_checkpoint(&dir, 2, 3, 17, true);
        submit_and_verify(&mut supervisor, &final_ack, 20, 2);
        let checkpoint = supervisor.final_checkpoint.clone().expect("final checkpoint verified");
        assert!(checkpoint.clean_close);
        assert_eq!(supervisor.flush_for_final_boundary().unwrap(), (3, 3));
        let (process, pid) = spawn_real_exit(0);
        assert!(pid > 0);
        assert_eq!(process.int_field("exit_code").unwrap(), 0);
        assert_eq!(process.get("process_exit").and_then(Json::as_bool), Some(true));
        let document = supervisor.final_proof_document(&process).expect("final proof document");
        let states = document.get("states").cloned().expect("states");
        for key in ["stop_effective", "durable_stop_ack", "worker_final_completion", "process_exit"] {
            assert_eq!(states.get(key).and_then(Json::as_bool), Some(true), "state {key}");
        }
        assert_eq!(states.get("clean_completion"), None, "the runtime overlays the final four-state document");
        let sealed = write_final_stop_proof(&dir, document).expect("sealed proof durable write");
        assert!(sealed.get("seal").is_some());
        let loaded = load_final_stop_proof(&dir).expect("read back").expect("proof present");
        assert_eq!(loaded.get("process").and_then(|process| process.int_field("pid").ok()), Some(pid as i64));
    }

    #[cfg(windows)]
    #[test]
    fn task03_nonzero_or_missing_process_exit_is_not_clean() {
        let (process, _) = spawn_real_exit(3);
        assert_eq!(process.int_field("exit_code").unwrap(), 3);
        assert_eq!(process.get("success").and_then(Json::as_bool), Some(false));
        assert_eq!(process.get("process_exit").and_then(Json::as_bool), Some(true));
    }

    fn test_final_stop(supervisor: Arc<Mutex<DurableWorkerSupervisor>>) -> FinalStopState {
        FinalStopState {
            strategy: StrategyId::new(TEST_STRATEGY).unwrap(),
            command_id: "stop-command-1".into(),
            durable_stop_ack: true,
            supervisor,
            boundary: final_boundary_message(3, 17),
            owner_session: TEST_OWNER_SESSION,
            pid: 4242,
            started_at: Instant::now(),
            deadline: Instant::now() + FINAL_STOP_TIMEOUT,
            worker_final_boundary_acked: false,
            suffix_flushed: None,
            process: None,
            clean: false,
            not_clean_reason: None,
            failed_cleanup_complete: false,
            boundary_resends: 0,
            next_boundary_at: Instant::now(),
        }
    }

    #[test]
    fn task03_replacement_retires_only_finished_final_stop_owner() {
        let dir = test_dir("final-stop-owner");
        let previous = Arc::new(Mutex::new(supervisor(&dir, history_with_frames(0))));
        let old_key = previous.lock().unwrap().key.clone();
        let mut replacement_identity = test_identity();
        replacement_identity.owner_session += 1;
        replacement_identity.manifest = Digest::of(b"replacement manifest").hex();
        let replacement = Arc::new(Mutex::new(
            DurableWorkerSupervisor::new(
                replacement_identity,
                dir.join("replacement"),
                history_with_frames(0),
                1024,
                8 * 1024 * 1024,
            )
            .unwrap(),
        ));
        let replacement_key = replacement.lock().unwrap().key.clone();
        let mut workers = BTreeMap::from([
            (old_key.clone(), previous.clone()),
            (replacement_key.clone(), replacement.clone()),
        ]);
        let state = test_final_stop(previous);
        let strategy = state.strategy.clone();
        let mut final_stops = BTreeMap::from([(strategy.clone(), state)]);

        retire_final_stop_for_replacement(&mut final_stops, &mut workers, &strategy, TEST_OWNER_SESSION + 1);
        assert!(final_stops.contains_key(&strategy));
        assert!(workers.contains_key(&old_key));

        final_stops.get_mut(&strategy).unwrap().clean = true;
        let proof = write_final_stop_proof(&dir, Json::object().set("command_id", Json::str("stop-command-1"))).unwrap();
        retire_final_stop_for_replacement(&mut final_stops, &mut workers, &strategy, TEST_OWNER_SESSION);
        assert!(final_stops.contains_key(&strategy));

        retire_final_stop_for_replacement(&mut final_stops, &mut workers, &strategy, TEST_OWNER_SESSION + 1);
        assert!(final_stops.is_empty());
        assert!(!workers.contains_key(&old_key));
        assert!(Arc::ptr_eq(&workers[&replacement_key], &replacement));
        assert_eq!(load_final_stop_proof(&dir).unwrap(), Some(proof));
    }

    #[test]
    fn task03_four_stop_states_are_independently_observable() {
        let dir = test_dir("final-states");
        let supervisor = Arc::new(Mutex::new(supervisor(&dir, history_with_frames(0))));
        let mut state = test_final_stop(supervisor);
        let early = final_stop_states_json(&state, false);
        assert_eq!(early.get("stop_effective").and_then(Json::as_bool), Some(true));
        assert_eq!(early.get("durable_stop_ack").and_then(Json::as_bool), Some(true));
        assert_eq!(early.get("worker_final_completion").and_then(Json::as_bool), Some(false));
        assert_eq!(early.get("process_exit").and_then(Json::as_bool), Some(false));
        assert_eq!(early.get("cross_service_restore_allowed").and_then(Json::as_bool), Some(false));
        assert_eq!(early.int_field("pid").unwrap(), 4242);
        state.worker_final_boundary_acked = true;
        let final_done = final_stop_states_json(&state, true);
        assert_eq!(final_done.get("worker_final_completion").and_then(Json::as_bool), Some(true));
        assert_eq!(final_done.get("process_exit").and_then(Json::as_bool), Some(false));
        assert_eq!(final_done.get("clean_completion").and_then(Json::as_bool), Some(false));
        #[cfg(windows)]
        {
            let (process, _) = spawn_real_exit(0);
            state.process = Some(process);
            state.clean = true;
            let clean = final_stop_states_json(&state, true);
            assert_eq!(clean.get("process_exit").and_then(Json::as_bool), Some(true));
            assert_eq!(clean.get("worker_final_completion").and_then(Json::as_bool), Some(true));
            assert_eq!(clean.get("clean_completion").and_then(Json::as_bool), Some(true));
            assert_eq!(clean.get("cross_service_restore_allowed").and_then(Json::as_bool), Some(true));
        }
    }

    #[cfg(windows)]
    #[test]
    fn task03_cross_service_clean_restore_re_verifies_real_files() {
        let dir = test_dir("cross-service");
        let mut first = empty_supervisor(&dir, history_with_frames(3));
        {
            let suffix = first.suffix().clone();
            let mut suffix = suffix.lock().unwrap();
            for seq in 1..=3 {
                assert!(suffix.append(seq, &frame_bytes(seq)));
            }
            assert_eq!(suffix.flush_for_clean_boundary().unwrap(), (3, 3));
        }
        assert!(first.begin_final_boundary(final_boundary_message(3, 17), 3, 17));
        let final_ack = commit_checkpoint(&dir, 1, 3, 17, true);
        submit_and_verify(&mut first, &final_ack, 20, 1);
        assert!(first.final_checkpoint.is_some());
        assert_eq!(first.flush_for_final_boundary().unwrap(), (3, 3));
        let (process, _) = spawn_real_exit(0);
        let document = first.final_proof_document(&process).expect("proof document");
        write_final_stop_proof(&dir, document).expect("sealed clean proof");
        drop(first); // the first Service instance is gone

        // A different Service instance re-opens the same trusted root and must re-verify
        // the real final checkpoint file + the durable suffix instead of trusting memory.
        let mut second = supervisor(&dir, history_with_frames(0));
        let saved = saved_resume(3, 17, true);
        let (proof, frames) = second
            .cross_service_clean_restore(&saved)
            .expect("cross-service restore")
            .expect("clean proof accepted");
        assert_eq!(proof.uint_field::<u64>("input_cursor").unwrap(), 3);
        assert_eq!(proof.uint_field::<u64>("accepted_cursor").unwrap(), 17);
        assert!(frames.is_empty(), "the final boundary consumed every input");
        assert_eq!(service_counter(&second, "clean_restore"), 1);
        // A resume that claims clean_close but is not the sealed final boundary is refused.
        assert!(second.cross_service_clean_restore(&saved_resume(2, 17, true)).unwrap().is_none());
        // An abnormal EOF resume (not a clean close) is never a clean restore.
        assert!(second.cross_service_clean_restore(&saved_resume(3, 17, false)).unwrap().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn task03_abnormal_crash_or_missing_suffix_never_accepts_clean_restore() {
        let dir = test_dir("abnormal");
        let mut first = empty_supervisor(&dir, history_with_frames(3));
        assert!(first.begin_final_boundary(final_boundary_message(3, 17), 3, 17));
        // An abnormal/EOF final save is not a clean-close commit: no final proof facts.
        let ack = commit_checkpoint(&dir, 1, 3, 17, false);
        submit_and_verify(&mut first, &ack, 20, 1);
        assert!(first.final_checkpoint.is_none());
        assert!(first.final_proof_document(&Json::object()).is_none());
        // No sealed proof at all: a later Service cannot claim a clean restore.
        let mut second = supervisor(&dir, history_with_frames(0));
        assert!(second.cross_service_clean_restore(&saved_resume(3, 17, true)).unwrap().is_none());
        // Even with a syntactically valid sealed proof, an unflushed/empty persisted
        // suffix must fail closed instead of pretending the boundary is complete.
        let proof_states = Json::object()
            .set("stop_effective", Json::Bool(true))
            .set("durable_stop_ack", Json::Bool(true))
            .set("worker_final_completion", Json::Bool(true))
            .set("process_exit", Json::Bool(true));
        let proof_document = Json::object()
            .set("schema", Json::str("myrmeon-worker-final-stop-proof/1"))
            .set("scope", Json::str(TEST_SCOPE))
            .set("strategy", Json::str(TEST_STRATEGY))
            .set("manifest_digest", Json::str(test_manifest().hex()))
            .set("program_digest", Json::str(test_program().hex()))
            .set("service_epoch", Json::int(TEST_EPOCH as i64))
            .set("owner_session", Json::int(TEST_OWNER_SESSION as i64))
            .set("auth_generation", Json::int(TEST_AUTH_GENERATION as i64))
            .set("input_cursor", Json::int(3))
            .set("accepted_cursor", Json::int(17))
            .set("checkpoint_generation", ack.get("checkpoint_generation").cloned().unwrap_or(Json::Null))
            .set("checkpoint_input_cursor", Json::int(3))
            .set("checkpoint_accepted_cursor", Json::int(17))
            .set("checkpoint_payload_seal", ack.get("payload_seal").cloned().unwrap_or(Json::Null))
            .set("checkpoint_file_digest", ack.get("file_digest").cloned().unwrap_or(Json::Null))
            .set("checkpoint_file_size", ack.get("file_size").cloned().unwrap_or(Json::Null))
            .set("checkpoint_file_name", ack.get("file_name").cloned().unwrap_or(Json::Null))
            .set("pending_digest", Json::str(managed_pending_digest()))
            .set("receipt_digest", Json::str(managed_receipt_digest()))
            .set("states", proof_states);
        write_final_stop_proof(&dir, proof_document).unwrap();
        let refused = second.cross_service_clean_restore(&saved_resume(3, 17, true));
        assert!(refused.is_err(), "a clean restore without the durable suffix must fail closed");
    }
}
