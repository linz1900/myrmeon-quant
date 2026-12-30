//! myrmeon-core: pure, dependency-free financial and protocol kernel for MYRMEON-C-PROD V2.1.
//!
//! The crate contains no I/O. Every financial value is an exact fixed-point integer;
//! floats never appear in financial values or in canonical identity encodings.

pub mod component;
pub mod capital;
pub mod grant_diff;
pub mod coordination;
pub mod core;
pub mod cancel;
pub mod market;
pub mod manifest_validation;
pub mod delivery;
pub mod error;
pub mod event;
pub mod exit_schedule;
pub mod fee_rules;
pub mod fixed;
pub mod ids;
pub mod json;
pub mod ledger;
mod legacy_profile;
pub mod listing;
pub mod local_series;
pub mod migration;
pub mod multidomain;
pub mod native_order;
pub mod oms;
pub mod perp;
pub mod perp_execution;
pub mod prediction_receipt;
pub mod replay;
pub mod risk;
pub mod sha256;
pub mod simulation;
pub mod state;
pub mod strategy;
pub mod time;
pub mod trading_calendar;
pub mod valuation;
pub mod wire_capabilities;

pub use error::{EconError, Result};
pub use fixed::{Bps, Cash, Price, Qty};
pub use ids::{
    ActionIndex, ClientOrderId, DecisionKey, Digest, DomainId, InstrumentId, LogicalOrderId,
    LogicalRunId, Mode, RiskDomainId, ScopeId, StrategyId, TriggerKey, VenueId,
};
pub use json::{digest_json, Json};
pub use component::{
    CalculationPlan, CompiledPlan, ComponentDescriptor, ComponentFactory, ComponentInstance,
    ComponentLimits, ComponentRegistry, ComponentUnit, ComponentValue, InputBinding, InputSource,
    ValueState,
};
pub use market::{
    AdapterCapability, ChannelKind, Continuity, MarketDataAdapter, MarketPayload, NormalizedMarketEvent,
    QualityStatus, SourceBinding,
};
pub use perp::{PerpLedger, PerpMarginParams, PerpOrderOptions, PerpPosition, PerpSettlement};
pub use sha256::{hmac_sha256, sha256, Digest32};
pub use state::{ReplayDisposition, ReplayOutcome, ReplaySummary, CORE_STATE_SCHEMA};

/// Candidate schema/profile constants fixed by contracts/INTERFACE-LOCK.json.
pub const PROFILE: &str = "myrmeon-c-prod/2";
pub const CONTRACT_REVISION: &str = "2.1";
pub const IDENTITY_SCHEMA: &str = "myrmeon-identity/1";
pub const EVENT_SCHEMA: &str = "myrmeon-domain-event/2";
pub const REPLAY_ORDER_SCHEMA: &str = "myrmeon-replay-order/1";
pub const JOURNAL_SCHEMA: &str = "myrmeon-journal/1";
pub const STRATEGY_SCHEMA: &str = "myrmeon-strategy-manifest/1";
