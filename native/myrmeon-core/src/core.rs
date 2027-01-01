//! Trusted Economic Core: one single writer per risk domain.
//!
//! `admit` is the only path that installs funds, orders, behavior occupancy and
//! economic events; it never awaits I/O and never releases state on partial failure.
//! Transport facts and venue reports are installed through separate entry points and
//! always produce their own domain events.

#[path = "account_observations.rs"]
mod account_observations;
#[path = "order_scope.rs"]
mod order_scope;
pub use order_scope::{OrderScope, PlacementPredecessor};
#[path = "cancel_refusal.rs"]
mod cancel_refusal;
#[path = "terminal_evidence.rs"]
mod terminal_evidence;
#[path = "external_order.rs"]
mod external_order;
#[path = "spot_inventory.rs"]
mod spot_inventory;
pub use spot_inventory::{SpotInventoryPage, SpotInventoryScan};
#[path = "independent_spot.rs"]
mod independent_spot;
pub use independent_spot::IndependentSpotEvidence;
#[path = "shutdown.rs"]
mod shutdown;
pub use shutdown::ShutdownCut;
#[path = "claim_fifo.rs"]
mod claim_fifo;
#[path = "paper_quote_fee.rs"]
mod paper_quote_fee;
#[path = "paper_maintenance.rs"]
mod paper_maintenance;
#[path = "spot_pending.rs"]
mod spot_pending;
use spot_pending::PendingStamp;
#[path = "compact_recovery_image.rs"]
mod compact_recovery_image;
#[path = "personal_market.rs"]
mod personal_market;
#[path = "personal_request.rs"]
mod personal_request;
#[path = "prediction_recovery.rs"]
mod prediction_recovery;
pub use prediction_recovery::PredictionRecoveryHold;
#[path = "client_range.rs"]
mod client_range;
pub use client_range::{ClientIdFormat, ClientRangeRequest, ClientSlot};
#[path = "interval_registry.rs"]
mod interval_registry;
pub use interval_registry::IntervalPair;
#[path = "core_capital.rs"]
mod core_capital;
#[path = "shared_cash.rs"]
mod shared_cash;
#[path = "risk_records.rs"]
mod risk_records;
#[path = "position_limit.rs"]
mod position_limit;
pub use position_limit::VERSION as POSITION_RISK_VERSION;
#[path = "order_archive.rs"]
mod order_archive;
pub use order_archive::HistoricalOrderReader;
#[path = "performance.rs"]
mod performance;
#[path = "prediction_redemption.rs"]
mod prediction_redemption;
use account_observations::AccountObservations;
use crate::capital::{CapitalContractKind, CapitalState};
use crate::coordination::{BehaviorCoordinator, BehaviorIntent};
use crate::error::{EconError, Result};
use crate::event::{
    Action, ApprovedOrderRef, DecisionProposal, DecisionReceipt, Disposition, DomainDescriptor,
    DomainEvent, DomainEventType, ExactCutRef, SpotFeePolicy, TransportFact, VenueReport,
    VenueReportKind,
};
use crate::fixed::{Bps, Cash, Price, Qty};
use crate::ids::{
    ActionIndex, AssetId, ClientOrderId, Digest, DomainId, InstrumentId, LogicalOrderId,
    LogicalRunId, Mode, Product, RiskDomainId, ScopeId, SendAttemptId, Side, StrategyId, VenueId,
};
use crate::json::Json;
use crate::ledger::{cash_to_qty, DomainLedger, FillSettlement};
/// The desktop's 18-digit account-policy placeholder, with eight fractional
/// digits, is never an order payment cap or a grant of spending authority.
const ACCOUNT_LIMIT_PLACEHOLDER_RAW: i128 = 10_i128.pow(26) - 1;

use crate::oms::{OrderEntry, OrderState};
use crate::perp::{PerpLedger, PerpMarginParams, PerpOrderOptions, PerpSettlement, PositionSide};
use crate::risk::{CapitalAuthorization, RiskLimits, RiskView};
use crate::simulation::VenueTrade;
use crate::state::{ReplayDisposition, ReplayOutcome, ReplaySummary, CORE_STATE_SCHEMA};
use crate::time::{LogicalTime, MonoTime, TimelineId};
use std::sync::Arc;

/// Existing per-proposal Economic Core admission bound. Independent of the program's
/// approved resource declaration and cumulative financial risk limits.
pub const MAX_PROPOSAL_ACTIONS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EconomicCoreConfig {
    pub descriptor: DomainDescriptor,
    pub base: AssetId,
    pub quote: AssetId,
    pub fee_bps: Bps,
    pub limits: RiskLimits,
    pub capital: CapitalAuthorization,
    pub client_namespace: String,
    pub logical_run: LogicalRunId,
    pub next_client_ordinal: u64,
    pub order_deadline_ns: i64,
    pub risk_contract_version: String,
}

pub use crate::legacy_profile::validate_instrument_assets;
use crate::legacy_profile::{LegacyProfile, MarketBindings};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionRecord {
    pub original_proposal: Option<DecisionProposal>,
    pub strategy: Option<StrategyId>,
    pub payload_digest: Digest,
    pub receipt: DecisionReceipt,
}

/// Additive durable identity sidecar schema for the consumed-trigger index.
pub const DECISION_IDENTITY_SCHEMA: &str = "myrmeon-decision-identity/1";

/// Stable economic answer for one `admit` call.
///
/// The kernel separates "a decision was accepted/recorded" from "new economic
/// responsibility was installed". Only a newly installed accepted decision may be sent to
/// the Gateway, exactly once. A repeated accepted decision returns the original
/// disposition and order refs with `should_submit == false`, so no conforming caller can
/// resubmit it or reserve funds twice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionAdmission {
    /// Newly authorized cancel attempts for installed orders. A duplicate decision has none.
    pub cancel_intents: Vec<crate::cancel::CancelIntent>,
    pub receipt: DecisionReceipt,
    /// New order/reservation responsibility was installed by this call.
    pub installed: bool,
    /// The caller must submit `receipt.order_refs` to the actual writer exactly once.
    pub should_submit: bool,
    /// This call was a repeat of an already recorded decision (same or same-origin key).
    pub duplicate: bool,
}

enum EconomicAdmission {
    Strategy(DecisionAdmission),
    Personal(Option<ApprovedOrderRef>),
}

#[derive(Clone, Copy)]
struct StrategyIntake<'a> {
    proposal: &'a DecisionProposal,
    proof: Option<&'a independent_spot::Proof>,
}

impl DecisionAdmission {
    pub fn order_refs(&self) -> &[ApprovedOrderRef] {
        &self.receipt.order_refs
    }

    pub fn disposition(&self) -> &Disposition {
        &self.receipt.disposition
    }

    /// Final state for durable/reporting consumers: Duplicate is surfaced for any repeat.
    pub fn is_duplicate(&self) -> bool {
        self.duplicate
    }

    /// Refs a caller may submit; empty unless this call installed them.
    pub fn submission_refs(&self) -> &[ApprovedOrderRef] {
        if self.should_submit {
            &self.receipt.order_refs
        } else {
            &[]
        }
    }
}

/// Stable Core-accepted decision cursor handed to a (possibly restarted) Worker.
///
/// Every field is derived from already durable kernel state (the decision receipt keyed by
/// the stable `DecisionKey`), so restoring a semantic snapshot reproduces the same cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreAcceptedDecisionCursor {
    pub decision_key: String,
    pub strategy: StrategyId,
    pub logical_run: LogicalRunId,
    pub accepted_decision_prefix: u64,
    pub economic_revision: u64,
    pub predecessor_revision: u64,
    pub disposition: Disposition,
    pub intent_ids: Vec<LogicalOrderId>,
}

impl CoreAcceptedDecisionCursor {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-core-decision-cursor/1"))
            .set("decision_key", Json::str(self.decision_key.clone()))
            .set("strategy", Json::str(self.strategy.as_str()))
            .set("logical_run", Json::str(self.logical_run.as_str()))
            .set(
                "accepted_decision_prefix",
                Json::int(self.accepted_decision_prefix as i64),
            )
            .set("economic_revision", Json::int(self.economic_revision as i64))
            .set(
                "predecessor_revision",
                Json::int(self.predecessor_revision as i64),
            )
            .set("disposition", self.disposition.to_json())
            .set(
                "intent_ids",
                Json::array(
                    self.intent_ids
                        .iter()
                        .map(|id| Json::str(id.hex()))
                        .collect(),
                ),
            )
    }

    pub fn from_json(value: &Json) -> Result<CoreAcceptedDecisionCursor> {
        let ids = value
            .get("intent_ids")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing cursor intent_ids".into()))?;
        Ok(CoreAcceptedDecisionCursor {
            decision_key: value.str_field("decision_key")?.to_string(),
            strategy: StrategyId::new(value.str_field("strategy")?)?,
            logical_run: LogicalRunId::new(value.str_field("logical_run")?)?,
            accepted_decision_prefix: value.int_field("accepted_decision_prefix")? as u64,
            economic_revision: value.int_field("economic_revision")? as u64,
            predecessor_revision: value.int_field("predecessor_revision")? as u64,
            disposition: Disposition::from_json(
                value
                    .get("disposition")
                    .ok_or_else(|| EconError::InvalidJson("missing cursor disposition".into()))?,
            )?,
            intent_ids: ids
                .iter()
                .map(|id| {
                    Ok(LogicalOrderId(Digest::parse_hex(id.as_str().ok_or_else(
                        || EconError::InvalidJson("intent id is not a string".into()),
                    )?)?))
                })
                .collect::<Result<Vec<_>>>()?,
        })
    }
}

/// Stable logical origin of a decision proposal.
///
/// Two proposals share an origin when they are the same real trigger occurrence evaluated
/// for the same strategy instance and deterministic decision slot. Artifact version and
/// predecessor revision are deliberately *outside* the origin: a reconnected/restarted
/// Worker that invents a new predecessor must not turn one consumed trigger into a new
/// order. Different real occurrences have different canonical occurrence keys and stay
/// distinct even with identical price/quantity.
pub fn decision_origin_digest(proposal: &DecisionProposal) -> Digest {
    let trigger = &proposal.trigger_key;
    Digest::of_json(
        &Json::object()
            .set("schema", Json::str("myrmeon-decision-origin/1"))
            .set("mode", Json::str(trigger.mode.as_str()))
            .set("logical_run", Json::str(trigger.logical_run.as_str()))
            .set("scope", Json::str(trigger.scope.as_str()))
            .set("schedule_digest", Json::str(trigger.schedule_digest.hex()))
            .set("channel", Json::str(trigger.channel.as_str()))
            .set(
                "canonical_occurrence_key",
                Json::str(trigger.canonical_occurrence_key.clone()),
            )
            .set(
                "strategy_instance",
                Json::str(proposal.strategy_instance.as_str()),
            )
            .set(
                "decision_slot",
                Json::int(proposal.decision_key.decision_slot.0 as i64),
            ),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreMetrics {
    pub seq: u64,
    pub financial_revision: u64,
    pub produced_prefix: u64,
    pub decisions: usize,
    pub open_orders: usize,
    pub fills: usize,
    pub stopped: bool,
    /// Accepted decisions installed by this core (new financial responsibility).
    pub accepted_decisions: u64,
    /// Business rejections recorded as decision dispositions.
    pub rejected_decisions: u64,
    /// Repeated accepted/rejected decisions answered from the durable registry.
    pub duplicate_decisions: u64,
    /// Same-key different-payload / same-origin different-key conflicts observed.
    pub conflict_decisions: u64,
    /// Consumed-trigger origins currently guarded by this core.
    pub decision_origins: usize,
    /// Resident decisions whose stable trigger origin is not provable from resident
    /// material. Non-zero means identity coverage is incomplete (`unknown`, not
    /// "never executed"); restart/eviction paths must fail closed on it.
    pub unproven_decision_origins: usize,
}

/// Outcome of rebuilding the consumed-trigger origin index from resident decision
/// records (restart reconstruction entry, R9 contract §06a).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DecisionOriginReconstruction {
    /// Origins proven by a verified `original_proposal` payload during this rebuild.
    pub rebuilt: usize,
    /// Resident decisions whose origin is not provable from resident material.
    pub unproven: usize,
}

impl DecisionOriginReconstruction {
    /// True only when every resident decision has a proven stable trigger origin.
    pub fn is_complete(&self) -> bool {
        self.unproven == 0
    }
}

/// Evidence produced by the identity-only rebuild from raw authoritative Journal events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IdentityRebuildSummary {
    /// Raw durable events validated and considered.
    pub events_considered: usize,
    /// Legacy decisions whose verified `original_proposal` identity was restored.
    pub decision_proposals_rebuilt: usize,
    /// Legacy transport identities whose full canonical payload digest was restored.
    pub transport_digests_rebuilt: usize,
    /// Identity rows the resident state does not know (counted, never fabricated).
    pub identities_absent_from_state: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileReport {
    pub can_send: bool,
    pub installed_fills: Vec<String>,
    pub unresolved_fills: Vec<String>,
    pub unknown_open_orders: Vec<String>,
    pub unattributable_trades: Vec<String>,
}

/// Observed state used by reconciliation; never used to fabricate orders.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ObservedVenueState {
    pub trades: Vec<VenueTrade>,
    pub open_client_order_ids: Vec<String>,
}

// ---------------------------------------------------------------------------------------
// I04: accepted-but-not-submitted trusted disposition
// ---------------------------------------------------------------------------------------

/// Additive schema of the replayable "delivery outcome unknown, obligation held" record.
pub const UNKNOWN_OBLIGATION_SCHEMA: &str = "myrmeon-unknown-obligation/1";

/// Writer-id namespace suffix used by Core-installed locally-not-sent dispositions.
///
/// The synthetic writer id is derived from the logical order id, so its sequence can never
/// collide with or regress the real actual-writer sequence of the gateway that refused the
/// order. This keeps the durable event stream replayable by the unchanged replay path.
pub const LOCAL_NOT_SENT_WRITER_SUFFIX: &str = "#core-local";

/// Deterministic synthetic writer identity of a locally-not-sent disposition.
pub fn local_not_sent_writer_id(order_id: &LogicalOrderId) -> String {
    format!("{}{}", order_id.hex(), LOCAL_NOT_SENT_WRITER_SUFFIX)
}

/// Why the trusted Core may install a local `PROVEN_NOT_SENT` disposition for an accepted
/// order the actual writer never accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalNotSentReason {
    /// The bounded Gateway FIFO refused the order (`try_send` full): nothing was enqueued,
    /// so no actual writer could ever claim or write it.
    WriterQueueFull,
    /// The Gateway writer channel/thread is closed (shutdown or death): nothing was
    /// enqueued on this attempt.
    WriterChannelClosed,
    /// The Service sealed the logical order before handoff; a later attempt is refused by
    /// identity without producing wire bytes.
    SealedBeforeHandoff,
}

impl LocalNotSentReason {
    fn evidence_code(evidence: &Json) -> Option<&str> {
        let code = evidence.str_field("reason").ok()?;
        (!code.is_empty() && code.len() <= 96
            && code.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            && matches!(evidence, Json::Object(fields) if fields.len() == 2)).then_some(code)
    }

    /// The strategy archive has no personal request binding. Accept only
    /// the exact two-field order seal, never arbitrary diagnostic data.
    pub fn strategy_seal_code<'a>(id: &LogicalOrderId, evidence: &'a Json) -> Option<&'a str> {
        if evidence.str_field("order").ok()? != id.hex() { return None; }
        Self::evidence_code(evidence)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LocalNotSentReason::WriterQueueFull => "WRITER_QUEUE_FULL",
            LocalNotSentReason::WriterChannelClosed => "WRITER_CHANNEL_CLOSED",
            LocalNotSentReason::SealedBeforeHandoff => "SEALED_BEFORE_HANDOFF",
        }
    }

    /// Stable digest carried by the locally-not-sent transport fact (evidence contract).
    pub fn wire_digest(self) -> Digest {
        Digest::of(match self {
            LocalNotSentReason::WriterQueueFull => b"submit-queue-full".as_slice(),
            LocalNotSentReason::WriterChannelClosed => b"writer-channel-closed".as_slice(),
            LocalNotSentReason::SealedBeforeHandoff => b"sealed-before-handoff".as_slice(),
        })
    }
}

// Diagnostic metadata is rebuilt from the verified Journal only. It is
// deliberately absent from the economic snapshot and archive proof.
#[derive(Debug, Clone, PartialEq, Eq)]
struct UnsentDiagnostic {
    wire: Digest,
    local: bool,
    causal_ref: Option<Digest>,
    sequence: u64,
    detail: Option<String>,
}

/// Durable outcome of installing a locally-not-sent disposition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalNotSentReceipt {
    pub order_id: LogicalOrderId,
    pub reason: LocalNotSentReason,
    pub writer_id: String,
    pub writer_sequence: u64,
    /// Reservation released back to the strategy free bucket by this call.
    pub released: Cash,
    /// Economic sequence of the durable `RESERVATION_RELEASED` event.
    pub event_sequence: u64,
    /// A repeat call for an already-proven-not-sent order is an idempotent no-op.
    pub already_installed: bool,
}

impl LocalNotSentReceipt {
    /// Stable digest of the locally-not-sent transport fact.
    pub fn wire_digest(&self) -> Digest {
        self.reason.wire_digest()
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-local-not-sent/1"))
            .set("order_id", Json::str(self.order_id.hex()))
            .set("reason", Json::str(self.reason.as_str()))
            .set("writer_id", Json::str(self.writer_id.clone()))
            .set("writer_sequence", Json::int(self.writer_sequence as i64))
            .set("wire_digest", Json::str(self.reason.wire_digest().hex()))
            .set("released", Json::str(self.released.to_canonical()))
            .set("event_sequence", Json::int(self.event_sequence as i64))
            .set("already_installed", Json::Bool(self.already_installed))
    }
}

/// Why an accepted order's delivery outcome cannot be verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmbiguousDeliveryReason {
    /// The writer outcome fact never reached the Service (e.g. crash after a claim).
    OutcomeFactMissing,
    /// The writer thread disappeared while the order may have been in flight.
    WriterVanishedInFlight,
    /// A transport fact for this order could not be installed.
    FactInstallRejected,
    /// The submit was accepted but no verifiable outcome exists yet.
    SubmitOutcomeUnverified,
}

impl AmbiguousDeliveryReason {
    pub fn as_str(self) -> &'static str {
        match self {
            AmbiguousDeliveryReason::OutcomeFactMissing => "OUTCOME_FACT_MISSING",
            AmbiguousDeliveryReason::WriterVanishedInFlight => "WRITER_VANISHED_IN_FLIGHT",
            AmbiguousDeliveryReason::FactInstallRejected => "FACT_INSTALL_REJECTED",
            AmbiguousDeliveryReason::SubmitOutcomeUnverified => "SUBMIT_OUTCOME_UNVERIFIED",
        }
    }
}

/// Trusted answer for an accepted-but-unverifiable handoff: the delivery outcome is
/// recorded as UNKNOWN and the full economic obligation is held.
///
/// The order stays non-terminal (`INSTALLED`): its reservation, behavior occupancy and
/// exposure remain installed, and no send/not-sent claim is fabricated. Resolution may
/// later install a verifiable fact exactly once (late fill/ACK/cancel, a real writer fact,
/// or a proven-not-sent disposition). No new order identity is ever created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownObligationHeld {
    pub order_id: LogicalOrderId,
    pub client_order_id: String,
    pub strategy: StrategyId,
    pub reason: AmbiguousDeliveryReason,
    pub state: OrderState,
    pub writer_started: bool,
    pub handed_off: bool,
    pub reservation_held: bool,
    /// Always `Cash::ZERO`: holding an obligation never releases funds.
    pub released: Cash,
    /// Economic sequence of the durable observation event.
    pub event_sequence: u64,
}

impl UnknownObligationHeld {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str(UNKNOWN_OBLIGATION_SCHEMA))
            .set("disposition", Json::str("UNKNOWN_HELD"))
            .set("order_id", Json::str(self.order_id.hex()))
            .set("client_order_id", Json::str(self.client_order_id.clone()))
            .set("strategy", Json::str(self.strategy.as_str()))
            .set("reason", Json::str(self.reason.as_str()))
            .set("state", Json::str(self.state.as_str()))
            .set("delivery_outcome", Json::str("UNKNOWN"))
            .set("writer_started", Json::Bool(self.writer_started))
            .set("handed_off", Json::Bool(self.handed_off))
            .set("reservation_held", Json::Bool(self.reservation_held))
            .set("released", Json::str(self.released.to_canonical()))
            .set("event_sequence", Json::int(self.event_sequence as i64))
    }
}

/// Accepted order without any actual-writer claim or fill: after a restart its delivery
/// outcome is ambiguous unless independent evidence is presented.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsubmittedOrderView {
    pub order_id: LogicalOrderId,
    pub client_order_id: String,
    pub strategy: StrategyId,
    pub state: OrderState,
    pub deadline_mono_ns: i64,
    pub reserved_cash: Cash,
    pub reserved_qty: Cash,
}

impl UnsubmittedOrderView {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("order_id", Json::str(self.order_id.hex()))
            .set("client_order_id", Json::str(self.client_order_id.clone()))
            .set("strategy", Json::str(self.strategy.as_str()))
            .set("state", Json::str(self.state.as_str()))
            .set("deadline_mono_ns", Json::int(self.deadline_mono_ns))
            .set("reserved_cash", Json::str(self.reserved_cash.to_canonical()))
            .set("reserved_qty", Json::str(self.reserved_qty.to_canonical()))
    }
}

// Derived hot-path index only. The BTreeMap remains the sole authoritative order
// history and serialization source. No mutable deref to it is exposed.
mod order_scan_index {
    use super::{Cash, InstrumentId, LogicalOrderId, OrderEntry, OrderState, Side, StrategyId};
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};
    use std::ops::{Deref, DerefMut};

    pub(super) type ProjectionKey = (StrategyId, InstrumentId, bool);

    // Derived only. A new lineage on clone, removal or restore forces a cold read.
    #[derive(Debug, Default)]
    pub(super) struct Changes {
        pub(super) origin: std::sync::Arc<()>,
        pub(super) revision: u64,
        latest: BTreeMap<LogicalOrderId, u64>,
        pub(super) edits: BTreeMap<u64, LogicalOrderId>,
        pub(super) instruments: BTreeMap<InstrumentId, usize>,
        pub(super) removed: Option<LogicalOrderId>,
        pub(super) desk_cancel_attempts: usize,
        pub(super) desk_cancel_settled: usize,
        pub(super) ambiguous_open_cancels: usize,
        // Restored open targets without their immutable admission. A temporary
        // remove/reinsert during report application must preserve this veto.
        pub(super) unproven_cancel_origins: BTreeSet<LogicalOrderId>,
        // An unclosed writer may have sent a DELETE after the durable prefix.
        // Retain this separate veto across report replacement and later epochs.
        pub(super) uncertain_cancel_tails: BTreeSet<LogicalOrderId>,
        pub(super) managed_approvals: BTreeMap<LogicalOrderId, u64>,
        pub(super) fees: BTreeMap<super::AssetId, usize>,
    }
    impl Clone for Changes {
        fn clone(&self) -> Self {
            Self {
                instruments: self.instruments.clone(), fees: self.fees.clone(),
                desk_cancel_attempts: self.desk_cancel_attempts,
                desk_cancel_settled: self.desk_cancel_settled,
                ambiguous_open_cancels: self.ambiguous_open_cancels,
                unproven_cancel_origins: self.unproven_cancel_origins.clone(),
                uncertain_cancel_tails: self.uncertain_cancel_tails.clone(),
                managed_approvals: self.managed_approvals.clone(),
                ..Self::default()
            }
        }
    }
    impl Changes {
        fn detach(&mut self, entry: &OrderEntry) {
            fn dec<T: Ord>(counts: &mut BTreeMap<T,usize>, k: &T) {
                let n = counts.get_mut(k).expect("indexed resource");
                *n -= 1;
                if *n == 0 { counts.remove(k); }
            }
            if entry.cancel_attempt.is_some() && entry.strategy.as_str() == crate::capital::DESK {
                self.desk_cancel_attempts -= 1;
                self.desk_cancel_settled -= usize::from(super::risk_records::settled_desk_cancel(entry));
            }
            self.ambiguous_open_cancels -= usize::from(entry.ambiguous_open_cancel());
            dec(&mut self.instruments, &entry.instrument);
            for f in &entry.fills { dec(&mut self.fees, &f.fee_asset); }
        }
        fn record(&mut self, id: LogicalOrderId, entry: &OrderEntry) {
            if self.removed == Some(id) { self.removed = None; }
            if !entry.is_open() {
                self.unproven_cancel_origins.remove(&id);
                self.uncertain_cancel_tails.remove(&id);
                self.managed_approvals.remove(&id);
            }
            if entry.cancel_attempt.is_some() && entry.strategy.as_str() == crate::capital::DESK {
                self.desk_cancel_attempts += 1;
                self.desk_cancel_settled += usize::from(super::risk_records::settled_desk_cancel(entry));
            }
            self.ambiguous_open_cancels += usize::from(entry.ambiguous_open_cancel());
            *self.instruments.entry(entry.instrument.clone()).or_default() += 1;
            for f in &entry.fills { *self.fees.entry(f.fee_asset.clone()).or_default() += 1; }
            self.revision = self.revision.checked_add(1).expect("order revision exhausted");
            if let Some(old) = self.latest.insert(id, self.revision) { self.edits.remove(&old); }
            self.edits.insert(self.revision, id);
        }
    }
    #[derive(Debug, Clone, Default)]
    pub(super) struct OrderTable {
        pub(super) changes: Changes,
        all: BTreeMap<LogicalOrderId, OrderEntry>,
        scan: BTreeSet<LogicalOrderId>,
        // Completed terminals with a remaining hold belong to recovery only.
        residual_holds: BTreeSet<LogicalOrderId>,
        discrepancies: BTreeSet<LogicalOrderId>,
        estimates: BTreeSet<LogicalOrderId>,
        unknown_count: usize,
        buy_fees: BuyFees,
        pub(super) exposure: Option<Box<super::position_limit::Outstanding>>,
        // Cache only order deltas, never settled balances or pending-fill decisions.
        projection: RefCell<BTreeMap<ProjectionKey, Option<(Cash,Option<Cash>)>>>,
    }

    fn needs_scan(entry: &OrderEntry) -> bool {
        // A terminal, fully accounted order contributes exactly zero to the old
        // projection fold and normal risk quantity fold. Pending external fills are
        // handled separately by callers, including on terminal orders.
        entry.is_open() || !entry.terminal_fills_complete()
    }

    fn sync_member(scan: &mut BTreeSet<LogicalOrderId>, residual: &mut BTreeSet<LogicalOrderId>,
        id: LogicalOrderId, entry: &OrderEntry) {
        let active = needs_scan(entry);
        if active { scan.insert(id); } else { scan.remove(&id); }
        if !active && (!entry.reserved_cash.is_zero() || !entry.reserved_qty.is_zero()
            || !entry.reserved_fee.is_zero()) {
            residual.insert(id);
        } else {
            residual.remove(&id);
        }
    }

    // Derived nonnegative quote-fee sums. For unusual signed values or an
    // overflowing aggregate, use the original checked, ordered fold. The index
    // must never manufacture a different arithmetic or authorization result.
    #[derive(Debug, Clone, Default)]
    struct BuyFees {
        totals: BTreeMap<StrategyId, Cash>,
        fallback: BTreeSet<StrategyId>,
    }
    impl BuyFees {
        fn adjust(&mut self, entry: &OrderEntry, add: bool) {
            if entry.side != Side::Buy || entry.fees.is_zero() || self.fallback.contains(&entry.strategy) { return; }
            let current = self.totals.get(&entry.strategy).copied().unwrap_or(Cash::ZERO);
            let next = if entry.fees.is_negative() { None } else if add {
                current.checked_add(entry.fees).ok()
            } else { current.checked_sub(entry.fees).ok() };
            match next {
                Some(value) if !value.is_negative() => {
                    if value.is_zero() { self.totals.remove(&entry.strategy); }
                    else { self.totals.insert(entry.strategy.clone(), value); }
                }
                _ => { self.totals.remove(&entry.strategy); self.fallback.insert(entry.strategy.clone()); }
            }
        }
    }

    fn sync_extra(discrepancies: &mut BTreeSet<LogicalOrderId>, estimates: &mut BTreeSet<LogicalOrderId>, id: LogicalOrderId, entry: &OrderEntry) {
        if entry.close_position_discrepancy { discrepancies.insert(id); } else { discrepancies.remove(&id); }
        // A signed zero-fill cancellation cannot contribute notional or a
        // position epoch. Keep every partial, shortfall, uncertain terminal,
        // and filled estimate, even after the OMS order has closed.
        let empty_cancel = entry.state == OrderState::Canceled
            && entry.terminal_cumulative_qty == Some(Cash::ZERO) && entry.filled_qty.is_zero()
            && entry.estimated_position_epoch.is_none() && entry.estimated_fill_notional.is_zero()
            && entry.estimated_reserve_shortfall.is_zero()
            && entry.reserved_cash.is_zero() && entry.reserved_qty.is_zero() && entry.reserved_fee.is_zero();
        if entry.perp_estimate.is_some() && !empty_cancel { estimates.insert(id); } else { estimates.remove(&id); }
    }

    impl Deref for OrderTable {
        type Target = BTreeMap<LogicalOrderId, OrderEntry>;
        fn deref(&self) -> &Self::Target { &self.all }
    }

    impl OrderTable {
        pub(super) fn insert(&mut self, id: LogicalOrderId, entry: OrderEntry) -> Option<OrderEntry> {
            self.projection.get_mut().clear();
            self.changes.record(id, &entry);
            sync_member(&mut self.scan, &mut self.residual_holds, id, &entry);
            sync_extra(&mut self.discrepancies, &mut self.estimates, id, &entry);
            if let Some(old) = self.all.get(&id) {
                self.changes.detach(old);
                self.buy_fees.adjust(old, false);
            if let Some(v)=self.exposure.as_mut(){v.adjust(old, false);}
                self.unknown_count -= usize::from(old.state == OrderState::Unknown);
            }
            self.buy_fees.adjust(&entry, true);
            if let Some(v)=self.exposure.as_mut(){v.adjust(&entry, true);}
            self.unknown_count += usize::from(entry.state == OrderState::Unknown);
            self.all.insert(id, entry)
        }
        pub(super) fn remove(&mut self, id: &LogicalOrderId) -> Option<OrderEntry> {
            let value = self.all.remove(id)?;
            // Report application takes and reinserts a row. Do not rebuild
            // history for this transient removal. A lasting deletion invalidates
            // the cursor at the next read (or before a second removal).
            self.changes.detach(&value);
            if let Some(v) = self.changes.latest.remove(id) { self.changes.edits.remove(&v); }
            if self.changes.removed.replace(*id).is_some() {
                self.changes.origin = Default::default();
            }
            // The projection folds only scan members. Removing a settled archive
            // must not invalidate unrelated strategies' cached order deltas.
            if self.scan.remove(id) { self.projection.get_mut().clear(); }
            self.residual_holds.remove(id);
            self.discrepancies.remove(id);
            self.estimates.remove(id);
            self.unknown_count -= usize::from(value.state == OrderState::Unknown);
            self.buy_fees.adjust(&value, false);
            if let Some(v)=self.exposure.as_mut(){v.adjust(&value, false);}
            Some(value)
        }
        pub(super) fn clear(&mut self) {
            self.all.clear();
            self.changes = Changes::default();
            self.scan.clear();
            self.residual_holds.clear();
            self.discrepancies.clear();
            self.estimates.clear();
            self.unknown_count = 0;
            self.buy_fees = BuyFees::default();
            if let Some(v)=self.exposure.as_mut(){v.clear_orders();}
            self.projection.get_mut().clear();
        }
        pub(super) fn get_mut(&mut self, id: &LogicalOrderId) -> Option<OrderEdit<'_>> {
            let entry = self.all.get_mut(id)?;
            self.projection.get_mut().clear();
            self.changes.detach(entry);
            self.buy_fees.adjust(entry, false);
            if let Some(v)=self.exposure.as_mut(){v.adjust(entry, false);}
            self.unknown_count -= usize::from(entry.state == OrderState::Unknown);
            Some(OrderEdit { changes: &mut self.changes, id: *id, entry, exposure:&mut self.exposure, scan: &mut self.scan,
                residual_holds: &mut self.residual_holds,
                discrepancies: &mut self.discrepancies, estimates: &mut self.estimates,
                unknown_count: &mut self.unknown_count, buy_fees: &mut self.buy_fees })
        }
        pub(super) fn obligations(&self) -> impl Iterator<Item = &OrderEntry> {
            self.scan.iter().map(move |id| &self.all[id])
        }
        pub(super) fn recovery_orders(&self, pending: BTreeSet<LogicalOrderId>)
            -> impl Iterator<Item = &OrderEntry> {
            // Merge in logical order. A pending fill can reference either set
            // or a settled terminal. Allocate only the distinct pending IDs.
            let mut indexed = self.scan.union(&self.residual_holds).copied().peekable();
            let mut pending = pending.into_iter().peekable();
            std::iter::from_fn(move || match (indexed.peek(), pending.peek()) {
                (None, _) => pending.next(),
                (Some(a), Some(b)) if b < a => pending.next(),
                (Some(a), Some(b)) if a == b => {
                    pending.next();
                    indexed.next()
                }
                _ => indexed.next(),
            }).filter_map(move |id| self.all.get(&id))
        }
        pub(super) fn discrepancy_orders(&self) -> impl Iterator<Item = &OrderEntry> {
            self.discrepancies.iter().map(move |id| &self.all[id])
        }
        pub(super) fn has_unknown(&self) -> bool {
            self.unknown_count != 0
        }
        pub(super) fn estimated_orders(&self) -> impl Iterator<Item = &OrderEntry> {
            self.estimates.iter().map(move |id| &self.all[id])
        }
        #[cfg(test)]
        pub(super) fn deduct_buy_fees(&self, owner: &StrategyId, gain: Cash) -> super::Result<Cash> {
            if self.buy_fees.fallback.contains(owner) {
                return self.all.values().filter(|order| &order.strategy == owner && order.side == Side::Buy)
                    .try_fold(gain, |total, order| total.checked_sub(order.fees));
            }
            gain.checked_sub(self.buy_fees.totals.get(owner).copied().unwrap_or(Cash::ZERO))
        }
        pub(super) fn indexed_buy_fees(&self, owner: &StrategyId) -> Option<Cash> {
            (!self.buy_fees.fallback.contains(owner)).then(|| self.buy_fees.totals.get(owner).copied().unwrap_or_default())
        }
        pub(super) fn risk_orders<'a>(&'a self, pending: &'a BTreeSet<LogicalOrderId>)
            -> impl Iterator<Item = &'a OrderEntry> + 'a {
            // Preserve the old logical-id fold order, even with pending terminal
            // budget/native orders. Ignore pending IDs with no installed order, just
            // as the original full table scan did.
            self.scan.union(pending).filter_map(move |id| self.all.get(id))
        }
        pub(super) fn cached_projection(&self, key: &ProjectionKey) -> Option<Option<(Cash,Option<Cash>)>> {
            self.projection.borrow().get(key).copied()
        }
        pub(super) fn cache_projection(&self, key: ProjectionKey, value: Option<(Cash,Option<Cash>)>) {
            self.projection.borrow_mut().insert(key, value);
        }
    }

    // The only mutable-reference entry point updates membership even on early
    // return/error. No state is serialized or independently authoritative.
    pub(super) struct OrderEdit<'a> {
        changes: &'a mut Changes,
        id: LogicalOrderId,
        exposure: &'a mut Option<Box<super::position_limit::Outstanding>>,
        entry: &'a mut OrderEntry,
        scan: &'a mut BTreeSet<LogicalOrderId>,
        residual_holds: &'a mut BTreeSet<LogicalOrderId>,
        discrepancies: &'a mut BTreeSet<LogicalOrderId>,
        estimates: &'a mut BTreeSet<LogicalOrderId>,
        unknown_count: &'a mut usize,
        buy_fees: &'a mut BuyFees,
    }
    impl Deref for OrderEdit<'_> {
        type Target = OrderEntry;
        fn deref(&self) -> &OrderEntry { &*self.entry }
    }
    impl DerefMut for OrderEdit<'_> {
        fn deref_mut(&mut self) -> &mut OrderEntry { &mut *self.entry }
    }
    impl Drop for OrderEdit<'_> {
        fn drop(&mut self) {
            self.changes.record(self.id, self.entry);
            sync_member(self.scan, self.residual_holds, self.id, self.entry);
            sync_extra(&mut *self.discrepancies, &mut *self.estimates, self.id, &*self.entry);
            *self.unknown_count += usize::from(self.entry.state == OrderState::Unknown);
            self.buy_fees.adjust(&*self.entry, true);
            if let Some(v)=self.exposure.as_mut(){v.adjust(self.entry, true);}
        }
    }
}

use order_scan_index::OrderTable;

#[derive(Debug, Clone)]
pub struct EconomicCore {
    profile: LegacyProfile,
    record_shared_opportunities: bool,
    interval_registry: Option<Box<interval_registry::Registry>>,
    // Immutable outcome bindings from authenticated, durable ticket commands.
    personal_markets: std::collections::BTreeMap<InstrumentId, Json>,
    additional_spot_bases: std::collections::BTreeMap<InstrumentId, AssetId>,
    perp_owners: std::collections::BTreeMap<InstrumentId, StrategyId>,
    config: EconomicCoreConfig,
    ledger: DomainLedger,
    // Direct administrative edits may bypass FIFO change tracking. After
    // exposing a mutable ledger use the authoritative ordered fold until restore.
    untracked_lot_edits: bool,
    capital: CapitalState,
    /// Independent margin/position domain. Empty for spot-only cores.
    perp: PerpLedger,
    perp_params: PerpMarginParams,
    perp_hedge_mode: bool,
    perp_execution_policies: Vec<crate::perp_execution::PerpExecutionPolicy>,
    paper_margin_policy_recorded: bool,
    orders: OrderTable,
    risk_records: Option<Box<risk_records::Records>>,
    evidence_sequence:u64,
    /// Latest economic event sequence touching each resource asset.  Derived
    /// incrementally from emitted/replayed events only; never serialized, so
    /// existing state digests are unchanged.  A restored core floors every
    /// asset at `seq`, and replay advances the touched assets from there.
    asset_versions: std::collections::BTreeMap<AssetId, u64>,
    asset_version_floor: u64,
    // Same event stream, excluding new local holds. A later installation
    // must never conceal a fill, write, release or other intervening change.
    asset_non_reservation: std::collections::BTreeMap<AssetId, u64>,
    /// Active orders only. Live report/transport emitters may temporarily
    /// detach an order. Never derive event fees from the resident fill history.
    order_instruments: std::collections::BTreeMap<LogicalOrderId, InstrumentId>,
    #[cfg(test)]
    asset_version_trace: Option<Vec<(u64, u64, std::collections::BTreeMap<AssetId, u64>)>>,
    position_inventory: Option<Box<position_limit::Inventory>>,
    pending_installs: std::collections::BTreeSet<LogicalOrderId>,
    pending_instruments: std::collections::BTreeMap<InstrumentId,usize>,
    archived: order_archive::ArchivedOrders,
    client_index: std::collections::BTreeMap<String, LogicalOrderId>,
    venue_index: std::collections::BTreeMap<String, LogicalOrderId>,
    decisions: std::collections::BTreeMap<Arc<str>, DecisionRecord>,
    /// Consumed-trigger index: stable decision origin -> first recorded decision key.
    /// Additive, in-memory identity state (persisted only by the identity sidecar API).
    // Share the immutable key with the decision table for the full retained lifetime.
    decision_origins: std::collections::BTreeMap<Digest, Arc<str>>,
    /// Resident decisions whose stable trigger origin cannot be derived from a verified
    /// `original_proposal` payload and is not covered by a restored identity sidecar.
    /// Non-zero identity coverage is **incomplete**: an origin that is absent from
    /// `decision_origins` is *unknown*, never proof that the trigger was never executed.
    unproven_decision_origins: usize,
    accepted_decisions: u64,
    rejected_decisions: u64,
    duplicate_decisions: u64,
    conflict_decisions: u64,
    // None represents a legacy identity-only snapshot, not evidence that an incoming
    // fact is identical. New live/replayed facts always have a full canonical digest.
    transport_seen: std::collections::BTreeMap<(String, u64), Option<Digest>>,
    // Derived only from full native Spot no-send facts. A key alone never
    // links a writer refusal to an approved order.
    independent_unsent: std::collections::BTreeMap<LogicalOrderId, TransportFact>,
    // Display only. Full Journal replay rebuilds this index. A bare checkpoint
    // or conflicting reasons cannot establish the cause of a placement failure.
    unsent_diagnostics: std::collections::BTreeMap<LogicalOrderId, Option<UnsentDiagnostic>>,
    cancel_refusals: cancel_refusal::Evidence,
    writer_sequences: std::collections::BTreeMap<String, u64>,
    installed_reports: std::collections::BTreeSet<Digest>,
    fill_index: std::collections::BTreeMap<Digest, LogicalOrderId>,
    paper_fees: paper_quote_fee::Book,
    posted_spot: spot_pending::PostedSpot,
    posted_claims: claim_fifo::PostedClaims,
    claim_disposals: prediction_redemption::ClaimDisposals,
    personal_book: Option<StrategyId>,
    personal_activity: personal_request::ActivityIndex,
    personal_requests: std::collections::BTreeMap<String, personal_request::Record>,
    account_observations: AccountObservations,
    // Native redemption fees need the source fact, since no OMS fill carries them.
    applied_redemptions: std::collections::BTreeMap<Digest, (Digest, Option<Box<Json>>)>,
    pending_redemptions: std::collections::BTreeMap<Digest, Json>,
    // Only attributed venue fills that could not yet be projected.
    pending_fills: std::collections::BTreeMap<Digest, (LogicalOrderId, VenueReport, PendingStamp)>,
    behavior: BehaviorCoordinator,
    timeline: TimelineId,
    seq: u64,
    financial_revision: u64,
    stream_epoch: u64,
    outbox: Vec<DomainEvent>,
    auth_generation: u64,
    next_client_ordinal: u64,
    client_ranges: Option<Box<client_range::History>>,
    // Process-local only. Recovery must establish a new writer's own range.
    paper_client_ids_fenced: bool,
    #[cfg(any(test, feature = "client-range-fixtures"))]
    client_registration_started: bool,
    stopped: bool,
    stop_reason: Option<String>,
    paper_maintenance_breach: Option<Json>,
    stop_effective_event: Option<u64>,
    stop_commands: shutdown::StopCommands,
    shutdown_boundary: Option<(u64, u64)>,
    /// Id of the most recently applied event (durable idempotent re-delivery gate).
    last_event_id: Option<Digest>,
    // Journal head, exact handoff digest and trigger price. Never restored.
    independent_spot_binding: Option<independent_spot::Handoff>,
    /// In-session replay ledger: (stream_epoch, sequence) -> applied event id.
    replay_seen: std::collections::BTreeMap<(u64, u64), Digest>,
}

struct PendingOrder {
    entry: OrderEntry,
    reserve_cash: Cash,
    reserve_qty: Cash,
    intent: BehaviorIntent,
}

fn qty_string(amount: Cash) -> Result<String> {
    Ok(cash_to_qty(amount)?.to_canonical())
}

/// Exact result of one settled fill in either economic algorithm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppliedFillSettlement {
    Spot(FillSettlement),
    Perp(PerpSettlement),
}

/// Service disposition. Pending evidence keeps the kernel's settlement fence
/// and reservations intact. It is never a completed fill.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReportOutcome {
    Applied,
    AwaitingSpotQuote,
}

impl EconomicCore {
    /// Waiting for this payment or an earlier one is nonfatal only after
    /// the exact observation has entered the owner's pending records.
    pub fn report_outcome(&self, report: &VenueReport, result: Result<()>) -> Result<ReportOutcome> {
        match result {
            Ok(()) => Ok(ReportOutcome::Applied),
            Err(EconError::NotFound { what: spot_pending::WAITING })
                if self.live_spot_payments() && Self::fill_key(report).is_ok_and(|key| {
                    !self.account_observations.disputed_fill(key)
                        && self.pending_fills.get(&key).is_some_and(|(_, stored, _)| {
                            stored.same_fill_economics(report) && stored.gross_quote.is_some()
                                && (report.gross_quote.is_none() || stored.gross_quote == report.gross_quote)
                        })
                }) => Ok(ReportOutcome::AwaitingSpotQuote),
            Err(EconError::NotFound { what: "finalized native consideration" })
                if self.config.descriptor.mode == Mode::Live
                    && report.provenance == spot_pending::FULL
                    && report.gross_quote.is_none()
                    && Self::fill_key(report).is_ok_and(|key| {
                        !self.account_observations.disputed_fill(key)
                            && self.pending_fills.get(&key).is_some_and(|(owner, stored, _)| {
                                self.order(owner).is_some_and(|order| order.product == Product::Spot)
                                    && stored.same_fill_economics(report)
                                    && stored.gross_quote.is_none()
                                    && stored.client_order_id == report.client_order_id
                            })
                    }) => Ok(ReportOutcome::AwaitingSpotQuote),
            Err(error) => Err(error),
        }
    }

    pub fn new(config: EconomicCoreConfig, timeline: TimelineId) -> Result<EconomicCore> {
        let profile = LegacyProfile::resolve(&config)?;
        if config.limits.max_account_position_notional.is_positive() && config.risk_contract_version != POSITION_RISK_VERSION {
            return Err(EconError::InvalidInput("account position limits require explicit myrmeon-risk/2 authorization".into()));
        }
        if config.limits.max_position_notional.is_negative()
            || config.limits.max_account_position_notional.is_negative()
            || config.capital.cap.is_negative()
            || config
                .capital
                .max_cumulative_notional
                .is_some_and(|q| q.is_negative())
        {
            return Err(EconError::InvalidInput(
                "negative capital authorization".into(),
            ));
        }
        profile.check_fees(&config)?;
        if config.descriptor.contract_revision != "2.1" {
            return Err(EconError::Unsupported("contract revision"));
        }
        config.limits.check_position(Cash::ZERO, Cash::ZERO)?;
        let next_client_ordinal = config.next_client_ordinal;
        if next_client_ordinal > i64::MAX as u64 {
            return Err(EconError::InvalidInput("client ordinal exceeds Journal integer range".into()));
        }
        let enabled = config.risk_contract_version==POSITION_RISK_VERSION &&
            (config.limits.max_account_position_notional.is_positive() || config.limits.max_position_notional.is_positive());
        let mut orders=OrderTable::default();
        if enabled {orders.exposure=Some(Default::default());orders.exposure.as_mut().unwrap().fee=config.fee_bps;}
        Ok(EconomicCore {
            profile,
            risk_records:None, evidence_sequence:0,
            asset_versions: Default::default(), asset_version_floor: 0,
            asset_non_reservation: Default::default(),
            order_instruments: Default::default(),
            #[cfg(test)]
            asset_version_trace: None,
            pending_installs:Default::default(),pending_instruments:Default::default(),
            position_inventory:(enabled && !profile.margined()).then(Default::default),
            interval_registry: None,
            personal_markets: Default::default(),
            additional_spot_bases: Default::default(),
            perp_owners: Default::default(),
            config,
            ledger: DomainLedger::new(),
            untracked_lot_edits: false,
            capital: CapitalState::default(),
            perp: PerpLedger::new(),
            perp_params: PerpMarginParams::default(),
            perp_hedge_mode: false,
            perp_execution_policies: Vec::new(),
            paper_margin_policy_recorded: false,
            orders,
            archived: Default::default(),
            client_index: Default::default(),
            venue_index: Default::default(),
            decisions: Default::default(),
            record_shared_opportunities: false,
            decision_origins: Default::default(),
            unproven_decision_origins: 0,
            accepted_decisions: 0,
            rejected_decisions: 0,
            duplicate_decisions: 0,
            conflict_decisions: 0,
            transport_seen: Default::default(),
            independent_unsent: Default::default(),
            unsent_diagnostics: Default::default(),
            cancel_refusals: Default::default(),
            writer_sequences: Default::default(),
            installed_reports: Default::default(),
            fill_index: Default::default(),
            paper_fees: Default::default(),
            posted_spot: Default::default(),
            posted_claims: Default::default(),
            claim_disposals: Default::default(),
            personal_book: None,
            personal_activity: Default::default(),
            personal_requests: Default::default(),
            account_observations: Default::default(),
            applied_redemptions: Default::default(),
            pending_redemptions: Default::default(),
            pending_fills: Default::default(),
            behavior: BehaviorCoordinator::new(),
            timeline,
            seq: 0,
            financial_revision: 0,
            stream_epoch: 1,
            outbox: Vec::new(),
            auth_generation: 1,
            next_client_ordinal,
            client_ranges: None,
            paper_client_ids_fenced: false,
            #[cfg(any(test, feature = "client-range-fixtures"))]
            client_registration_started: false,
            stopped: false,
            stop_reason: None,
            paper_maintenance_breach: None,
            stop_effective_event: None,
            stop_commands: Default::default(),
            shutdown_boundary: None,
            last_event_id: None,
            independent_spot_binding: None,
            replay_seen: Default::default(),
        })
    }

    /// True when this core owns a perpetual risk domain.
    /// Install another instrument settled in the domain's existing quote unit.
    /// This changes the trusted routing table only; no balances are created.
    pub fn install_spot_instrument(
        &mut self,
        instrument: InstrumentId,
        base: AssetId,
    ) -> Result<()> {
        let d = &self.config.descriptor;
        validate_instrument_assets(d.venue.as_str(), d.product, instrument.as_str(), base.as_str(), self.config.quote.as_str())?;
        if self.is_perp()
            || self.seq != 0
            || instrument == self.config.descriptor.instrument
            || matches!(&self.config.descriptor.spot_fees, SpotFeePolicy::Third {asset,..} if asset == &base)
            || self.additional_spot_bases.contains_key(&instrument)
        {
            return Err(EconError::InvalidInput(
                "invalid additional spot instrument".into(),
            ));
        }
        self.additional_spot_bases.insert(instrument, base);
        Ok(())
    }

    /// Immutable, one-way USD-M assignments. Never infer an owner from current exposure.
    pub fn bind_perp_books(&mut self, rows: Vec<(InstrumentId, AssetId, StrategyId)>) -> Result<()> {
        let d = &self.config.descriptor;
        let invalid = || EconError::Conflict { what: "ambiguous or late perpetual book binding" };
        if !self.is_perp() || self.perp_hedge_mode || self.seq != 0 || !self.perp_owners.is_empty()
            || !(1..=64).contains(&rows.len()) || !self.additional_spot_bases.is_empty()
            || self.ledger.strategies().next().is_some() {
            return Err(invalid());
        }
        let mut owners = std::collections::BTreeMap::new();
        let mut bases = std::collections::BTreeMap::new();
        for (i, b, s) in rows {
            validate_instrument_assets(d.venue.as_str(), d.product, i.as_str(), b.as_str(), self.config.quote.as_str())?;
            if (owners.values().any(|o| o == &s) && !(s.as_str()=="desk-tickets" && !self.personal_markets.is_empty())) || owners.insert(i.clone(), s).is_some() {
                return Err(invalid());
            }
            if i == d.instrument {
                if b != self.config.base { return Err(invalid()); }
            } else {
                if b == self.config.base || bases.values().any(|v| v == &b) { return Err(invalid()); }
                bases.insert(i, b);
            }
        }
        if !owners.contains_key(&d.instrument) { return Err(invalid()); }
        self.additional_spot_bases = bases;
        self.perp_owners = owners;
        Ok(())
    }

    pub fn perp_books(&self) -> &std::collections::BTreeMap<InstrumentId, StrategyId> {
        &self.perp_owners
    }

    pub fn personal_markets(&self) -> &std::collections::BTreeMap<InstrumentId, Json> {
        &self.personal_markets
    }

    /// Core bindings include journaled interval claims without a static Service route.
    pub fn additional_instrument_bases(&self) -> impl Iterator<Item = (&InstrumentId, &AssetId)> {
        self.additional_spot_bases.iter()
    }

    pub fn instrument_base(&self, instrument: &InstrumentId) -> Option<&AssetId> {
        if instrument == &self.config.descriptor.instrument {
            Some(&self.config.base)
        } else {
            self.additional_spot_bases.get(instrument)
        }
    }

    fn venue_order_key(&self, instrument: &InstrumentId, native: &str) -> String {
        if self.additional_spot_bases.is_empty() {
            return native.into();
        }
        Json::array(vec![Json::str(instrument.as_str()), Json::str(native)]).canonical_string()
    }

    fn index_report_order(&mut self, report: &VenueReport, order: LogicalOrderId) {
        if !report.venue_order_id.is_empty() {
            self.venue_index.insert(self.venue_order_key(&report.instrument, &report.venue_order_id), order);
        }
    }

    pub fn is_perp(&self) -> bool {
        self.profile.margined()
    }

    pub fn perp(&self) -> &PerpLedger {
        &self.perp
    }

    pub fn perp_mut(&mut self) -> &mut PerpLedger {
        &mut self.perp
    }

    pub fn perp_params(&self) -> PerpMarginParams {
        self.perp_params
    }

    pub fn set_perp_hedge_mode(&mut self) -> Result<()> {
        if !self.is_perp() || !self.config.descriptor.mode.uses_native_venue() || self.seq != 0 {
            return Err(EconError::Unsupported("hedge mode requires a native perpetual opening configuration"));
        }
        self.perp_hedge_mode = true;
        Ok(())
    }

    pub fn install_perp_execution_policies(&mut self, mut policies: Vec<crate::perp_execution::PerpExecutionPolicy>) -> Result<()> {
        if policies.is_empty() { return Ok(()); }
        if !self.is_perp() || self.seq != 0
            || policies.iter().any(|policy| policy.instrument != self.config.descriptor.instrument)
        {
            return Err(EconError::InvalidInput("USD-M execution policies require the exact opening account instrument".into()));
        }
        policies.sort_by(|a, b| a.strategy.cmp(&b.strategy));
        if policies.windows(2).any(|w| w[0].strategy == w[1].strategy) {
            return Err(EconError::InvalidInput("duplicate USD-M strategy execution policy".into()));
        }
        self.perp_execution_policies = policies;
        Ok(())
    }

    /// Install approved margin parameters before the first perpetual order.
    pub fn set_perp_margin_params(&mut self, params: PerpMarginParams) -> Result<()> {
        if !self.is_perp() {
            return Err(EconError::Unsupported("perp params for a spot domain"));
        }
        if (self.paper_margin_policy_recorded || self.paper_maintenance_breach.is_some()) && self.perp_params != params {
            return Err(EconError::Conflict { what: "Paper perpetual opening margin policy is immutable" });
        }
        if self
            .orders
            .values()
            .any(|order| order.product == Product::Perpetual && order.is_open())
            || self.perp.open_positions().next().is_some()
        {
            return Err(EconError::Conflict {
                what: "margin params changed with open perpetual risk",
            });
        }
        self.perp_params = params;
        Ok(())
    }

    pub fn timeline(&self) -> &TimelineId {
        &self.timeline
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn financial_revision(&self) -> u64 {
        self.financial_revision
    }

    pub fn last_event_id(&self) -> Option<Digest> {
        self.last_event_id
    }

    pub fn next_client_ordinal(&self) -> u64 {
        self.next_client_ordinal
    }

    pub fn config(&self) -> &EconomicCoreConfig {
        &self.config
    }

    pub fn ledger(&self) -> &DomainLedger {
        &self.ledger
    }

    /// Materialize the derived FIFO basis for strategy inputs. Reading existing
    /// lots changes no quantity, reservation, or indexed position exposure.
    pub fn restore_managed_lot_basis(&mut self, owner: &StrategyId) -> Result<()> {
        self.ledger.restore_managed_lot_basis(owner)
    }

    pub fn ledger_mut(&mut self) -> &mut DomainLedger {
        // Direct administrative mutation invalidates the derived view.
        self.untracked_lot_edits = true;
        if let Some(index)=self.position_inventory.as_mut(){index.invalid=true;}
        &mut self.ledger
    }

    pub fn behavior(&self) -> &BehaviorCoordinator {
        &self.behavior
    }

    pub fn behavior_mut(&mut self) -> &mut BehaviorCoordinator {
        &mut self.behavior
    }

    pub fn record_shared_opportunity_origins(&mut self, enabled:bool) {
        self.record_shared_opportunities=enabled;
    }

    pub fn install_rules(&mut self, rules: Vec<crate::coordination::BehaviorRule>) -> Result<()> {
        self.behavior.install_rules(rules)
    }

    /// Actual settled inventory and its signed projection if every remaining order
    /// obligation executes. This is a read-only strategy input, never a fill forecast.
    pub fn strategy_position(&self, strategy: &StrategyId, instrument: &InstrumentId) -> Option<(Cash, Option<Cash>)> {
        let base = self.instrument_base(instrument)?;
        let book = self.ledger.strategy(strategy)?;
        let settled = if self.is_perp() {
            if self.perp_hedge_mode {
                let long = self.perp.position_on(strategy,instrument,PositionSide::Long).map_or(Cash::ZERO, |p| p.qty);
                let short = self.perp.position_on(strategy,instrument,PositionSide::Short).map_or(Cash::ZERO, |p| p.qty);
                return Some((long.checked_add(short).ok()?, None));
            }
            self.perp.position(strategy, instrument).map_or(Cash::ZERO, |p| p.qty)
        } else {
            book.assets.total(base).ok()?
        };
        // The pending-fill gate is live on every read, not part of a cached
        // projection. Removing/adding such an observation need not bump an order
        // generation to keep the target-position result correct.
        if self.pending_fills.values().any(|(id,_,_)| self.order(id)
            .is_some_and(|o| &o.strategy==strategy && &o.instrument==instrument)) {
            return Some((settled, None));
        }
        let fee_in_base = !self.is_perp() && self.config.descriptor.spot_fees == SpotFeePolicy::Base
            && self.config.fee_bps.0 != 0;
        let key = (strategy.clone(), instrument.clone(), fee_in_base);
        let outstanding = match self.orders.cached_projection(&key) {
            Some(value) => value,
            None => {
                let value = self.project_with_gross(strategy, instrument, fee_in_base,
                    self.orders.obligations());
                self.orders.cache_projection(key, value);
                value
            }
        };
        Some((settled, outstanding.and_then(|(delta,_)| settled.checked_add(delta).ok())))
    }

    // Only read a projection that was already validated by strategy_position.
    // The order index invalidates the entire pair on each economic order change.
    pub fn cached_gross_units(&self,strategy:&StrategyId,instrument:&InstrumentId)->Option<Cash>{
        let fee=!self.is_perp() && self.config.descriptor.spot_fees==SpotFeePolicy::Base && self.config.fee_bps.0!=0;
        self.orders.cached_projection(&(strategy.clone(),instrument.clone(),fee))??.1
    }

    #[cfg(test)]
    fn fold_project_order_units<'a>(&self, strategy:&StrategyId,instrument:&InstrumentId,
        fee:bool,orders:impl Iterator<Item=&'a OrderEntry>)->Option<Cash>{
        // Independent signed-only oracle retained from the original fold.
        orders.filter(|o|&o.strategy==strategy && &o.instrument==instrument)
            .try_fold(Cash::ZERO, |total, o| {
                if (o.buy_budget.is_some() || o.native_order.is_some()) && o.is_open() {return None;}
                let quantity = o.outstanding_qty().ok()?;
                if fee && quantity.is_positive() {return None;}
                match o.side {
                    Side::Buy => total.checked_add(quantity).ok(),
                    Side::Sell => total.checked_sub(quantity).ok(),
                }
            })
    }

    fn project_with_gross<'a>(&self, strategy: &StrategyId, instrument: &InstrumentId,
        fee_in_base: bool, orders: impl Iterator<Item = &'a OrderEntry>) -> Option<(Cash,Option<Cash>)> {
        orders.filter(|o|&o.strategy==strategy && &o.instrument==instrument)
            .try_fold((Cash::ZERO,Some(Cash::ZERO)), |(total,gross), o| {
                if (o.buy_budget.is_some() || o.native_order.is_some()) && o.is_open() {return None;}
                let quantity = o.outstanding_qty().ok()?;
                // A future fee charged in inventory units is not yet a measured amount.
                if fee_in_base && quantity.is_positive() {
                    return None;
                }
                let net=match o.side {
                    Side::Buy => total.checked_add(quantity).ok(),
                    Side::Sell => total.checked_sub(quantity).ok(),
                }?;
                Some((net,gross.and_then(|g|g.checked_add(quantity).ok())))
            })
    }

    /// Recompute the two directional claims from settled inventory and every remaining
    /// obligation on this asset. Zero-fill cancels and fully closed positions release it.
    /// A late real fill can recreate a claim even if another owner has since entered.
    pub fn order_position_claims(&self,id:LogicalOrderId)->Option<[(BehaviorIntent,bool);2]> {
        let entry=self.order(&id)?;
        let asset=self.instrument_base(&entry.instrument)?;
        let scope=ScopeId::new(format!("{}-{}",entry.venue.as_str(),entry.instrument.as_str())).ok()?;
        let mut held=[false,false];
        if self.is_perp() {
            for (_,pos) in self.perp.open_positions().filter(|(owner,p)|*owner==&entry.strategy && self.instrument_base(&p.instrument)==Some(asset)) {
                held[usize::from(pos.qty.is_negative())]=true;
            }
        } else if let Some(book)=self.ledger.strategy(&entry.strategy) {
            // Allocated base can exist without an attributed cost lot. Include all
            // actual inventory, including reservations and unsettled delivery debt.
            match book.assets.total(asset) {
                Ok(net) => {
                    held[0] = net.is_positive();
                    held[1] = net.is_negative();
                }
                Err(_) => held = [true, true],
            }
        }
        for o in self.orders.obligations().filter(|o|o.strategy==entry.strategy && self.instrument_base(&o.instrument)==Some(asset)) {
            if !o.state.is_terminal() || !o.terminal_fills_complete() {
                held[usize::from(o.side==Side::Sell)]=true;
            }
        }
        for id in self.pending_fills.values().map(|(id, _, _)| id)
            .chain(self.account_observations.terminal_disputes.keys()) {
            if let Some(o) = self.order(id) {
                if o.strategy==entry.strategy && self.instrument_base(&o.instrument)==Some(asset) {
                    held[usize::from(o.side==Side::Sell)]=true;
                }
            }
        }
        Some([Side::Buy,Side::Sell].map(|side|(BehaviorIntent{strategy:entry.strategy.clone(),scope:scope.clone(),
            order:Some(id),asset:asset.clone(),side,opportunity:None},held[usize::from(side==Side::Sell)])))
    }
    fn orders_with_obligations(&self) -> impl Iterator<Item = &OrderEntry> {
        let pending: std::collections::BTreeSet<LogicalOrderId> = self.pending_fills
            .values().map(|(id, _, _)| *id)
            .chain(self.paper_fees.pending_orders())
            .chain(self.account_observations.terminal_disputes.keys().copied()).collect();
        // Keep logical-id ordering, without borrowing a temporary pending set.
        // The returned iterator owns only the small candidate ID vector.
        let ids: Vec<LogicalOrderId> = self.orders.risk_orders(&pending)
            .map(|order| order.id).collect();
        ids.into_iter().filter_map(move |id| self.orders.get(&id))
    }

    pub fn order_obligation_open(&self,entry:&OrderEntry)->bool {
        !entry.state.is_terminal() || !entry.terminal_fills_complete() || self.terminal_disputed(&entry.id)
            || self.paper_fees.pending_orders().any(|id| id == entry.id)
            || self.pending_fills.values().any(|(id,_,_)|*id==entry.id)
    }

    pub fn order_behavior_claim(&self,id:LogicalOrderId)->Option<(BehaviorIntent,bool)> {
        let order=self.order(&id)?;
        let intent=BehaviorIntent{strategy:order.strategy.clone(),
            scope:ScopeId::new(format!("{}-{}",order.venue.as_str(),order.instrument.as_str())).ok()?,
            order:Some(id),asset:self.instrument_base(&order.instrument)?.clone(),side:order.side,opportunity:order.opportunity_occurrence.clone()};
        Some((intent,self.order_obligation_open(order)))
    }

    fn update_local_position_claims(&mut self,id:LogicalOrderId) {
        if self.behavior.is_empty() {return;}
        if let Some((intent,held))=self.order_behavior_claim(id) {self.behavior.observe_order(&intent,held);}
        if let Some(claims)=self.order_position_claims(id) {
            for (intent,held) in claims {self.behavior.observe_position(&intent,held);}
        }
    }

    pub fn order(&self, id: &LogicalOrderId) -> Option<&OrderEntry> {
        self.orders.get(id)
    }

    /// A verified placement refusal for display. Never used for release or retry.
    pub fn unsent_diagnostic(&self, id: &LogicalOrderId) -> Option<Digest> {
        self.unsent_cause(id).map(|(wire, _, _)| wire)
    }

    /// Verified wire label, Core-local writer flag and optional seal code.
    pub fn unsent_cause(&self, id: &LogicalOrderId) -> Option<(Digest, bool, Option<&str>)> {
        let order = self.order(id)?;
        if order.state != OrderState::ProvenNotSent || order.writer_started || order.handed_off
            || order.attempt_id.is_some() || order.venue_order_id.is_some() || !order.fills.is_empty()
        {
            return None;
        }
        let reason = self.unsent_diagnostics.get(id)?.as_ref()?;
        Some((reason.wire, reason.local, reason.detail.as_deref()))
    }

    /// Read an existing venue binding, including a settled order outside the
    /// current recovery batch. A lookup alone cannot bind another order.
    pub fn order_by_venue_id(&self, instrument: &InstrumentId, native: &str) -> Option<&OrderEntry> {
        let id = self.venue_index.get(&self.venue_order_key(instrument, native))?;
        self.orders.get(id).filter(|order| &order.instrument == instrument)
    }

    pub fn order_by_client_id(&self, client_order_id: &str) -> Option<&OrderEntry> {
        self.client_index
            .get(client_order_id)
            .and_then(|id| self.orders.get(id))
    }

    pub fn resource_cursor(&self) -> (std::sync::Arc<()>, u64) {
        let c = &self.orders.changes;
        (if c.removed.is_some() { Default::default() } else { c.origin.clone() }, c.revision)
    }
    pub fn resource_edits(&self, cursor: &(std::sync::Arc<()>, u64))
        -> Option<impl Iterator<Item = LogicalOrderId> + '_> {
        let c = &self.orders.changes;
        (c.removed.is_none() && std::sync::Arc::ptr_eq(&c.origin, &cursor.0) && cursor.1 <= c.revision)
            .then(|| c.edits.range((std::ops::Bound::Excluded(cursor.1), std::ops::Bound::Unbounded))
                .map(|(_, id)| *id))
    }
    pub fn order_assets(&self) -> (impl Iterator<Item=&InstrumentId>, impl Iterator<Item=&AssetId>) {
        (self.orders.changes.instruments.keys(), self.orders.changes.fees.keys())
    }

    pub fn orders(&self) -> impl Iterator<Item = (&LogicalOrderId, &OrderEntry)> {
        self.orders.iter()
    }

    /// Bounded ordered walk of the resident decision registry by the private publisher.
    /// The returned key is a seek position only. It confers no authority over an order.
    pub fn historical_decision_keys(&self, after: Option<&str>, limit: usize) -> Vec<String> {
        use std::ops::Bound::{Excluded, Unbounded};
        self.decisions.range::<str, _>((after.map_or(Unbounded, Excluded), Unbounded))
            .take(limit).map(|(key, _)| key.to_string()).collect()
    }

    /// Positive resident half of a local PROVEN_NOT_SENT proof. A PG-backed publisher
    /// independently checks the originals and binds this exact content to its checkpoint.
    pub fn local_unsent_identity(&self, key: &str) -> Option<(&OrderEntry, Digest, Digest, Digest)> {
        if self.config.descriptor.mode != Mode::Paper || !self.decision_identity_coverage_complete() {
            return None;
        }
        let decision = self.decision(key)?;
        let proposal = decision.original_proposal.as_ref()?;
        let [approved] = decision.receipt.order_refs.as_slice() else { return None; };
        let [Action::PlaceIoc { .. } | Action::PlaceNative { .. }] = proposal.actions.as_slice() else { return None; };
        let order = self.order(&approved.logical_order_id)?;
        if order.state != OrderState::ProvenNotSent || order.venue_order_id.is_some()
            || order.attempt_id.is_some() || order.cancel_attempt.is_some() || order.cancel_transport.is_some()
            || order.writer_started || order.handed_off || !order.fills.is_empty()
            || order.perp_estimate.is_some() || order.close_position_discrepancy
            || order.close_activation_qty.is_some() || order.estimated_position_epoch.is_some()
            || !order.estimated_reserve_shortfall.is_zero() || !order.estimated_fill_notional.is_zero()
            || !order.fees.is_zero() || !order.filled_qty.is_zero() || !order.reserved_fee.is_zero()
            || !order.reserved_qty.is_zero() || !order.reserved_cash.is_zero()
            || !order.terminal_fills_complete() || !self.pending_fills.is_empty() || self.paper_fees.unresolved()
            || !self.ledger.strategy(&order.strategy)?.assets.settlement_clear_for_retirement()
            || self.behavior.references_order(order.id) || self.account_observations.unresolved()
            || self.client_index.get(order.client_order_id.as_str()) != Some(&order.id)
            // The private resident record owns the immutable proposal checked at creation
            // or decode. Bind it here to the approved order's independently stored digest.
            // The publisher also rehashes the original PG envelope at its verified anchor.
            || decision.receipt.disposition != Disposition::Accepted
            || approved.logical_payload_digest != decision.payload_digest
            || proposal.decision_key.as_string() != key || decision.receipt.decision_key != key {
            return None;
        }
        let origin = decision_origin_digest(proposal);
        if self.decision_origins.get(&origin).map(AsRef::as_ref) != Some(key) { return None; }
        let transport = self.transport_seen.get(&(local_not_sent_writer_id(&order.id), 1))?.as_ref()?;
        Some((order, origin, decision.payload_digest, *transport))
    }



    /// Receipts whose responsibility is part of this recovered economic prefix.
    pub fn accepted_receipts(&self) -> impl Iterator<Item = &DecisionReceipt> {
        self.decisions
            .values()
            .map(|record| &record.receipt)
            .filter(|receipt| receipt.disposition == Disposition::Accepted)
    }

    pub fn decision(&self, key: &str) -> Option<&DecisionRecord> {
        self.decisions.get(key)
    }

    /// Include unclassified legacy records as evidence against assuming a first start.
    /// Current records identify both the logical instance and its exact strategy version.
    pub fn worker_decision_history<'a>(
        &'a self, strategy: &'a StrategyId, version: &'a str,
    ) -> impl Iterator<Item = &'a DecisionRecord> {
        self.decisions.values().filter(move |record| {
            record.strategy.as_ref().is_none_or(|owner| owner == strategy)
                && record.original_proposal.as_ref().is_none_or(|proposal|
                    proposal.strategy_instance == *strategy && proposal.decision_key.strategy_version == version)
        })
    }

    /// Decision recorded for a stable logical origin, if this trigger was already consumed.
    pub fn decision_for_origin(&self, origin: &Digest) -> Option<&DecisionRecord> {
        self.decision_origins
            .get(origin)
            .and_then(|key| self.decisions.get(key))
    }

    /// Stable Core-accepted cursor for one decision key (survives snapshot restore).
    pub fn accepted_decision_cursor(&self, key: &crate::ids::DecisionKey) -> Option<CoreAcceptedDecisionCursor> {
        let decision_key = key.as_string();
        let record = self.decisions.get(decision_key.as_str())?;
        Some(CoreAcceptedDecisionCursor {
            decision_key,
            strategy: key.strategy_id.clone(),
            logical_run: self.config.logical_run.clone(),
            accepted_decision_prefix: record.receipt.accepted_cursor,
            economic_revision: record.receipt.economic_revision,
            predecessor_revision: key.predecessor_revision,
            disposition: record.receipt.disposition.clone(),
            intent_ids: record
                .receipt
                .order_refs
                .iter()
                .map(|reference| reference.logical_order_id)
                .collect(),
        })
    }

    pub fn decision_origin_count(&self) -> usize {
        self.decision_origins.len()
    }

    /// Additive durable identity sidecar: consumed-trigger origins, never part of the
    /// frozen economic state/document digest. Recovery may persist/restore it separately.
    pub fn decision_identity_state_json(&self) -> Json {
        let origins = self
            .decision_origins
            .iter()
            .map(|(origin, key)| {
                Json::object()
                    .set("origin", Json::str(origin.hex()))
                    .set("decision_key", Json::str(key.as_ref()))
            })
            .collect::<Vec<_>>();
        Json::object()
            .set("schema", Json::str(DECISION_IDENTITY_SCHEMA))
            .set("origins", Json::array(origins))
    }

    /// Restore the consumed-trigger identity index after recovery replay.
    ///
    /// Every row must agree with the durable proposal if one is available.
    pub fn restore_decision_identity_state(&mut self, value: &Json) -> Result<()> {
        self.import_decision_identities(value, false)
    }

    /// A merge can also carry nonresident tombstones from the previous prefix.
    /// A repeated merge is idempotent. Never publish a partially validated index.
    pub fn merge_decision_identity_state(&mut self, value: &Json) -> Result<()> {
        self.import_decision_identities(value, true)
    }

    fn import_decision_identities(&mut self, value: &Json, merge: bool) -> Result<()> {
        if value.str_field("schema")? != DECISION_IDENTITY_SCHEMA {
            return Err(EconError::Unsupported("decision identity schema"));
        }
        let entries = value.get("origins").and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing decision origins".into()))?;
        let mut candidate = if merge { self.decision_origins.clone() } else { Default::default() };
        let mut by_key = candidate.iter().map(|(origin, key)| (Arc::clone(key), *origin))
            .collect::<std::collections::BTreeMap<_, _>>();
        let mut seen = std::collections::BTreeSet::new();
        for entry in entries {
            let origin = Digest::parse_hex(entry.str_field("origin")?)?;
            let key = entry.str_field("decision_key")?;
            let key = match self.decisions.get_key_value(key) {
                Some((shared, record)) => {
                    if record.original_proposal.as_ref().is_some_and(|p| decision_origin_digest(p) != origin) {
                        return Err(EconError::Conflict { what: "decision origin differs from original proposal" });
                    }
                    Arc::clone(shared)
                }
                None if merge && Digest::parse_hex(key)?.hex() == key => Arc::from(key),
                None => return Err(EconError::Conflict { what: "identity sidecar references an unknown decision" }),
            };
            if !seen.insert(origin)
                || by_key.insert(Arc::clone(&key), origin).is_some_and(|old| old != origin)
                || candidate.get(&origin).is_some_and(|prior| prior != &key)
            {
                return Err(EconError::DuplicateConflict { key: format!("decision origin {}", origin.hex()) });
            }
            candidate.insert(origin, key);
        }
        self.augment_decision_origins_from_resident_proposals(&mut candidate)?;
        self.decision_origins = candidate;
        self.recompute_unproven_decision_origins();
        Ok(())
    }

    /// Restart reconstruction entry for the consumed-trigger identity index (§06a).
    ///
    /// A restored economic state / checkpoint carries decision records but, by design, not
    /// the additive identity sidecar. Rebuild the origin index from the verified
    /// `original_proposal` payload embedded in each resident record instead of treating
    /// the empty index as "nothing was ever consumed". Records that predate embedded
    /// proposals stay unproven: no origin is fabricated for them, and the returned
    /// `unproven` count reports the identity-coverage gap so restart/eviction paths can
    /// fail closed. Idempotent; callers may invoke it at any safe restore point.
    pub fn reconstruct_decision_origins(&mut self) -> Result<DecisionOriginReconstruction> {
        let mut rebuilt_origins = Default::default();
        let rebuilt = self.augment_decision_origins_from_resident_proposals(&mut rebuilt_origins)?;
        self.decision_origins = rebuilt_origins;
        self.recompute_unproven_decision_origins();
        Ok(DecisionOriginReconstruction {
            rebuilt,
            unproven: self.unproven_decision_origins,
        })
    }

    /// Current identity-coverage state of the consumed-trigger index.
    pub fn decision_origin_reconstruction(&self) -> DecisionOriginReconstruction {
        DecisionOriginReconstruction {
            rebuilt: self.decision_origins.len(),
            unproven: self.unproven_decision_origins,
        }
    }

    /// True only when every resident decision has a proven stable trigger origin.
    /// When false, an absent origin means *unknown*, not "never executed".
    pub fn decision_identity_coverage_complete(&self) -> bool {
        self.unproven_decision_origins == 0
    }

    /// Number of resident decisions whose consumed-trigger origin is unproven.
    pub fn unproven_decision_origins(&self) -> usize {
        self.unproven_decision_origins
    }

    /// Add every origin proven by a resident verified proposal; never drops an existing
    /// authoritative entry. A same-origin/different-key resident pair is a conflict.
    fn augment_decision_origins_from_resident_proposals(
        &self, origins: &mut std::collections::BTreeMap<Digest, Arc<str>>,
    ) -> Result<usize> {
        let mut added = 0usize;
        for (key, record) in &self.decisions {
            let Some(proposal) = &record.original_proposal else {
                continue;
            };
            if proposal.payload_digest() != record.payload_digest
                || proposal.decision_key.as_string() != record.receipt.decision_key
                || proposal.strategy_instance != proposal.decision_key.strategy_id
            {
                return Err(EconError::Conflict {
                    what: "resident decision proposal identity does not verify",
                });
            }
            let origin = decision_origin_digest(proposal);
            match origins.get(&origin) {
                Some(first) if first.as_ref() != key.as_ref() => {
                    return Err(EconError::DuplicateConflict {
                        key: format!("decision origin {}", origin.hex()),
                    });
                }
                Some(_) => {}
                None => {
                    origins.insert(origin, Arc::clone(key));
                    added += 1;
                }
            }
        }
        Ok(added)
    }

    /// Derive the unproven-identity count from resident material: decisions whose trigger
    /// origin is neither reconstructible from a proposal nor covered by the restored
    /// identity sidecar (`unknown` identity evidence, never "never executed").
    fn recompute_unproven_decision_origins(&mut self) {
        let covered: std::collections::BTreeSet<Arc<str>> =
            self.decision_origins.values().cloned().collect();
        self.unproven_decision_origins = self
            .decisions
            .iter()
            .filter(|(key, record)| {
                record.original_proposal.is_none() && !covered.contains(*key)
            })
            .count();
    }

    pub fn metrics(&self) -> CoreMetrics {
        CoreMetrics {
            seq: self.seq,
            financial_revision: self.financial_revision,
            produced_prefix: self.seq,
            decisions: self.decisions.len(),
            open_orders: self.orders.obligations().filter(|o| o.is_open()).count(),
            fills: self.fill_index.len(),
            stopped: self.stopped,
            accepted_decisions: self.accepted_decisions,
            rejected_decisions: self.rejected_decisions,
            duplicate_decisions: self.duplicate_decisions,
            conflict_decisions: self.conflict_decisions,
            decision_origins: self.decision_origins.len(),
            unproven_decision_origins: self.unproven_decision_origins,
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    pub fn stop_reason(&self) -> Option<&str> {
        self.stop_reason.as_deref()
    }

    /// Effective STOP event, including an escalation from maintenance.
    pub fn stop_sequence(&self) -> Option<u64> {
        self.stop_effective_event
    }

    pub fn stream_epoch(&self) -> u64 {
        self.stream_epoch
    }

    /// Adopt a durable stream epoch after restart (new segment, explicit gap).
    pub fn set_stream_epoch(&mut self, epoch: u64) {
        if epoch > self.stream_epoch {
            self.fence_unclosed_cancels(epoch);
            self.stream_epoch = epoch;
        }
    }

    pub fn auth_generation(&self) -> u64 {
        self.auth_generation
    }

    pub fn set_auth_generation(&mut self, generation: u64) {
        if generation > self.auth_generation {
            self.auth_generation = generation;
        }
    }

    pub fn stop(&mut self, reason: &str, logical: &LogicalTime, mono: &MonoTime) -> Result<u64> {
        self.install_stop(reason, None, None, logical, mono)
    }

    pub fn paper_maintenance_breach(&self) -> Option<&Json> {
        self.paper_maintenance_breach.as_ref()
    }

    pub fn paper_margin_policy_source(&self) -> &'static str {
        if self.paper_margin_policy_recorded { "OPENING_JOURNAL" }
        else if self.paper_maintenance_breach.is_some() { "RECORDED_MAINTENANCE_BREACH" }
        else { "UNVERIFIED" }
    }

    pub fn record_opening_paper_margin(&mut self, logical: &LogicalTime, mono: &MonoTime) -> Result<()> {
        if self.config.descriptor.mode != Mode::Paper || !self.is_perp() || self.seq != 0 || self.paper_margin_policy_recorded {
            return Err(EconError::Conflict { what: "Paper margin policy must open a new perpetual stream" });
        }
        self.next_sequence();
        let event = self.issue_event(DomainEventType::PaperPerpMarginPolicyInstalled, self.perp_params.to_json(),
            None, None, None, None, logical, mono);
        self.paper_margin_policy_recorded = true;
        self.emit(event);
        Ok(())
    }

    /// Check the installed position against a qualified mark at Service visibility.
    /// The resulting STOP is a durable economic fact, including when an operator
    /// already stopped new sends while a fill was still outstanding.
    pub fn enforce_paper_perp_maintenance(
        &mut self, mark: &crate::market::NormalizedMarketEvent, report: Option<Digest>,
        logical: &LogicalTime, mono: &MonoTime,
    ) -> Result<Option<u64>> {
        if self.paper_maintenance_breach.is_some() { return Ok(None); }
        let breach = self.first_paper_breach(mark, report, logical.ticks_ns, self.perp_params)?;
        match breach {
            Some(detail) => self.install_stop("PAPER_PERP_MAINTENANCE_BREACH", Some(detail), None, logical, mono).map(Some),
            None => Ok(None),
        }
    }

    fn install_stop(&mut self, reason: &str, breach: Option<Json>, command: Option<(&str, &str)>,
                    logical: &LogicalTime, mono: &MonoTime) -> Result<u64> {
        let escalate = self.stop_reason().is_some_and(Self::maintenance_stop)
            && !Self::maintenance_stop(reason) && breach.is_none();
        if self.stopped && breach.is_none() && !escalate {
            return Ok(self.stop_effective_event.unwrap_or(0));
        }
        let replace = !self.stopped || escalate;
        self.stopped = true;
        if replace { self.stop_reason = Some(reason.to_owned()); }
        let mut payload = Json::object()
            .set("reason", Json::str(self.stop_reason().unwrap_or(reason)))
            .set("auth_generation", Json::int(self.auth_generation as i64));
        if let Some((scope, id)) = command {
            payload = payload.set("scope", Json::str(scope)).set("command_id", Json::str(id));
            self.stop_commands.record(scope, id, reason, self.seq + 1,
                (self.stream_epoch, self.auth_generation, &mono.boot_namespace))?;
        }
        if let Some(detail) = breach {
            payload = payload.set("paper_perp_maintenance_breach", detail.clone());
            self.paper_maintenance_breach = Some(detail);
        }
        let sequence = self.next_sequence();
        let event = self.issue_event(
            DomainEventType::StopEffective,
            payload,
            None,
            None,
            None,
            None,
            logical,
            mono,
        );
        self.emit(event);
        if replace { self.stop_effective_event = Some(sequence); }
        Ok(sequence)
    }

    pub const P1_SWITCH_REASON: &'static str = "P1 candidate version switch";

    pub fn maintenance_binding(payload: &Json) -> Result<Option<Digest>> {
        let reason = payload.str_field("reason")?;
        match payload.get("maintenance_stop_sha256") {
            None if reason.starts_with("maintenance-upgrade-") => Ok(None),
            Some(Json::Str(hex)) if reason == Self::P1_SWITCH_REASON
                && hex.bytes().all(|b| b.is_ascii_hexdigit()) => Digest::parse_hex(hex).map(Some),
            _ => Err(EconError::Unsupported("MAINTENANCE_STOP_MISMATCH")),
        }
    }

    fn validate_maintenance_end(&self, payload: &Json) -> Result<()> {
        Self::maintenance_binding(payload)?;
        if !self.stopped || self.paper_maintenance_breach.is_some()
            || self.stop_reason() != Some(payload.str_field("reason")?)
            || self.stop_sequence() != Some(payload.uint_field("stop_sequence")?)
            || self.auth_generation != payload.uint_field::<u64>("auth_generation")?
        { return Err(EconError::Unsupported("MAINTENANCE_STOP_MISMATCH")); }
        Ok(())
    }

    pub fn end_personal_maintenance(&mut self, logical: &LogicalTime, mono: &MonoTime, binding: Option<Digest>) -> Result<()> {
        let mut payload = Json::object()
            .set("reason",Json::str(self.stop_reason().unwrap_or("")))
            .set("stop_sequence",Json::int(self.stop_sequence().unwrap_or(0) as i64))
            .set("auth_generation",Json::int(self.auth_generation as i64));
        if let Some(digest) = binding {
            payload = payload.set("maintenance_stop_sha256", Json::str(digest.hex()));
        }
        self.validate_maintenance_end(&payload)?;
        self.next_sequence();
        let event = self.issue_event(DomainEventType::PersonalMaintenanceEnded, payload,
            None, None, None, None, logical, mono);
        self.emit(event);
        self.clear_stop();
        Ok(())
    }

    pub fn clear_stop(&mut self) {
        if self.paper_maintenance_breach.is_some() { return; }
        self.stopped = false;
        self.stop_reason = None;
    }

    pub fn drain_events(&mut self) -> Vec<DomainEvent> {
        std::mem::take(&mut self.outbox)
    }

    pub fn pending_event_count(&self) -> usize {
        self.outbox.len()
    }

    pub(crate) fn pending_events_since(&self, start: usize) -> &[DomainEvent] {
        &self.outbox[start..]
    }

    fn next_sequence(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    /// Latest economic event sequence that could change this asset's observed
    /// balance, reservation or booked fill.  Derived incrementally from event
    /// scope only; persisted `to_state_json()` output is unchanged, so restored
    /// cores floor every asset at their durable `seq` until a fresh observation
    /// is accepted and replay advances the touched assets from there.
    pub fn asset_version(&self, asset: &AssetId) -> u64 {
        self.asset_version_floor
            .max(self.asset_versions.get(asset).copied().unwrap_or(0))
    }

    /// True only for a changed component whose intervening events were
    /// exclusively new local reservations. Never evidence of settlement.
    pub fn only_new_reservations_since(&self, asset: &AssetId, version: u64) -> bool {
        version < self.asset_version(asset)
            && self.asset_version_floor <= version
            && self.asset_non_reservation.get(asset).copied().unwrap_or(0) <= version
    }

    /// Snapshot the per-asset evidence versions for a resource read cut.
    pub fn asset_versions_for(
        &self,
        assets: impl IntoIterator<Item = AssetId>,
    ) -> std::collections::BTreeMap<AssetId, u64> {
        assets
            .into_iter()
            .map(|asset| {
                let version = self.asset_version(&asset);
                (asset, version)
            })
            .collect()
    }

    fn active_order_instrument(&self, id: &LogicalOrderId) -> Option<&InstrumentId> {
        self.order_instruments.get(id).or_else(|| {
            self.orders
                .get(id)
                .filter(|order| !order.state.is_terminal())
                .map(|order| &order.instrument)
        })
    }

    fn add_scope_instrument(
        &self,
        out: &mut std::collections::BTreeSet<AssetId>,
        id: &InstrumentId,
    ) -> Option<()> {
        out.insert(self.instrument_base(id)?.clone());
        out.insert(self.config.quote.clone());
        Some(())
    }

    fn add_scope_reserved_fee(
        &self,
        out: &mut std::collections::BTreeSet<AssetId>,
        reserved_fee: Cash,
    ) {
        if reserved_fee.is_positive() {
            self.add_scope_third_fee(out);
        }
    }

    fn add_scope_third_fee(&self, out: &mut std::collections::BTreeSet<AssetId>) {
        if let SpotFeePolicy::Third { asset, .. } = &self.config.descriptor.spot_fees {
            out.insert(asset.clone());
        }
    }

    // Check the facts carried by this event even if its order is cached.
    // The order may already contain this fill during replay and be detached
    // during live emission. A fee belongs to its report, never to later ACKs.
    fn order_event_instrument(&self, event: &DomainEvent) -> Option<InstrumentId> {
        let mut id = event.order_ref;
        if let Some(value) = event.payload.get("logical_order_id") {
            let supplied = LogicalOrderId(Digest::parse_hex(value.as_str()?).ok()?);
            if id.is_some_and(|existing| existing != supplied) {
                return None;
            }
            id = Some(supplied);
        }
        if matches!(event.event_type, DomainEventType::OrderInstalled) {
            if let Some(value) = event.payload.get("order_id") {
                if id != Some(LogicalOrderId(Digest::parse_hex(value.as_str()?).ok()?)) {
                    return None;
                }
            }
        }
        let mut instrument = id.and_then(|id| self.active_order_instrument(&id)).cloned();
        for row in [
            Some(&event.payload),
            event.payload.get("report"),
            event.payload.get("economic_fill_id"),
            event.payload.get("observed"),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(value) = row.get("instrument") {
                let supplied = InstrumentId::new(value.as_str()?).ok()?;
                if instrument.as_ref().is_some_and(|current| *current != supplied) {
                    return None;
                }
                instrument = Some(supplied);
            }
        }
        instrument
    }

    /// An empty set proves a control-only event. Unknown scope invalidates
    /// every asset, including an unregistered prediction instrument.
    fn event_asset_scope(&self, event: &DomainEvent) -> Option<std::collections::BTreeSet<AssetId>> {
        use DomainEventType::*;
        let mut out = std::collections::BTreeSet::new();
        match event.event_type {
            #[cfg(feature = "local-covered-journal")]
            LocalCoveredTransition => None,
            ClientRangeReserved => Some(out),
            StopEffective | ShutdownBoundaryRecorded | PersonalMaintenanceEnded | DecisionRejected | NoOrderRecorded
            | PaperPerpMarginPolicyInstalled => Some(out),
            OrderInstalled | ReservationReleased | OrderSent | OrderAcknowledged | TransportInstalled
            | FillApplied | OrderTerminal | ReconciliationInstalled | RecoveryObserved => {
                if matches!(event.event_type, RecoveryObserved) {
                    if event.payload.str_field("disposition").ok()? != "FILL_PENDING" {
                        return None;
                    }
                } else {
                    event.order_ref?;
                }
                self.add_scope_instrument(&mut out, &self.order_event_instrument(event)?)?;
                if matches!(event.event_type, ReservationReleased | OrderTerminal) {
                    // Both events can release the third-asset fee reserve even when
                    // the report names a different fee asset (for example a cancel).
                    self.add_scope_third_fee(&mut out);
                }
                let report = event.payload.get("report");
                if matches!(event.event_type, FillApplied | RecoveryObserved) {
                    // Never let an absent or malformed fee ride on a cache hit.
                    report?.get("fee_asset")?;
                }
                for row in [Some(&event.payload), report, event.payload.get("observed")]
                    .into_iter()
                    .flatten()
                {
                    if let Some(fee) = row.get("fee_asset") {
                        out.insert(AssetId::new(fee.as_str()?).ok()?);
                    }
                }
                Some(out)
            }
            PersonalRequestChanged => {
                // Admission can reserve quote before OrderInstalled is emitted.
                let terms = event.payload.get("terms")?;
                if terms.str_field("schema").ok()? != "myrmeon-order-request/2"
                    || event.order_ref.is_some()
                {
                    return None;
                }
                let name = terms.get("order")?.str_field("instrument").ok()?;
                let instrument = InstrumentId::new(name).ok()?;
                let approval = event.payload.get("approved");
                let rejection = event.payload.get("rejection");
                match (event.payload.str_field("request").ok()?, approval, rejection) {
                    // Closing a request before admission cannot move a
                    // reservation. Invalid shapes still fail closed below.
                    ("WAITING" | "WITHDRAWN" | "EXPIRED", None, None) => Some(out),
                    ("REJECTED", None, Some(reason)) if !reason.str_field("code").ok()?.is_empty() => Some(out),
                    ("ADMITTED", Some(order), None) => {
                        if order.str_field("instrument").ok()? != instrument.as_str() {
                            return None;
                        }
                        let approved = ApprovedOrderRef::from_json(order).ok()?;
                        self.add_scope_instrument(&mut out, &approved.instrument)?;
                        self.add_scope_reserved_fee(&mut out, approved.reserved_fee);
                        Some(out)
                    }
                    _ => None,
                }
            }
            DecisionAccepted => {
                // A verified idle receipt carries no instrument. Treating it as
                // unknown scope invalidated every asset during a concurrent buy.
                if event.payload.int_field("actions") == Ok(0)
                    && event.payload.get("orders")?.as_array()?.is_empty()
                    && event.payload.get("cancellations").is_none()
                    && event.payload.get("receipt")?.get("order_refs")?.as_array()?.is_empty()
                {
                    let actions = event.payload.get("original_proposal")?.get("actions")?.as_array()?;
                    if !actions.is_empty() && actions.iter().all(|a| a.str_field("kind") == Ok("NO_ORDER")) {
                        return Some(out);
                    }
                }
                let mut complete = true;
                if let Some(rows) = event.payload.get("orders") {
                    for row in rows.as_array()? {
                        let id = LogicalOrderId(Digest::parse_hex(row.as_str()?).ok()?);
                        match self.active_order_instrument(&id) {
                            Some(instrument) => {
                                self.add_scope_instrument(&mut out, instrument)?
                            }
                            None => complete = false,
                        }
                    }
                }
                if let Some(proposal) = event.payload.get("original_proposal") {
                    for action in proposal.get("actions")?.as_array()? {
                        self.add_scope_instrument(
                            &mut out,
                            &InstrumentId::new(action.str_field("instrument").ok()?).ok()?,
                        )?;
                    }
                }
                if let Some(receipt) = event.payload.get("receipt") {
                    // Admission reserves from the receipt before ORDER_INSTALLED
                    // events materialize the rows, so replay must scope by the same
                    // durable terms instead of the live-only order table.
                    let receipt = DecisionReceipt::from_json(receipt).ok()?;
                    for order_ref in &receipt.order_refs {
                        self.add_scope_instrument(&mut out, &order_ref.instrument)?;
                        self.add_scope_reserved_fee(&mut out, order_ref.reserved_fee);
                    }
                    complete = true;
                }
                (complete && !out.is_empty()).then_some(out)
            }
            RiskProtectionChanged => {
                let scope = event.payload.str_field("scope").ok()?;
                if let Some(rest) = scope
                    .strip_prefix("account-inventory/")
                    .or_else(|| scope.strip_prefix("account-inventory-resolved/"))
                {
                    let prefix = format!("{}/", self.config.descriptor.risk_domain);
                    let asset = rest.strip_prefix(&prefix)?;
                    if asset.is_empty() || asset.contains('/') {
                        return None;
                    }
                    out.insert(AssetId::new(asset).ok()?);
                    Some(out)
                } else if let Some(hex) = scope.strip_prefix("operator-cancel/") {
                    let id = LogicalOrderId(Digest::parse_hex(hex).ok()?);
                    self.add_scope_instrument(&mut out, self.active_order_instrument(&id)?)?;
                    Some(out)
                } else {
                    None
                }
            }
            CapitalManagementInstalled if !event.changes_valuation()
                || core_capital::unfunded_activation(&event.payload) => Some(out),
            ConflictObserved | CapitalManagementInstalled | PersonalMarketRegistered
            | IntervalPairRegistered => None,
        }
    }

    fn note_asset_event(&mut self, event: &DomainEvent) {
        match self.event_asset_scope(event) {
            Some(assets) => {
                use DomainEventType::*;
                let reserve = match event.event_type {
                    OrderInstalled => true,
                    PersonalRequestChanged => event.payload.str_field("request") == Ok("ADMITTED"),
                    DecisionAccepted => event.payload.get("cancellations").is_none()
                        && event.payload.get("orders").and_then(Json::as_array).is_some_and(|ids| !ids.is_empty())
                        && event.payload.get("original_proposal").and_then(|p| p.get("actions"))
                            .and_then(Json::as_array).is_some_and(|actions| !actions.is_empty()
                                && actions.iter().all(|a| matches!(a.str_field("kind"),
                                    Ok("PLACE_NATIVE" | "PLACE_IOC" | "BUY_FAK_BUDGET")))),
                    _ => false,
                };
                for asset in assets {
                    if !reserve {
                        self.asset_non_reservation.insert(asset.clone(), event.sequence);
                    }
                    self.asset_versions.insert(asset, event.sequence);
                }
            }
            None => {
                self.asset_version_floor = self.asset_version_floor.max(event.sequence);
            }
        }
        if let Some(id) = event.order_ref {
            // An order can leave the active index without ORDER_TERMINAL: an
            // under-covered cancel/expiry emits ORDER_ACKNOWLEDGED with a
            // terminal state, the proven-not-sent reservation release closes
            // the order, and archiving removes the row outright. Restored
            // cores already index only non-terminal orders.
            let terminal_ack = event.event_type == DomainEventType::OrderAcknowledged
                && matches!(
                    event.payload.str_field("state").ok(),
                    Some("FILLED" | "CANCELED" | "REJECTED" | "EXPIRED" | "PROVEN_NOT_SENT")
                );
            let released_terminal = event.event_type == DomainEventType::ReservationReleased
                && event.payload.str_field("reason").ok() == Some("PROVEN_NOT_SENT");
            let archived = event.event_type == DomainEventType::RecoveryObserved
                && event.payload.str_field("disposition").ok() == Some("ORDER_ARCHIVED");
            match event.event_type {
                DomainEventType::OrderInstalled => {
                    if let Some(instrument) = self.order_event_instrument(event) {
                        self.order_instruments.insert(id, instrument);
                    }
                }
                DomainEventType::OrderTerminal => {
                    self.order_instruments.remove(&id);
                }
                _ if terminal_ack || released_terminal || archived => {
                    self.order_instruments.remove(&id);
                }
                _ => {}
            }
        }
        #[cfg(test)]
        if let Some(trace) = self.asset_version_trace.as_mut() {
            trace.push((
                event.sequence,
                self.asset_version_floor,
                self.asset_versions.clone(),
            ));
        }
    }

    /// Single outbox gate: every emitted event updates the durable replay watermark.
    fn emit(&mut self, event: DomainEvent) {
        self.note_asset_event(&event);
        self.record_usdm_economic_transition(&event);
        self.last_event_id = Some(event.event_id);
        self.outbox.push(event);
    }

    #[allow(clippy::too_many_arguments)]
    fn issue_event(
        &self,
        event_type: DomainEventType,
        payload: Json,
        order: Option<LogicalOrderId>,
        attempt: Option<SendAttemptId>,
        fill: Option<Digest>,
        strategy: Option<StrategyId>,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> DomainEvent {
        DomainEvent::issue(
            self.config.descriptor.risk_domain.clone(),
            self.stream_epoch,
            self.seq,
            event_type,
            payload,
            order,
            attempt,
            fill,
            strategy,
            self.config.logical_run.clone(),
            self.auth_generation,
            self.financial_revision,
            Vec::new(),
            logical.clone(),
            mono.clone(),
            "economic-core",
        )
    }

    /// Record a named business rejection without installing any responsibility.
    ///
    /// This is the only path a cross-domain shared owner may use to reject an intent; an
    /// engineering-contention code can never be recorded as a business disposition.
    pub fn record_rejection(
        &mut self,
        proposal: &DecisionProposal,
        code: &str,
        detail: &str,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<DecisionAdmission> {
        if !crate::coordination::is_business_rejection_code(code) {
            return Err(EconError::InvalidInput(format!(
                "engineering contention code {code} is not a business rejection"
            )));
        }
        self.validate_context(proposal, logical)?;
        if let Some(repeated) = self.repeated_decision(proposal, logical, mono)? {
            return Ok(repeated);
        }
        Ok(self.reject(proposal, code, detail, logical, mono))
    }

    fn validate_context(&self, proposal: &DecisionProposal, logical: &LogicalTime) -> Result<()> {
        if proposal.strategy_instance != proposal.decision_key.strategy_id {
            return Err(EconError::Conflict{what:"decision key owner differs from authenticated strategy"});
        }
        // Manual is reserved even before its first native request or grant.
        let owner = &proposal.strategy_instance;
        if self.personal_book.as_ref() == Some(owner)
            || owner.as_str() == crate::capital::DESK
                && (self.desk_source_active() || self.config.descriptor.mode.uses_native_venue())
        {
            return Err(EconError::Conflict { what: "personal book cannot run a strategy" });
        }
        if logical.timeline_id != self.timeline {
            return Err(EconError::ClockNamespace {
                expected: self.timeline.as_str().to_string(),
                observed: logical.timeline_id.as_str().to_string(),
            });
        }
        if proposal.logical_run != self.config.logical_run {
            return Err(EconError::ModeViolation {
                expected: self.config.logical_run.as_str().to_string(),
                observed: proposal.logical_run.as_str().to_string(),
            });
        }
        if proposal.trigger_key.mode != self.config.descriptor.mode {
            return Err(EconError::ModeViolation {
                expected: self.config.descriptor.mode.as_str().to_string(),
                observed: proposal.trigger_key.mode.as_str().to_string(),
            });
        }
        Ok(())
    }

    /// Answer an already-recorded decision (same key or same stable trigger origin).
    ///
    /// Returns `Some` when the caller must not install anything: the original disposition
    /// and order refs are returned, never a new reservation and never a resubmission.
    fn verified_proposal(payload: &Json, receipt: &DecisionReceipt, digest: Digest, owner: Option<&StrategyId>) -> Result<Option<DecisionProposal>> {
        let Some(raw) = payload.get("original_proposal") else {return Ok(None)};
        let proposal = DecisionProposal::from_json(raw)?;
        if proposal.payload_digest()!=digest || proposal.decision_key.as_string()!=receipt.decision_key
            || owner.is_some_and(|s|s!=&proposal.strategy_instance) || proposal.strategy_instance!=proposal.decision_key.strategy_id {
            return Err(EconError::Conflict{what:"recorded proposal identity does not match receipt"});
        }
        Ok(Some(proposal))
    }

    fn repeated_decision(
        &mut self,
        proposal: &DecisionProposal,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<Option<DecisionAdmission>> {
        let decision_key = proposal.decision_key.as_string();
        if let Some(existing) = self.decisions.get(decision_key.as_str()) {
            if existing.payload_digest == proposal.payload_digest() {
                self.duplicate_decisions += 1;
                let mut receipt = existing.receipt.clone();
                receipt.disposition = Disposition::Duplicate;
                return Ok(Some(DecisionAdmission {
                    receipt,
                    installed: false,
                    cancel_intents: Vec::new(),
                    should_submit: false,
                    duplicate: true,
                }));
            }
            let receipt = DecisionReceipt {
                decision_key,
                disposition: Disposition::Conflict {
                    code: "SAME_KEY_DIFFERENT_PAYLOAD".into(),
                },
                accepted_cursor: self.seq,
                economic_revision: self.financial_revision,
                order_refs: vec![],
            };
            self.emit_conflict(
                proposal,
                "SAME_KEY_DIFFERENT_PAYLOAD",
                Json::object().set("first_payload_digest", Json::str(existing.payload_digest.hex()))
                    .set("first_proposal",existing.original_proposal.as_ref().map(DecisionProposal::to_json).unwrap_or(Json::Null))
                    .set("first_receipt",existing.receipt.to_json())
                    .set("observed_payload_digest", Json::str(proposal.payload_digest().hex()))
                    .set("observed_proposal",proposal.to_json()),
                logical,
                mono,
            );
            self.conflict_decisions += 1;
            return Ok(Some(DecisionAdmission {
                receipt,
                installed: false,
                cancel_intents: Vec::new(),
                should_submit: false,
                duplicate: false,
            }));
        }
        // Stable-origin guard: a consumed real trigger occurrence can never create a
        // second economic decision (e.g. a reconnected worker inventing a new predecessor).
        let origin = decision_origin_digest(proposal);
        if let Some(first_key) = self.decision_origins.get(&origin).cloned() {
            if !self.decisions.contains_key(&first_key) {
                // A retained consumed-origin identity is authoritative even when the
                // historical receipt is not resident. Do not invent a receipt or
                // install another order. The caller can recover the original receipt.
                return Err(EconError::Conflict { what: "consumed decision origin has no resident receipt" });
            }
            if first_key.as_ref() != decision_key {
                if let Some(existing) = self.decisions.get(&first_key) {
                    let mut receipt = existing.receipt.clone();
                    if matches!(receipt.disposition, Disposition::Accepted) {
                        receipt.disposition = Disposition::Duplicate;
                    }
                    self.emit_conflict(
                        proposal,
                        "SAME_TRIGGER_DIFFERENT_DECISION",
                        Json::object()
                            .set("first_decision_key", Json::str(first_key.as_ref()))
                            .set("observed_decision_key", Json::str(decision_key.clone())),
                        logical,
                        mono,
                    );
                    self.conflict_decisions += 1;
                    return Ok(Some(DecisionAdmission {
                        receipt,
                        installed: false,
                        cancel_intents: Vec::new(),
                        should_submit: false,
                        duplicate: true,
                    }));
                }
            }
        }
        Ok(None)
    }

    fn emit_conflict(
        &mut self,
        proposal: &DecisionProposal,
        code: &str,
        detail: Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) {
        let payload = Json::object()
            .set("code", Json::str(code))
            .set("decision_key", Json::str(proposal.decision_key.as_string()))
            .set(
                "origin",
                Json::str(decision_origin_digest(proposal).hex()),
            )
            .set("detail", detail);
        if code == "SAME_KEY_DIFFERENT_PAYLOAD" {
            if proposal.auth_generation != self.auth_generation
                || self.account_observations.decision_conflicts.contains_key(&Digest::of_json(&payload)) {
                return;
            }
            self.account_observations.decision_conflicts.insert(Digest::of_json(&payload), payload.clone());
        }
        let mut conflict = self.issue_event(
            DomainEventType::ConflictObserved,
            payload,
            None,
            None,
            None,
            Some(proposal.strategy_instance.clone()),
            logical,
            mono,
        );
        conflict.sequence = self.next_sequence();
        conflict.event_id = conflict.compute_event_id();
        self.emit(conflict);
    }

    fn reject(
        &mut self,
        proposal: &DecisionProposal,
        code: &str,
        detail: &str,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> DecisionAdmission {
        debug_assert!(
            crate::coordination::is_business_rejection_code(code),
            "engineering contention code {code} must not be a business rejection"
        );
        let receipt = DecisionReceipt {
            decision_key: proposal.decision_key.as_string(),
            disposition: Disposition::Rejected {
                code: code.to_string(),
            },
            accepted_cursor: self.seq,
            economic_revision: self.financial_revision,
            order_refs: vec![],
        };
        let payload = Json::object()
            .set("code", Json::str(code))
            .set("detail", Json::str(detail))
            .set("original_proposal", proposal.to_json())
            .set("decision_key", Json::str(proposal.decision_key.as_string()))
            .set(
                "payload_digest",
                Json::str(proposal.payload_digest().hex()),
            )
            .set("receipt", receipt.to_json());
        self.next_sequence();
        let event = self.issue_event(
            DomainEventType::DecisionRejected,
            payload,
            None,
            None,
            None,
            Some(proposal.strategy_instance.clone()),
            logical,
            mono,
        );
        self.emit(event);
        let decision_key: Arc<str> = Arc::from(receipt.decision_key.as_str());
        self.decisions.insert(
            decision_key.clone(),
            DecisionRecord {
                original_proposal: Some(proposal.clone()),
                strategy: Some(proposal.strategy_instance.clone()),
                payload_digest: proposal.payload_digest(),
                receipt: receipt.clone(),
            },
        );
        self.decision_origins
            .insert(decision_origin_digest(proposal), decision_key);
        self.rejected_decisions += 1;
        DecisionAdmission {
            receipt,
            installed: false,
            cancel_intents: Vec::new(),
            should_submit: false,
            duplicate: false,
        }
    }

    /// Admit one worker proposal. Idempotent per stable decision identity.
    pub fn admit(
        &mut self,
        proposal: &DecisionProposal,
        logical: &LogicalTime,
        mono: &MonoTime,
        reference_price: Option<Price>,
    ) -> Result<DecisionReceipt> {
        Ok(self
            .admit_decision(proposal, logical, mono, reference_price)?
            .receipt)
    }

    pub fn admit_at_trigger_deadline(&mut self, proposal:&DecisionProposal, logical:&LogicalTime,
        mono:&MonoTime, reference_price:Option<Price>, deadline_mono_ns:i64) -> Result<DecisionReceipt> {
        Ok(self.admit_inner(proposal,logical,mono,|_|reference_price,&[],Some(deadline_mono_ns))?.receipt)
    }

    /// Admit one worker proposal and report whether new responsibility was installed.
    ///
    /// Duplicate accepted decisions return the original disposition/order refs with
    /// `installed == false` and `should_submit == false`.
    pub fn admit_decision(
        &mut self,
        proposal: &DecisionProposal,
        logical: &LogicalTime,
        mono: &MonoTime,
        reference_price: Option<Price>,
    ) -> Result<DecisionAdmission> {
        self.admit_inner(proposal, logical, mono, |_| reference_price, &[], None)
    }

    /// Admit a perpetual proposal with explicit per-action reduce-only/close-only intent.
    ///
    /// `options` is positional by action index; missing entries mean a normal order. Spot
    /// domains reject any non-default option (the frozen `Action` record has no such flag).
    pub fn admit_perp(
        &mut self,
        proposal: &DecisionProposal,
        logical: &LogicalTime,
        mono: &MonoTime,
        reference_price: Option<Price>,
        options: &[PerpOrderOptions],
    ) -> Result<DecisionReceipt> {
        Ok(self
            .admit_perp_decision(proposal, logical, mono, reference_price, options)?
            .receipt)
    }

    /// Perpetual `admit_decision`: identical duplicate/no-resubmit semantics.
    pub fn admit_perp_decision(
        &mut self,
        proposal: &DecisionProposal,
        logical: &LogicalTime,
        mono: &MonoTime,
        reference_price: Option<Price>,
        options: &[PerpOrderOptions],
    ) -> Result<DecisionAdmission> {
        if !self.is_perp() {
            return Err(EconError::Unsupported("perp admission on a spot domain"));
        }
        self.admit_inner(proposal, logical, mono, |_| reference_price, options, None)
    }

    pub(crate) fn admit_inner(
        &mut self,
        proposal: &DecisionProposal,
        logical: &LogicalTime,
        mono: &MonoTime,
        reference_price: impl Fn(&InstrumentId) -> Option<Price>,
        options: &[PerpOrderOptions],
        original_deadline_mono: Option<i64>,
    ) -> Result<DecisionAdmission> {
        self.admit_with_execution_books(proposal, logical, mono, reference_price, options, original_deadline_mono, &Default::default())
    }

    pub(crate) fn admit_with_execution_books(
        &mut self,
        proposal: &DecisionProposal,
        logical: &LogicalTime,
        mono: &MonoTime,
        reference_price: impl Fn(&InstrumentId) -> Option<Price>,
        options: &[PerpOrderOptions],
        original_deadline_mono: Option<i64>,
        books: &std::collections::BTreeMap<InstrumentId, crate::event::MarketCut>,
    ) -> Result<DecisionAdmission> {
        self.admit_strategy(StrategyIntake {
            proposal,
            proof: None,
        }, logical, mono, reference_price, options, original_deadline_mono, books)
    }

    #[allow(clippy::too_many_arguments)]
    fn admit_strategy(
        &mut self,
        intake: StrategyIntake<'_>,
        logical: &LogicalTime,
        mono: &MonoTime,
        reference_price: impl Fn(&InstrumentId) -> Option<Price>,
        options: &[PerpOrderOptions],
        original_deadline_mono: Option<i64>,
        books: &std::collections::BTreeMap<InstrumentId, crate::event::MarketCut>,
    ) -> Result<DecisionAdmission> {
        let bound = intake.proposal.bind_perp_options(options)?;
        let proposal = bound.as_ref();
        let options = &proposal.perp_options;
        if !self.is_perp() && options.iter().any(|option| *option != PerpOrderOptions::default()) {
            return Err(EconError::Unsupported("reduce-only intent on a spot domain"));
        }
        self.validate_context(proposal, logical)?;
        if let Some(repeated) = self.repeated_decision(proposal, logical, mono)? {
            return Ok(repeated);
        }
        if self.desk_source_active() && self.capital.allocation_for_strategy(&proposal.strategy_instance).is_none() {
            return Err(EconError::Conflict { what: "desk account requires an approved strategy allocation" });
        }
        if let Some(allocation) = self.capital.allocation_for_strategy(&proposal.strategy_instance) {
            let placements = proposal.actions.iter().filter(|action| action.is_placement()).count();
            let single = self.capital.contract(&proposal.strategy_instance)
                .is_some_and(|contract| contract.kind == CapitalContractKind::SingleExecution);
            let wrong_instrument = allocation.bound_instrument.as_ref().is_some_and(|bound| {
                proposal.actions.iter().any(|action| match action {
                    Action::PlaceIoc { instrument, .. } | Action::PlaceNative { instrument, .. }
                    | Action::BuyFakBudget { instrument, .. } => instrument != bound,
                    _ => false,
                })
            });
            if placements > 0 && (!self.capital.task_commitment_covered(&allocation.task_id)
                || !self.managed_placement_open(&proposal.strategy_instance,
                    intake.proof, &proposal.decision_key.as_string(),
                    matches!(proposal.actions.as_slice(),
                        [Action::PlaceNative { product, side, reduce_only, .. }]
                        if if *product == Product::Perpetual { *reduce_only } else { *side == Side::Sell }),
                ) || (single && placements != 1) || wrong_instrument) {
                return Ok(self.reject(proposal, "CAPITAL_CONTRACT_AUTHORITY",
                    "managed placement requires a confirmed current contract and available execution", logical, mono));
            }
        }
        if self.strategy_identity_conflicted(&proposal.strategy_instance)
            && proposal.actions.iter().any(Action::is_placement) {
            return Ok(self.reject(proposal, "DECISION_IDENTITY_RECONCILIATION_REQUIRED",
                "conflicting proposal content for the authenticated strategy", logical, mono));
        }
        let record_opportunity = self.record_shared_opportunities || self.behavior.rules().iter()
            .any(|r|r.kind==crate::coordination::RuleKind::OpportunityExclusive);
        let opportunity=record_opportunity.then(||proposal.trigger_key.canonical_occurrence_key.clone());
        match self.admit_economic(Some(StrategyIntake { proposal, ..intake }), None, &proposal.strategy_instance, &proposal.actions,
            proposal.auth_generation, opportunity, logical, mono, reference_price, options, original_deadline_mono, books)? {
            EconomicAdmission::Strategy(result) => Ok(result),
            EconomicAdmission::Personal(_) => unreachable!("strategy origin"),
        }
    }

    /// Both origins enter the same cumulative risk, reservation and OMS write set.
    #[allow(clippy::too_many_arguments)]
    fn admit_economic(
        &mut self,
        intake: Option<StrategyIntake<'_>>,
        personal: Option<&personal_request::Record>,
        book_key: &StrategyId,
        actions: &[Action],
        generation: u64,
        opportunity: Option<String>,
        logical: &LogicalTime,
        mono: &MonoTime,
        reference_price: impl Fn(&InstrumentId) -> Option<Price>,
        options: &[PerpOrderOptions],
        original_deadline_mono: Option<i64>,
        books: &std::collections::BTreeMap<InstrumentId, crate::event::MarketCut>,
    ) -> Result<EconomicAdmission> {
        let strategy = intake.map(|source| source.proposal);
        debug_assert!(strategy.is_some() ^ personal.is_some());
        let decision_key = strategy.map(|p| p.decision_key.as_string()).unwrap_or_default();
        let reject = |core: &mut Self, code: &str, detail: &str, logical: &LogicalTime, mono: &MonoTime| {
            if let Some(p) = strategy {
                EconomicAdmission::Strategy(core.reject(p, code, detail, logical, mono))
            } else {
                core.reject_personal(personal.expect("personal intake"), code, detail, logical, mono);
                EconomicAdmission::Personal(None)
            }
        };
        if self.account_observations.inventory_restricted() && actions.iter().any(Action::is_placement) {
            return Ok(reject(self,
                "EXTERNAL_ORDER_RECONCILIATION_REQUIRED",
                "account order ownership or inventory coverage is unresolved",
                logical,
                mono,
            ));
        }
        if actions
            .iter()
            .any(Action::is_placement)
            && self.structural_settlement_blocked(book_key)
            || actions.iter().any(Action::is_placement)
                && self.ledger.strategy(book_key).is_some_and(|book| book.assets.has_settlement_due())
                && !self.perp_execution_policies.iter().any(|policy| policy.strategy == *book_key && policy.estimate_opening)
        {
            return Ok(reject(self,
                "FILL_RECONCILIATION_REQUIRED",
                "outstanding observed settlement for this strategy",
                logical,
                mono,
            ));
        }
        if !self.pending_installs.is_empty() && actions.iter().any(Action::is_placement){
            return Ok(reject(self,"PENDING_ORDER_INSTALL","accepted orders missing OMS installation evidence",logical,mono));
        }
        if self.stopped {
            let reason = self.stop_reason.clone().unwrap_or_else(|| "STOP".into());
            return Ok(reject(self, "STOP_EFFECTIVE", &reason, logical, mono));
        }
        if generation != self.auth_generation {
            return Ok(reject(self,
                "STALE_AUTH_GENERATION",
                "auth generation mismatch",
                logical,
                mono,
            ));
        }
        if let Some(proposal) = strategy {
            if proposal.predecessor_revision > self.financial_revision {
                return Ok(reject(self,
                    "PREDECESSOR_NOT_ACCEPTED",
                    "proposal depends on an unaccepted revision",
                    logical,
                    mono,
                ));
            }
            if let Some((instrument,expected)) = &proposal.position_guard {
                if self.strategy_position(book_key,instrument).and_then(|(_,q)| q) != Some(*expected) {
                    return Ok(reject(self,"TARGET_POSITION_CHANGED","the target quantity was sized against a different outstanding position",logical,mono));
                }
            }
        }
        if actions.len() > MAX_PROPOSAL_ACTIONS {
            return Ok(reject(self, "TOO_MANY_ACTIONS", "action budget", logical, mono));
        }
        // Validate the complete placement count before reserving any resources.
        // Cancels consume no new client ordinal.
        let placements = actions.iter().filter(|a| a.is_placement()).count();
        let source = strategy.map(|p| (book_key, p.decision_key.strategy_version.as_str()));
        let batch = match self.client_batch(placements, source, intake.and_then(|i| i.proof).is_some_and(|p| p.replaying())) {
            Ok(batch) => batch,
            Err(_) => return Ok(reject(self, "CLIENT_RANGE_UNAVAILABLE",
                "no confirmed client range for this writer, contract and batch", logical, mono)),
        };
        // Decision events do not install books. Keep absent balances at zero during prepare.
        let has_book = self.ledger.strategy(book_key).is_some();
        if has_book && ((self.position_inventory.is_some() && self.config.descriptor.product == Product::PredictionClaim)
            || (personal.is_some() && !self.is_perp())) {
            self.ledger.restore_managed_lot_basis(book_key)?;
        }
        // Prepare phase: every check that can fail runs before the first mutation, and
        // reservation needs are accumulated per (strategy, asset) so multi-action
        // proposals are checked against the cumulative requirement, not per action.
        let mut pending: Vec<PendingOrder> = Vec::new();
        let mut cancellations = Vec::<crate::cancel::CancelIntent>::new();
        let mut reservation_totals: std::collections::BTreeMap<
            (StrategyId, AssetId),
            (Cash, &'static str),
        > = std::collections::BTreeMap::new();
        let mut pending_open_orders: usize = 0;
        let mut pending_in_flight: Cash = Cash::ZERO;
        // Orders and positions do not change during prepare. Reuse the base view
        // only within this admission; pending actions remain cumulative below.
        // Lazy evaluation preserves NO_ORDER/cancel-only and early rejection paths.
        let mut base_risk_view: Option<RiskView> = None;
        let mut pending_capital = Cash::ZERO;
        let mut pending_turnover = Cash::ZERO;
        for (index, action) in actions.iter().enumerate() {
            if let Action::Cancel {
                venue,
                instrument,
                target,
            } = action
            {
                let Some(order) = self.orders.get(target) else {
                    if self.archived_id_known(*target) {
                        return Ok(reject(self,
                            "CANCEL_TARGET_UNAUTHORIZED",
                            "target not an open order owned by this strategy and grant",
                            logical,
                            mono,
                        ));
                    }
                    return Ok(reject(self,
                        "CANCEL_UNKNOWN_TARGET",
                        "target not installed",
                        logical,
                        mono,
                    ));
                };
                if order.strategy != *book_key
                    || &order.venue != venue
                    || &order.instrument != instrument
                    || order.auth_generation != generation
                    || order.state.is_terminal()
                    || self.orders.changes.unproven_cancel_origins.contains(target)
                    || self.operator_cancel_key_used(&decision_key, target)
                    || (!order.writer_started
                        && order.venue_order_id.is_none()
                        && order.state != OrderState::Unknown)
                {
                    return Ok(reject(self,
                        "CANCEL_TARGET_UNAUTHORIZED",
                        "target not an open order owned by this strategy and grant",
                        logical,
                        mono,
                    ));
                }
                if self.cancel_tail_uncertain(target) {
                    return Ok(reject(self,
                        "CANCEL_HISTORY_UNVERIFIED",
                        "an earlier writer may have delivered a cancellation",
                        logical,
                        mono,
                    ));
                }
                if !order.can_start_cancel_attempt()
                    || cancellations
                        .iter()
                        .any(|c| c.target().logical_order_id == *target)
                {
                    return Ok(reject(self,
                        "CANCEL_ALREADY_PENDING",
                        "unresolved cancel attempt",
                        logical,
                        mono,
                    ));
                }
                let window = if let Some(deadline) = original_deadline_mono {
                    deadline
                } else if order.native_order.is_some() {
                    return Ok(reject(self,
                        "ORIGINAL_CANCEL_VALIDITY_REQUIRED",
                        "native order cancellation needs its own authorized dispatch window",
                        logical,
                        mono,
                    ));
                } else {
                    order.deadline_mono_ns
                };
                let cancel = crate::cancel::CancelIntent::prepare(
                    &self.config,
                    strategy.ok_or(EconError::Unsupported("personal cancel via original order only"))?,
                    order,
                    window,
                    self.financial_revision + 1,
                )?;
                if mono.ticks_ns >= cancel.target().deadline_mono_ns {
                    return Ok(reject(self,
                        "CANCEL_DEADLINE_EXPIRED",
                        "original validity elapsed",
                        logical,
                        mono,
                    ));
                }
                cancellations.push(cancel);
                continue;
            }
            let (venue,instrument,product,side,price,qty,total_pusd,native_order)=match action {
                Action::PlaceIoc {venue,instrument,product,side,price,qty}=>(venue,instrument,product,side,price,qty,None,None),
                Action::PlaceNative {venue,instrument,product,side,price,qty,total_pusd,native_order,..} =>
                    (venue,instrument,product,side,price,qty,*total_pusd,Some(native_order)),
                Action::BuyFakBudget {venue,instrument,product,price,total}=>{
                    (venue,instrument,product,&Side::Buy,price,&Qty::ZERO,Some(*total),None)
                }
                _=>continue,
            };
            if let Some(code) = self.placement_dependency(
                book_key, instrument, *side, *price, native_order, &Default::default(),
            ) {
                return Ok(reject(self, code, code, logical, mono));
            }
            let ticket_fee = self.instrument_fee_bps(instrument)?;
            let buy_budget = if let Some(total) = total_pusd {
                if *product != Product::PredictionClaim || *side != Side::Buy || !qty.is_zero() {
                    return Ok(reject(self, "BUDGET_PRODUCT", "pUSD budget requires a prediction claim buy with zero share quantity", logical, mono));
                }
                match crate::event::BuyBudget::fund(total, ticket_fee) {
                    Ok(b) => Some(b),
                    Err(e) => return Ok(reject(self, "BUDGET_AMOUNT", &e.to_string(), logical, mono)),
                }
            } else if let Some(quote_qty) = native_order.and_then(|terms| terms.quote_order_qty) {
                if *product != Product::Spot || *side != Side::Buy || !qty.is_zero() {
                    return Ok(reject(self, "QUOTE_ORDER_SIZE", "Spot quote sizing requires a quote-only buy", logical, mono));
                }
                let fee = if self.config.descriptor.spot_fees == SpotFeePolicy::Quote {
                    self.config.fee_bps
                } else {
                    crate::fixed::Bps(0)
                };
                match crate::event::BuyBudget::fund_quote(quote_qty, fee) {
                    Ok(budget) => Some(budget),
                    Err(error) => return Ok(reject(self, "QUOTE_ORDER_SIZE", &error.to_string(), logical, mono)),
                }
            } else {
                None
            };
            if *side==Side::Buy && self.config.limits.max_position_notional.is_positive()
                && self.config.risk_contract_version!=POSITION_RISK_VERSION && *product==Product::Spot
                && self.config.descriptor.mode!=Mode::Backtest {
                return Ok(reject(self,"POSITION_LIMIT_RECONFIRM_REQUIRED",
                    "legacy Spot cap was unenforced; approve myrmeon-risk/2 at the current reference before new buys",logical,mono));
            }
            if *product == Product::PredictionClaim && *side == Side::Buy && self.config.limits.max_position_notional.is_positive()
                && self.config.risk_contract_version!=POSITION_RISK_VERSION {
                return Ok(reject(self,"PREDICTION_POSITION_LIMIT_UNDEFINED",
                    "configured position-notional cap needs an explicit outcome valuation basis",logical,mono));
            }
            if *product==Product::PredictionClaim && (!price.is_positive() || price.raw()>crate::fixed::SCALE as i64
                || native_order.is_none() && buy_budget.is_none() && *side==Side::Buy && self.config.descriptor.mode.uses_native_venue()) {
                return Ok(reject(self,"PREDICTION_ORDER_TERMS","native FAK buys require an explicit pUSD budget; check the outcome price",logical,mono));
            }
            if *product != self.config.descriptor.product {
                return Ok(reject(self,
                    "PRODUCT_MISMATCH",
                    "product not installed",
                    logical,
                    mono,
                ));
            }
            if *venue != self.config.descriptor.venue || self.instrument_base(instrument).is_none()
                || !self.perp_owners.is_empty() && self.perp_owners.get(instrument) != Some(book_key)
            {
                return Ok(reject(self,
                    "SCOPE_MISMATCH",
                    "venue/instrument not installed",
                    logical,
                    mono,
                ));
            }
            let order_base = self
                .instrument_base(instrument)
                .expect("checked instrument")
                .clone();
            let mut perp_options = if self.is_perp() {
                options.get(index).copied().unwrap_or_default()
            } else {
                PerpOrderOptions::default()
            };
            let position_side = if self.is_perp() {
                match native_order.map(crate::native_order::NativeOrder::perp_position_side).transpose() {
                    Ok(side) => side.unwrap_or_default(),
                    Err(error) => return Ok(reject(self, "PERP_POSITION_SIDE", &error.to_string(), logical, mono)),
                }
            } else {
                PositionSide::Both
            };
            if self.is_perp() && self.perp_hedge_mode != (position_side != PositionSide::Both) {
                return Ok(reject(self, "PERP_POSITION_SIDE", "order position side must match the configured USD-M account mode", logical, mono));
            }
            if let Some(terms) = native_order {
                if let Action::PlaceNative { reduce_only, .. } = action {
                    if *reduce_only && *product != Product::Perpetual {
                        return Ok(reject(self, "NATIVE_ORDER_TERMS", "reduce-only requires a perpetual position", logical, mono));
                    }
                    perp_options.reduce_only = *reduce_only || position_side.reduces(*side);
                }
                if !self.config.descriptor.mode.uses_native_venue() {
                    return Ok(reject(self, "NATIVE_EXECUTION_REQUIRED", "this mode has no native order execution model", logical, mono));
                }
                if let Err(error) = terms.validate(venue, *product, *side, total_pusd.is_some(), perp_options.reduce_only) {
                    return Ok(reject(self, "NATIVE_ORDER_TERMS", &error.to_string(), logical, mono));
                }
                if terms.iceberg_quantities().any(|visible| visible >= *qty) {
                    return Ok(reject(self, "NATIVE_ORDER_TERMS", "iceberg quantity must be smaller than order quantity", logical, mono));
                }
                if perp_options.close_only {
                    return Ok(reject(self, "NATIVE_ORDER_TERMS", "native close-position orders need an exact venue-managed position binding", logical, mono));
                }
            }
            let position = self.perp.position_on(book_key, instrument, position_side)
                .map_or(Cash::ZERO, |position| position.qty);
            let reduces = (position.is_positive() && *side == Side::Sell) || (position.is_negative() && *side == Side::Buy);
            let close_position = native_order.is_some_and(|terms| terms.close_position == Some(true));
            let policy = self.perp_execution_policies.iter().find(|policy| policy.strategy == *book_key
                && (&policy.instrument == instrument || policy.strategy.as_str()=="desk-tickets"
                    && self.perp_owners.get(instrument)==Some(&policy.strategy)
                    && self.personal_markets.contains_key(instrument) && policy.estimate_opening));
            let estimated_risk_short = self.is_perp() && policy.is_some_and(|policy| policy.estimate_opening)
                && (self.estimated_exposure_exceeds_authority(book_key, instrument)?
                    || self.ledger.strategy(book_key).is_some_and(|book| book.assets.has_settlement_due()));
            if estimated_risk_short && !reduces {
                return Ok(reject(self, "PERP_ESTIMATE_RISK_UNFUNDED", "existing risk needs reconciliation before adding exposure", logical, mono));
            }
            let risk_reduction_after_estimate = reduces && estimated_risk_short;
            if self.is_perp() && !reduces && self.orders.discrepancy_orders().any(|order| &order.instrument == instrument
                && order.close_position_discrepancy && order.perp_position_side().is_ok_and(|axis| axis == position_side))
            {
                return Ok(reject(self, "PERP_CLOSE_POSITION_RECONCILIATION", "triggered quantity differs from the locally accounted position", logical, mono));
            }
            let close_axis = if *side == Side::Sell { PositionSide::Long } else { PositionSide::Short };
            let whole_axis_locked = self.is_perp() && self.orders_with_obligations().any(|order| &order.instrument == instrument
                && order.perp_position_side().is_ok_and(|axis| position_side == axis)
                && order.native_order.as_ref().is_some_and(|terms| terms.close_position == Some(true))
                && self.order_obligation_open(order))
                || self.is_perp() && pending.iter().any(|item| &item.entry.instrument == instrument
                    && item.entry.perp_position_side().is_ok_and(|axis| position_side == axis)
                    && item.entry.native_order.as_ref().is_some_and(|terms| terms.close_position == Some(true)));
            if whole_axis_locked {
                return Ok(reject(self, "PERP_CLOSE_OWNERSHIP_HELD", "native close-position already owns this account axis", logical, mono));
            }
            let derived_qty;
            let qty = if close_position {
                if !qty.is_zero() || !reduces || !self.config.descriptor.mode.uses_native_venue()
                    || !policy.is_some_and(|p| p.close_sides.contains(&close_axis))
                    || self.perp_owners.is_empty() && self.ledger.strategies().any(|(owner, _)| owner != book_key)
                    || self.orders_with_obligations().any(|order| &order.instrument == instrument && self.order_obligation_open(order)
                        && order.perp_position_side().is_ok_and(|axis| axis == position_side))
                    || !pending.is_empty()
                {
                    return Ok(reject(self, "PERP_CLOSE_OWNERSHIP_REQUIRED", "whole-side authority and an otherwise idle, singly owned position are required", logical, mono));
                }
                perp_options = PerpOrderOptions::close_only();
                derived_qty = cash_to_qty(position.abs()?)?;
                &derived_qty
            } else {
                qty
            };
            let needs_estimate = self.is_perp() && !reduces && !perp_options.reduce_only
                && native_order.is_some_and(|terms| !terms.has_limit_price(*product));
            let perp_estimate = if needs_estimate {
                let Some(approved) = policy.filter(|policy| policy.estimate_opening) else {
                    return Ok(reject(self, "PERP_ESTIMATE_AUTHORITY_REQUIRED", "the operator has not enabled estimated opening risk", logical, mono));
                };
                let Some(book) = books.get(instrument) else {
                    return Ok(reject(self, "PERP_ESTIMATE_DEPTH_REQUIRED", "an authoritative execution book is required", logical, mono));
                };
                let matching = native_order.and_then(|terms| terms.price_match.as_deref());
                let estimate = match crate::perp_execution::estimate_price(book, *side, *qty, matching) {
                    Ok(price) => price,
                    Err(error) => return Ok(reject(self, "PERP_ESTIMATE_DEPTH_REQUIRED", &error.to_string(), logical, mono)),
                };
                Some(crate::perp_execution::PerpEstimate { price: estimate, cut_digest: book.cut_ref.digest(), authority_ref: approved.authority_ref.clone() })
            } else {
                None
            };
            let price = perp_estimate.as_ref().map_or(price, |estimate| &estimate.price);
            let mut view = match base_risk_view {
                Some(view) => view,
                None => {
                    let view = self.risk_view(book_key)?;
                    base_risk_view = Some(view);
                    view
                }
            };
            let order_count = native_order.map_or(1, |terms| terms.exchange_order_count());
            view.open_orders = view.open_orders.saturating_add(pending_open_orders).saturating_add(order_count - 1);
            view.in_flight_notional =
                view.in_flight_notional
                    .checked_add(pending_in_flight)
                    .map_err(|_| EconError::Overflow("in-flight precheck"))?;
            if risk_reduction_after_estimate {
                view.in_flight_notional = Cash::ZERO;
            }
            let reference=reference_price(instrument);
            if perp_estimate.is_none() && native_order.is_some_and(|terms| !terms.has_limit_price(*product)) && reference != Some(*price) {
                return Ok(reject(self, "NATIVE_MARKET_VALUATION", "unpriced order needs the trusted execution cut valuation", logical, mono));
            }
            let quote_cap = native_order.and_then(|terms| terms.quote_notional_limit);
            let list_principal = match native_order.map(|terms| terms.list_principal(*price, *qty)).transpose() {
                Ok(value) => value.flatten(),
                Err(error) => return Ok(reject(self, "NATIVE_LIST_SIZE", &error.to_string(), logical, mono)),
            };
            if let Some(terms) = native_order {
                for leg_price in terms.list_leg_prices() {
                    if let Err(error) = self.config.limits.check_price_band(leg_price, reference) {
                        return Ok(reject(self, "RISK_LIMIT", &error.to_string(), logical, mono));
                    }
                }
            }
            let bounded_principal = buy_budget.map(|budget| budget.max_principal).or(quote_cap).or(list_principal);
            // Neither a strategy nor a native ticket can relax the account limits.
            let mut limits = self.config.limits.clone();
            if let Some(bounds) = self.capital.confirmed_contract(book_key)
                .and_then(|contract| contract.definition.get("desk_limits_v2"))
            {
                limits.max_order_notional = limits.max_order_notional.min(Cash::parse(bounds.str_field("max_order")?)?);
            }
            if let Some(cap) = personal.map(|request| request.max_order()).transpose()?.flatten() {
                limits.max_order_notional = limits.max_order_notional.min(cap);
                // A fixed BASE market buy reserves the full quote cap. Check that
                // the requested quantity also fits at the trusted reference price.
                if quote_cap.is_some() && price.mul_qty_ceil(*qty)? > cap {
                    return Ok(reject(self, "RISK_LIMIT", "market valuation exceeds max_order", logical, mono));
                }
            }
            let risk=match bounded_principal {
                Some(principal) if quote_cap.is_none() || !qty.is_zero() =>
                    limits.check_order_notional(*side, *price, principal, reference, view),
                Some(_) => Err(EconError::InvalidInput("quote-capped order quantity must be positive".into())),
                None=>limits.check_order(*side,*price,*qty,reference,view),
            };
            if let Err(err) = risk {
                return Ok(reject(self, "RISK_LIMIT", &err.to_string(), logical, mono));
            }
            let action_index = ActionIndex(index as u16);
            let order_id = match strategy {
                Some(proposal) => LogicalOrderId::derive(&proposal.decision_key, action_index, venue, instrument, *side),
                None => self.personal_order_id(personal.expect("personal intake")),
            };
            if self.orders.contains_key(&order_id)
                || pending.iter().any(|item| item.entry.id == order_id)
            {
                return Ok(reject(self,
                    "ORDER_ALREADY_INSTALLED",
                    "duplicate order id",
                    logical,
                    mono,
                ));
            }
            let (reserve_cash, reserve_qty) = if self.is_perp() {
                // Perpetual path: independent margin/position algorithm, quote-only cash.
                if let Err(err) = self.perp.check_order_on(
                    book_key,
                    instrument,
                    position_side,
                    *side,
                    Cash::from(*qty),
                    perp_options.reduce_only,
                    perp_options.close_only,
                ) {
                    return Ok(reject(self,
                        "PERP_ORDER_INVALID",
                        &err.to_string(),
                        logical,
                        mono,
                    ));
                }
                let position = self
                    .perp
                    .position_on(book_key, instrument, position_side)
                    .map_or(Cash::ZERO, |position| position.qty);
                let reduces = (position.is_positive() && *side == Side::Sell)
                    || (position.is_negative() && *side == Side::Buy);
                let (same_qty, same_notional, other_hedge_notional, opposite) =
                    self.perp_pending_exposure(book_key, instrument, position_side, *side, &pending, None)?;
                if reduces {
                    if same_qty.checked_add(Cash::from(*qty))? > position.abs()? {
                        return Ok(reject(self,
                            "PERP_REDUCTION_RESERVED",
                            "other orders already claim this position",
                            logical,
                            mono,
                        ));
                    }
                    // Margin was computed as a reduction. Preserve that constraint all
                    // the way to the actual writer even for an ordinary opposite-side IOC.
                    perp_options.reduce_only = true;
                } else {
                    if position.is_zero() && opposite {
                        return Ok(reject(self,
                            "PERP_AMBIGUOUS_DIRECTION",
                            "opposite pending opens cannot guarantee no flip",
                            logical,
                            mono,
                        ));
                    }
                    let occupied = self.perp.open_positions()
                        .filter(|(owner, current)| *owner == book_key && &current.instrument == instrument)
                        .try_fold(Cash::ZERO, |total, (_, current)| {
                            total.checked_add(position_limit::perp_axis_notional(current, *price)?)
                        })?;
                    let at_current_price = price.mul_qty_ceil(cash_to_qty(same_qty)?)?;
                    let increase = same_notional
                        .max(at_current_price)
                        .checked_add(other_hedge_notional)?
                        .checked_add(price.mul_qty_ceil(*qty)?)?;
                    if let Err(err) = self.config.limits.check_position(occupied, increase) {
                        return Ok(reject(self,
                            "POSITION_LIMIT",
                            &format!("scope=strategy basis=gross_margin_notional instrument={} occupied={} pending={} increment={} limit={} reason={err}",
                                instrument.as_str(),occupied.to_canonical(),same_notional.max(at_current_price).checked_add(other_hedge_notional)?.to_canonical(),
                                price.mul_qty_ceil(*qty)?.to_canonical(),self.config.limits.max_position_notional.to_canonical()),
                            logical,
                            mono,
                        ));
                    }
                }
                let requirement = self.perp.order_requirement_on(
                    book_key,
                    instrument,
                    position_side,
                    self.perp_params,
                    *side,
                    *price,
                    Cash::from(*qty),
                    perp_options.reduce_only,
                    perp_options.close_only,
                    self.config.fee_bps,
                )?;
                let funded_requirement = if risk_reduction_after_estimate {
                    let available = self.spendable_cash(book_key)?;
                    let already_reserved = reservation_totals.get(&(book_key.clone(), self.config.quote.clone()))
                        .map_or(Cash::ZERO, |(amount, _)| *amount);
                    requirement.min(available.checked_sub(already_reserved)?.max(Cash::ZERO))
                } else { requirement };
                (funded_requirement, Cash::ZERO)
            } else {
                match side {
                    Side::Buy => (
                        if let Some(b)=buy_budget { b.total } else {
                            let principal = match bounded_principal {
                                Some(cap) => cap,
                                None => price.mul_qty_ceil(*qty)?,
                            };
                            self.spot_buy_hold(principal, ticket_fee)?.1
                        },
                        Cash::ZERO,
                    ),
                    Side::Sell => (Cash::ZERO, self.spot_sell_hold(Cash::from(*qty))?),
                }
            };
            // Accumulate the exact reservation requirement for this sub-account.
            let (need_asset, need_amount, shortfall_code) = if self.is_perp() || side == &Side::Buy
            {
                (
                    self.config.quote.clone(),
                    reserve_cash,
                    "INSUFFICIENT_FUNDS",
                )
            } else {
                (order_base.clone(), reserve_qty, "INSUFFICIENT_INVENTORY")
            };
            let reservation_key = (book_key.clone(), need_asset);
            let entry = reservation_totals
                .entry(reservation_key)
                .or_insert((Cash::ZERO, shortfall_code));
            entry.0 = entry.0.checked_add(need_amount)?;
            let in_flight_contribution = match bounded_principal {
                Some(principal) => principal,
                None => price.mul_qty_ceil(*qty)?,
            };
            // A reduction realizes an existing obligation; it requires its actual
            // fee assets but does not deploy a second copy of the position capital.
                if !perp_options.reduce_only {
                pending_capital = pending_capital.checked_add(reserve_cash)?;
            }
            if !risk_reduction_after_estimate {
                pending_turnover = pending_turnover.checked_add(in_flight_contribution)?;
            }
            pending_in_flight = pending_in_flight
                .checked_add(in_flight_contribution)
                .map_err(|_| EconError::Overflow("in-flight precheck"))?;
            pending_open_orders += order_count;
            let client_ordinal = batch.start + pending.len() as u64;
            let client_order_id = ClientOrderId::encode_in(&self.config.client_namespace, client_ordinal, batch.tag)?;
            if self.client_index.contains_key(client_order_id.as_str()) {
                return Ok(reject(self,
                    "CLIENT_ID_COLLISION",
                    "client id reused",
                    logical,
                    mono,
                ));
            }
            // Service supplies the original authority deadline issued at trigger dispatch.
            // In simulation translate the original logical occurrence onto this clock;
            // consumption latency never creates a second validity window.
            let deadline_mono_ns = match original_deadline_mono {
                Some(value) => value,
                None => {
                    let at = strategy.expect("personal requests supply deadline").cut_ref.available_at_ns as i128 + self.config.order_deadline_ns as i128;
                    i64::try_from(mono.ticks_ns as i128 + at - logical.ticks_ns as i128)
                        .map_err(|_| EconError::Overflow("original order deadline"))?
                }
            };
            if mono.ticks_ns > deadline_mono_ns {
                return Ok(reject(self,"ORDER_DEADLINE_EXPIRED","original trigger validity elapsed",logical,mono));
            }
            let mut entry = OrderEntry::install_with_flags(
                order_id,
                client_order_id,
                book_key.clone(),
                venue.clone(),
                instrument.clone(),
                *product,
                *side,
                *price,
                Cash::from(*qty),
                reserve_cash,
                reserve_qty,
                logical.ticks_ns,
                deadline_mono_ns,
                self.auth_generation,
                perp_options.reduce_only,
                perp_options.close_only,
            );
            entry.buy_budget=buy_budget;
            entry.native_order = native_order.cloned();
            entry.perp_estimate = perp_estimate;
            entry.close_authority_ref = policy.filter(|_| close_position).map(|policy| policy.authority_ref.clone());
            if let SpotFeePolicy::Third {
                asset,
                max_per_order,
            } = &self.config.descriptor.spot_fees
            {
                entry.reserved_fee = *max_per_order;
                let total = reservation_totals
                    .entry((entry.strategy.clone(), asset.clone()))
                    .or_insert((Cash::ZERO, "INSUFFICIENT_FEE_ASSET"));
                total.0 = total.0.checked_add(*max_per_order)?;
            }
            if self.orders.exposure.is_some() {
                match self.check_position_v2(&entry, reference, &pending) {
                    Ok(None)=>(),
                    Ok(Some((code,detail)))=>return Ok(reject(self,code,&detail,logical,mono)),
                    Err(error)=>return Ok(reject(self,"POSITION_LIMIT_UNPROVEN",&error.to_string(),logical,mono)),
                }
            }
            entry.opportunity_occurrence=opportunity.clone();
            let intent = BehaviorIntent {
                strategy: book_key.clone(),
                scope: ScopeId::new(format!(
                    "{}-{}",
                    venue.as_str(),
                    instrument.as_str()
                ))?,
                order: Some(order_id),
                asset: order_base.clone(),
                side: *side,
                opportunity: opportunity.clone(),
            };
            pending.push(PendingOrder {
                entry,
                reserve_cash,
                reserve_qty,
                intent,
            });
        }
        // Cumulative funds/inventory precheck across every action of this one decision.
        for ((strategy, asset), (need, shortfall_code)) in &reservation_totals {
            let free = if asset == &self.config.quote {
                self.spendable_cash(strategy)?
            } else {
                self.ledger.strategy(strategy).map(|book| book.assets.balance(asset).free).unwrap_or_default()
            };
            if free < *need {
                let detail = if personal.is_some() {
                    format!("asset={} required={} available={}",asset.as_str(),need.to_canonical(),free.to_canonical())
                } else { "cumulative reservation precheck".into() };
                return Ok(reject(self,
                    shortfall_code,
                    &detail,
                    logical,
                    mono,
                ));
            }
        }
        if !pending.is_empty() {
            // Replay requires an installed book even for orders with zero reservation.
            if !has_book {
                return Ok(reject(self, "MISSING_STRATEGY_BOOK", "order requires an installed strategy book", logical, mono));
            }
            let risk_view = base_risk_view
                .ok_or(EconError::Conflict { what: "placement missing prepared risk view" })?;
            if let Err(err) = self.check_capital(
                book_key,
                pending_capital,
                pending_turnover,
                pending_in_flight,
                risk_view,
            ) {
                return Ok(reject(self,
                    "CAPITAL_AUTHORIZATION",
                    &err.to_string(),
                    logical,
                    mono,
                ));
            }
        }
        // Same-domain behavior coordination: only when rules apply (zero calls otherwise).
        let mut group_deltas = Vec::new();
        for item in &pending {
            if self.behavior.applicable(&item.intent) {
                let deltas = match self.behavior.prepare(&item.intent) {
                    Ok(d) => d,
                    Err(err) => {
                        return Ok(reject(self,
                            "BEHAVIOR",
                            &err.to_string(),
                            logical,
                            mono,
                        ))
                    }
                };
                if let Err(err) = self.behavior.validate(&deltas, &item.intent) {
                    return Ok(reject(self,
                        "BEHAVIOR_CONFLICT",
                        &err.to_string(),
                        logical,
                        mono,
                    ));
                }
                group_deltas.push((item.intent.clone(), deltas));
            }
        }
        // bind_perp_options and every precheck have completed. The normalized proposal
        // is immutable throughout commit; reuse its exact JSON and payload identity.
        let (payload_digest, proposal_json) = match strategy {
            Some(proposal) => proposal.encoded_with_digest(),
            None => (personal.expect("personal intake").digest, Json::Null),
        };
        // Commit: every fallible check already passed, so funds, behavior and events are
        // installed in one turn with no partial reservation.
        let total_quote = pending.iter().try_fold(Cash::ZERO, |total, item| total.checked_add(item.reserve_cash))?;
        let draw = self.shared_draw(book_key, total_quote, None)?;
        let funding = Self::draw_payload(Json::object(), &draw);
        self.move_shared_quote(book_key, draw)?;
        for item in &pending {
            let book = self
                .ledger
                .strategy_mut(book_key)
                .map_err(|_| EconError::NotFound { what: "strategy" })?;
            if let SpotFeePolicy::Third { asset, .. } = &self.config.descriptor.spot_fees {
                book.assets.reserve(asset, item.entry.reserved_fee)?;
            }
            if item.reserve_cash.is_positive() {
                book.assets.reserve(&self.config.quote, item.reserve_cash)?;
            }
            if item.reserve_qty.is_positive() {
                book.assets.reserve(&item.intent.asset, item.reserve_qty)?;
            }
        }
        for (intent, deltas) in &group_deltas {
            self.behavior.commit(deltas, intent)?;
        }
        let mut order_refs = Vec::new();
        let mut installed_ids = Vec::new();
        let mut installed_orders = Vec::new();
        for item in pending {
            let entry = item.entry;
            self.client_index
                .insert(entry.client_order_id.as_str().to_string(), entry.id);
            order_refs.push(ApprovedOrderRef {
                buy_budget: entry.buy_budget,
                native_order: entry.native_order.clone(),
                perp_estimate: entry.perp_estimate.clone(),
                close_authority_ref: entry.close_authority_ref.clone(),
                mode: self.config.descriptor.mode,
                domain: self.config.descriptor.risk_domain.clone(),
                logical_order_id: entry.id,
                client_order_id: entry.client_order_id.clone(),
                logical_payload_digest: payload_digest,
                economic_revision: self.financial_revision + 1,
                deadline_mono_ns: entry.deadline_mono_ns,
                auth_generation: self.auth_generation,
                risk_contract_version: self.config.risk_contract_version.clone(),
                strategy_instance: entry.strategy.clone(),
                venue: entry.venue.clone(),
                instrument: entry.instrument.clone(),
                product: entry.product,
                side: entry.side,
                price: entry.price,
                qty: cash_to_qty(entry.qty)?,
                reserved_cash: entry.reserved_cash,
                reserved_qty: cash_to_qty(entry.reserved_qty)?,
                reserved_fee: entry.reserved_fee,
                perp_options: PerpOrderOptions {
                    reduce_only: entry.reduce_only,
                    close_only: entry.close_only,
                },
            });
            installed_ids.push(entry.id);
            installed_orders.push(entry);
        }
        let installed_count = installed_ids.len() as u64;
        let decision_revision = self.financial_revision + 1;
        let accepted_cursor = self.seq + 1 + installed_count;
        let receipt = strategy.map(|_| DecisionReceipt {
            decision_key: decision_key.clone(),
            disposition: Disposition::Accepted,
            accepted_cursor,
            economic_revision: decision_revision,
            order_refs: order_refs.clone(),
        });
        for entry in installed_orders {
            if personal.is_none() { self.index_strategy_order(&entry); }
            self.orders.insert(entry.id, entry);
        }
        self.financial_revision = decision_revision;
        debug_assert_eq!(installed_count, batch.next - batch.start);
        self.next_client_ordinal = batch.next;
        self.next_sequence();
        if let Some(request) = personal {
            self.accept_personal(request, &order_refs[0], funding, logical, mono);
        } else {
            let accepted_payload = funding.set("original_proposal", proposal_json)
                .set("decision_key", Json::str(decision_key.clone()))
                .set("payload_digest", Json::str(payload_digest.hex()))
                .set("actions", Json::int(installed_ids.len() as i64))
                .set(
                    "orders",
                    Json::array(installed_ids.iter().map(|id| Json::str(id.hex())).collect()),
                )
                .set("receipt", receipt.as_ref().expect("strategy receipt").to_json())
                .set(
                    "next_client_ordinal",
                    Json::int(self.next_client_ordinal as i64),
                );
            let accepted_payload = if cancellations.is_empty() {
                accepted_payload
            } else {
                for cancel in &cancellations {
                    let mut order = self
                        .orders
                        .get_mut(&cancel.target().logical_order_id)
                        .expect("validated cancellation target");
                    crate::cancel::record_attempt(&mut order, cancel.attempt())?;
                }
                accepted_payload.set(
                    "cancellations",
                    Json::array(
                        cancellations
                            .iter()
                            .map(crate::cancel::CancelIntent::record)
                            .collect(),
                    ),
                )
            };
            let accepted_payload=if let Some(origin)=opportunity.filter(|_|installed_count>0) {accepted_payload.set("opportunity_occurrence",Json::str(origin))} else {accepted_payload};
            let accepted_payload = if let Some(owner) = self.capital.order_ownership(book_key).filter(|_| installed_count > 0) {
                let ownership = owner.to_json();
                self.record_capital_order_owners(owner, &decision_key, installed_ids.iter().copied());
                if self.config.descriptor.mode.uses_native_venue() {
                    self.orders.changes.managed_approvals.extend(order_refs.iter()
                        .filter(|r| r.native_order.is_some()).map(|r| (r.logical_order_id, accepted_cursor)));
                }
                accepted_payload.set("capital_order_owner", ownership)
            } else {
                accepted_payload
            };
            let accepted_payload = match intake.and_then(|source| source.proof) {
                Some(proof) => proof.record(accepted_payload),
                None => accepted_payload,
            };
            let accepted = self.issue_event(
                DomainEventType::DecisionAccepted,
                accepted_payload,
                None,
                None,
                None,
                strategy.map(|_| book_key.clone()),
                logical,
                mono,
            );
            self.emit(accepted);
        }
        for id in &installed_ids {
            let payload = {
                let order = self.orders.get(id).expect("installed order");
                let row = order.buy_budget.map_or_else(Json::object, |b|b.write_for(order.product, Json::object()));
                let row = match &order.native_order {
                    Some(terms) => terms.write(row),
                    None => row,
                };
                let row = match &order.perp_estimate {
                    Some(estimate) => estimate.write(row),
                    None => row,
                };
                let row = if let Some(reference) = &order.close_authority_ref {
                    row.set("close_authority_ref", Json::str(reference))
                } else { row };
                let row = if order.reserved_fee.is_zero() {
                    row
                } else {
                    row.set("reserved_fee", Json::str(order.reserved_fee.to_canonical()))
                };
                let row=if let Some(origin)=&order.opportunity_occurrence {row.set("opportunity_occurrence",Json::str(origin.clone()))} else {row};
                let row = if let Some(request) = personal {
                    row.set("request_id", request.request.get("request_id").unwrap().clone())
                        .set("personal_book", Json::str(book_key.as_str()))
                } else {
                    row.set("strategy", Json::str(order.strategy.as_str()))
                        .set("decision_key", Json::str(decision_key.clone()))
                };
                row.set("order_id", Json::str(order.id.hex()))
                    .set(
                        "client_order_id",
                        Json::str(order.client_order_id.as_str()),
                    )
                    .set("venue", Json::str(order.venue.as_str()))
                    .set("instrument", Json::str(order.instrument.as_str()))
                    .set("product", Json::str(order.product.as_str()))
                    .set("side", Json::str(order.side.as_str()))
                    .set("price", Json::str(order.price.to_canonical()))
                    .set("qty", Json::str(qty_string(order.qty)?))
                    .set("reserved_cash", Json::str(order.reserved_cash.to_canonical()))
                    .set(
                        "reserved_qty",
                        Json::str(qty_string(order.reserved_qty)?),
                    )
                    .set(
                        "created_logical_ns",
                        Json::int(order.created_logical_ns),
                    )
                    .set("deadline_mono_ns", Json::int(order.deadline_mono_ns))
                    .set(
                        "auth_generation",
                        Json::int(order.auth_generation as i64),
                    )
                    .set("reduce_only", Json::Bool(order.reduce_only))
                    .set("close_only", Json::Bool(order.close_only))
            };
            self.next_sequence();
            let event = self.issue_event(
                DomainEventType::OrderInstalled,
                payload,
                Some(*id),
                None,
                None,
                strategy.map(|_| book_key.clone()),
                logical,
                mono,
            );
            self.emit(event);
        }
        if self.seq != accepted_cursor {
            return Err(EconError::Conflict {
                what: "accepted cursor sequence drift",
            });
        }
        let Some(receipt) = receipt else {
            return Ok(EconomicAdmission::Personal(order_refs.pop()));
        };
        if let Some(proposal) = strategy {
            let decision_key: Arc<str> = Arc::from(receipt.decision_key.as_str());
            self.decisions.insert(
                decision_key.clone(),
                DecisionRecord {
                    original_proposal: Some(proposal.clone()),
                    strategy: Some(book_key.clone()),
                    payload_digest,
                    receipt: receipt.clone(),
                },
            );
            self.decision_origins
                .insert(decision_origin_digest(proposal), decision_key);
            self.accepted_decisions += 1;
        }
        let installed = !installed_ids.is_empty();
        Ok(EconomicAdmission::Strategy(DecisionAdmission {
            cancel_intents: cancellations,
            receipt,
            installed,
            should_submit: installed,
            duplicate: false,
        }))
    }


    fn risk_view(&self, strategy: &StrategyId) -> Result<RiskView> {
        let pending: std::collections::BTreeSet<_> = self.pending_fills.values()
            .map(|(id, _, _)| *id).collect();
        self.fold_risk_view(strategy, self.orders.risk_orders(&pending))
    }

    fn fold_risk_view<'a>(&self, strategy: &StrategyId,
        orders: impl Iterator<Item = &'a OrderEntry>) -> Result<RiskView> {
        let mut view = RiskView::default();
        let turnover_task = self.capital.turnover_task_for_strategy(strategy).map(|(task, _)| task);
        for order in orders {
            let (count, notional) = if let Some(budget) = order.buy_budget {
                if !self.order_obligation_open(order) { continue; }
                (1, budget.max_principal.checked_sub(order.spent_principal)?)
            } else if let Some(cap) = order.native_order.as_ref().and_then(|terms| terms.quote_notional_limit) {
                if !self.order_obligation_open(order) { continue; }
                (1, cap)
            } else if let Some(terms) = order.native_order.as_ref().filter(|terms| terms.exchange_order_count() > 1) {
                if !self.order_obligation_open(order) { continue; }
                (terms.exchange_order_count(), terms.list_principal(order.price, order.qty_as_qty()?)?.unwrap_or_default())
            } else {
                let outstanding = order.outstanding_qty()?;
                if !outstanding.is_positive() { continue; }
                let price = order.confirmed_working_price.unwrap_or(order.price);
                (1, price.mul_qty_ceil(cash_to_qty(outstanding)?)?)
            };
            view.open_orders += count;
            view.in_flight_notional = view.in_flight_notional.checked_add(notional)?;
            if turnover_task.is_some_and(|task| self.capital.belongs_to_task(&order.strategy, task)) {
                view.capital_task_in_flight = view.capital_task_in_flight.checked_add(notional)?;
            }
        }
        view.position_notional = self.perp.open_positions()
            .filter(|(owner, p)| *owner == strategy && self.instrument_base(&p.instrument).is_some())
            .try_fold(Cash::ZERO, |total, (_, p)| total.checked_add(p.entry_notional_ceil()?))?;
        Ok(view)
    }

    fn estimated_exposure_exceeds_authority(&self, strategy: &StrategyId, instrument: &InstrumentId) -> Result<bool> {
        let mut unfilled = Cash::ZERO;
        let mut exceeded_estimate = false;
        for order in self.orders.estimated_orders().filter(|order| {
            &order.strategy == strategy && &order.instrument == instrument && order.perp_estimate.is_some()
        }) {
            let open = self.order_obligation_open(order);
            let still_held = self.perp.position_on(strategy, instrument, order.perp_position_side()?)
                .is_some_and(|position| order.estimated_position_epoch == Some(position.position_epoch)
                    && match order.side { Side::Buy => position.qty.is_positive(), Side::Sell => position.qty.is_negative() });
            if open && order.estimated_reserve_shortfall.is_positive() {
                return Ok(true);
            }
            let estimate = order.confirmed_working_price.unwrap_or(order.price);
            let remaining = estimate.mul_qty_ceil(cash_to_qty(order.outstanding_qty()?)?)?;
            if open || still_held {
                unfilled = unfilled.checked_add(remaining)?;
                let exposed = order.estimated_fill_notional.checked_add(remaining)?;
                if exposed > self.config.limits.max_order_notional {
                    return Ok(true);
                }
                exceeded_estimate |= exposed > order.price.mul_qty_ceil(order.qty_as_qty()?)?;
            }
        }
        if exceeded_estimate {
            if let Some(limit) = self.config.capital.max_cumulative_notional {
                let turnover = self.ledger.strategies().try_fold(unfilled, |total, (_, book)|
                    total.checked_add(book.lifetime_bought)?.checked_add(book.lifetime_sold))?;
                if turnover >= limit { return Ok(true); }
            }
        }
        Ok(self.orders.discrepancy_orders().any(|order| &order.strategy == strategy && &order.instrument == instrument && order.close_position_discrepancy))
    }

    /// The installed authorization belongs to this economic domain. Asset free and
    /// realized-profit ownership are still strategy-specific. Turnover is a separate
    /// optional lifetime limit, never recycled by cancellation of a settled order.
    fn check_capital(
        &self,
        owner: &StrategyId,
        new_capital: Cash,
        new_turnover: Cash,
        new_task_turnover: Cash,
        risk: RiskView,
    ) -> Result<()> {
        let auth = &self.config.capital;
        let managed = self.capital.allocation_for_strategy(owner);
        let task = self.capital.turnover_task_for_strategy(owner);
        if new_capital.is_zero() && (new_turnover.is_zero() || auth.max_cumulative_notional.is_none()) && task.is_none() {
            return Ok(());
        }
        let mut occupied = Cash::ZERO;
        let mut turnover = Cash::ZERO;
        let mut task_turnover = Cash::ZERO;
        let mut owner_deployed = Cash::ZERO;
        for (id, book) in self.ledger.strategies() {
            if new_capital.is_positive() {
                let mut deployed = book.assets.balance(&self.config.quote).reserved;
                if self.is_perp() {
                    if let Some((_, positions)) = self.perp.strategies().find(|(owner, _)| *owner == id) {
                        for p in positions.values().filter(|p| self.instrument_base(&p.instrument).is_some()) {
                            deployed = deployed.checked_add(p.margin)?;
                        }
                    }
                } else {
                    deployed = book.deployed_cost(deployed, !self.untracked_lot_edits)?;
                }
                if id == owner {
                    owner_deployed = deployed;
                }
                occupied = occupied.checked_add(deployed)?;
            }
            if auth.max_cumulative_notional.is_some() {
                turnover = turnover
                    .checked_add(book.lifetime_bought)?
                    .checked_add(book.lifetime_sold)?;
            }
            if task.is_some_and(|(task, _)| self.capital.belongs_to_task(id, task)) {
                task_turnover = task_turnover.checked_add(book.lifetime_bought)?.checked_add(book.lifetime_sold)?;
            }
        }
        if new_capital.is_positive() {
            let actual_free = self.spendable_cash(owner)?;
            let mut remaining = auth.remaining_budget(actual_free, occupied)?;
            if let Some(allocation) = managed {
                let room = match self.shared_headroom(owner, Cash::ZERO)? {
                    Some(limit) => limit,
                    None => self.capital.trading_limit(allocation)?.checked_sub(owner_deployed)?.max(Cash::ZERO),
                };
                remaining = remaining.min(room);
            }
            if new_capital > remaining {
                return Err(EconError::LimitExceeded {
                    rule: "deployed_capital",
                    limit: remaining.to_canonical(),
                    observed: new_capital.to_canonical(),
                });
            }
        }
        if let Some(limit) = auth.max_cumulative_notional {
            let total = turnover
                .checked_add(risk.in_flight_notional)?
                .checked_add(new_turnover)?;
            if total > limit {
                return Err(EconError::LimitExceeded {
                    rule: "cumulative_notional",
                    limit: limit.to_canonical(),
                    observed: total.to_canonical(),
                });
            }
        }
        if let Some((_, limit)) = task {
            let total = task_turnover.checked_add(risk.capital_task_in_flight)?.checked_add(new_task_turnover)?;
            if total > limit {
                return Err(EconError::LimitExceeded { rule: "task_cumulative_notional", limit: limit.to_canonical(), observed: total.to_canonical() });
            }
        }
        Ok(())
    }

    fn spot_buy_hold(&self, principal: Cash, rate: Bps) -> Result<(Cash, Cash)> {
        let fee = if self.config.descriptor.spot_fees == SpotFeePolicy::Quote {
            principal.fee_ceil(rate)?
        } else {
            Cash::ZERO
        };
        Ok((fee, principal.checked_add(fee)?))
    }

    fn spot_sell_hold(&self, amount: Cash) -> Result<Cash> {
        if self.config.descriptor.spot_fees == SpotFeePolicy::Base {
            amount.checked_add(amount.fee_ceil(self.config.fee_bps)?)
        } else {
            Ok(amount)
        }
    }

    /// Asset that carries a released reservation for this order.
    fn reservation_asset(&self, order: &OrderEntry) -> AssetId {
        if order.product == Product::Perpetual || order.side == Side::Buy {
            self.config.quote.clone()
        } else {
            self.instrument_base(&order.instrument)
                .expect("installed instrument")
                .clone()
        }
    }

    /// Release the remaining reservation of one order back to its strategy `free` bucket.
    fn release_fee_reserve(
        policy: &SpotFeePolicy,
        ledger: &mut DomainLedger,
        order: &mut OrderEntry,
    ) -> Result<()> {
        if let SpotFeePolicy::Third { asset, .. } = policy {
            if order.reserved_fee.is_positive() {
                ledger
                    .strategy_mut(&order.strategy)?
                    .assets
                    .release(asset, order.reserved_fee)?;
                order.reserved_fee = Cash::ZERO;
            }
        }
        Ok(())
    }

    fn release_order_reservation(&mut self, order: &mut OrderEntry) -> Result<Cash> {
        if self.terminal_disputed(&order.id) {
            return Err(EconError::Conflict { what: "terminal dispute blocks reserve release" });
        }
        Self::release_fee_reserve(&self.config.descriptor.spot_fees, &mut self.ledger, order)?;
        let released = order.release_remaining()?;
        if released.is_positive() {
            let asset = self.reservation_asset(order);
            let book = self.ledger.strategy_mut(&order.strategy)?;
            book.assets.release(&asset, released)?;
            self.settle_shared_quote(&order.strategy)?;
        }
        Ok(released)
    }

    /// Install an actual-writer transport fact (economic install, not the send itself).
    pub fn install_transport_fact(
        &mut self,
        fact: &TransportFact,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<()> {
        cancel_refusal::validate_external_writer(fact)?;
        // Only install_local_not_sent may originate the reserved Core writer.
        // A duplicate still goes through the full canonical digest check.
        if fact.writer_id.ends_with(LOCAL_NOT_SENT_WRITER_SUFFIX)
            && !self.transport_seen.contains_key(&(fact.writer_id.clone(), fact.writer_sequence))
        {
            return Err(EconError::Conflict { what: "reserved local disposition writer" });
        }
        self.install_checked_transport(fact, logical, mono)
    }

    fn install_checked_transport(
        &mut self,
        fact: &TransportFact,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<()> {
        self.install_transport_with_evidence(fact, logical, mono, None)
    }

    fn install_transport_with_evidence(
        &mut self, fact: &TransportFact, logical: &LogicalTime, mono: &MonoTime, seal: Option<&Json>,
    ) -> Result<()> {
        let key = (fact.writer_id.clone(), fact.writer_sequence);
        let payload = fact.to_json();
        // Reuse the canonical payload used by the Journal event, including clock and causal reference.
        let digest = Digest::of_json(&payload);
        if let Some(seen) = self.transport_seen.get(&key) {
            return Self::verify_transport_duplicate(&key, *seen, digest);
        }
        let last = self
            .writer_sequences
            .get(&fact.writer_id)
            .copied()
            .unwrap_or(0);
        if fact.writer_sequence <= last && last > 0 {
            return Err(EconError::Conflict {
                what: "writer sequence regression",
            });
        }
        let order_id = fact.logical_order_id;
        self.check_unsent_transport(fact, None)?;
        self.ensure_historical_order(order_id, logical, mono)?;
        let mut order = self
            .orders
            .remove(&order_id)
            .ok_or_else(|| EconError::UnknownOrder {
                id: order_id.hex(),
            })?;
        let result = self.install_transport_fact_inner(&mut order, fact, payload, digest, logical, mono, seal);
        self.orders.insert(order_id, order);
        self.update_local_position_claims(order_id);
        result
    }

    fn verify_transport_duplicate(key: &(String, u64), seen: Option<Digest>, digest: Digest) -> Result<()> {
        match seen {
            Some(expected) if expected == digest => Ok(()),
            Some(_) => Err(EconError::DuplicateConflict { key: format!("transport {}:{}", key.0, key.1) }),
            None => Err(EconError::Conflict { what: "legacy transport identity has no verified fact digest" }),
        }
    }

    fn unsent_event(
        order: &OrderEntry,
        fact: &TransportFact,
        event: &DomainEvent,
    ) -> bool {
        event.order_ref == Some(order.id)
            && event.attempt_ref == Some(fact.attempt_id)
            && event.strategy_instance.as_ref() == Some(&order.strategy)
            && event.fill_ref.is_none()
            && event.provenance == "economic-core"
            && event.causal_refs.is_empty()
            && event.payload == fact.to_json()
    }

    // Gate fresh dispositions before detaching the OMS row or rehydrating a
    // terminal archive. Legacy pre-start failures also enter ProvenNotSent.
    fn check_unsent_transport(&self, fact: &TransportFact, replay: Option<&DomainEvent>) -> Result<()> {
        use crate::event::TransportKind::{ProvenNotSent, StopClosed, WriteFailed};

        if !matches!(fact.kind, ProvenNotSent | WriteFailed | StopClosed) {
            return Ok(());
        }
        let order = self.orders.get(&fact.logical_order_id)
            .ok_or_else(|| EconError::UnknownOrder { id: fact.logical_order_id.hex() })?;
        if fact.kind != ProvenNotSent && order.writer_started {
            return Ok(());
        }
        order.check_unsent(fact)?;
        if self.client_index.get(order.client_order_id.as_str()) != Some(&order.id)
            || self.terminal_disputed(&order.id)
            || self.pending_fills.values().any(|(id, _, _)| *id == order.id)
            || replay.is_some_and(|event| !Self::unsent_event(order, fact, event))
        {
            return Err(EconError::Conflict { what: "placement non-delivery conflicts with order evidence" });
        }
        Ok(())
    }

    fn index_unsent(&mut self, order: &OrderEntry, fact: &TransportFact, event: &DomainEvent) {
        if fact.kind != crate::event::TransportKind::ProvenNotSent {
            return;
        }
        self.index_independent_unsent(order, fact, event);
        if order.state == OrderState::ProvenNotSent
            && order.unsent_identity(fact)
            && Self::unsent_event(order, fact, event)
            && self.transport_seen.get(&(fact.writer_id.clone(), fact.writer_sequence))
                == Some(&Some(fact.content_digest()))
        {
            let reason = UnsentDiagnostic {
                wire: fact.wire_digest,
                local: fact.writer_id == local_not_sent_writer_id(&order.id),
                causal_ref: fact.causal_ref,
                sequence: event.sequence,
                detail: None,
            };
            self.unsent_diagnostics.entry(order.id)
                .and_modify(|prior| {
                    if prior.as_ref().is_some_and(|p| p.sequence != reason.sequence
                        || p.wire != reason.wire || p.local != reason.local || p.causal_ref != reason.causal_ref)
                    {
                        *prior = None;
                    }
                })
                .or_insert(Some(reason));
        }
    }

    // Only project a machine code with the original order/request binding.
    // The release carries no new authority. Even a malformed optional annotation
    // cannot change accounting or turn an ambiguous send into a refusal.
    fn seal_code<'a>(&self, id: &LogicalOrderId, evidence: &'a Json) -> Option<&'a str> {
        if let Ok(request) = evidence.str_field("request_id") {
            if self.personal_order_ref(request)?.logical_order_id != *id { return None; }
            LocalNotSentReason::evidence_code(evidence)
        } else {
            LocalNotSentReason::strategy_seal_code(id, evidence)
        }
    }

    fn index_seal(&mut self, event: &DomainEvent) {
        let Some(evidence) = event.payload.get("seal") else { return };
        let Some(id) = event.order_ref else { return };
        let Some(code) = self.seal_code(&id, evidence) else { return };
        let Some(Some(reason)) = self.unsent_diagnostics.get_mut(&id) else { return };
        if reason.local && reason.wire == LocalNotSentReason::SealedBeforeHandoff.wire_digest()
            && reason.sequence.checked_add(1) == Some(event.sequence)
            && event.payload.str_field("reason") == Ok("PROVEN_NOT_SENT")
            && event.payload.str_field("writer_id").ok() == Some(local_not_sent_writer_id(&id).as_str())
            && event.payload.int_field("writer_sequence") == Ok(1)
            && reason.causal_ref == Some(Digest::of_json(evidence))
        {
            reason.detail = Some(code.to_owned());
        }
    }

    fn install_transport_fact_inner(
        &mut self,
        order: &mut OrderEntry,
        fact: &TransportFact,
        payload: Json,
        digest: Digest,
        logical: &LogicalTime,
        mono: &MonoTime,
        seal: Option<&Json>,
    ) -> Result<()> {
        self.apply_order_transport(order, fact, logical, mono)?;
        if fact.kind == crate::event::TransportKind::ProvenNotSent {
            let _released = self.release_order_reservation(order)?;
            self.behavior.release_order(order.id);
        }
        let order_id = order.id;
        let strategy = order.strategy.clone();
        let attempt_id = fact.attempt_id;
        self.transport_seen
            .insert((fact.writer_id.clone(), fact.writer_sequence), Some(digest));
        self.writer_sequences
            .insert(fact.writer_id.clone(), fact.writer_sequence);
        self.financial_revision += 1;
        self.next_sequence();
        let event = self.issue_event(
            DomainEventType::TransportInstalled,
            payload,
            Some(order_id),
            Some(attempt_id),
            None,
            Some(strategy.clone()),
            logical,
            mono,
        );
        self.index_unsent(order, fact, &event);
        self.emit(event);
        if fact.kind == crate::event::TransportKind::ProvenNotSent {
            self.next_sequence();
            let payload = Json::object()
                .set("reason", Json::str("PROVEN_NOT_SENT"))
                .set("writer_id", Json::str(fact.writer_id.clone()))
                .set("writer_sequence", Json::int(fact.writer_sequence as i64));
            let payload = match seal.filter(|e| self.seal_code(&order_id, e).is_some()) {
                Some(evidence) => payload.set("seal", evidence.clone()),
                None => payload,
            };
            let release_event = self.issue_event(
                DomainEventType::ReservationReleased,
                payload,
                Some(order_id),
                Some(attempt_id),
                None,
                Some(strategy),
                logical,
                mono,
            );
            self.index_seal(&release_event);
            self.emit(release_event);
        }
        Ok(())
    }

    // -----------------------------------------------------------------------------------
    // I04: accepted-but-not-submitted trusted disposition
    // -----------------------------------------------------------------------------------

    /// Install the trusted Core disposition for an approved order that provably never
    /// entered the actual-writer send boundary.
    ///
    /// Legal proof sources are the [`LocalNotSentReason`] values: the Gateway FIFO refused
    /// the order, the writer channel is closed, or the Service sealed the identity before
    /// handoff. The order must still be `INSTALLED` with no writer start/handoff, no venue
    /// order id and no fill. Once any actual-send evidence exists the order is never
    /// "unsent" and this call is refused (a delivered/actioned order is never claimed as
    /// not delivered).
    ///
    /// The disposition is installed exactly like a real `PROVEN_NOT_SENT` writer fact: one
    /// durable `TRANSPORT_INSTALLED` event (with the stable reason wire digest and the
    /// evidence digest as causal ref) plus the legal `RESERVATION_RELEASED` event, so
    /// existing replay rules release the reservation exactly once. The synthetic writer id
    /// is derived from the logical order id (see [`local_not_sent_writer_id`]) and can
    /// never collide with the real writer sequence. A repeat call is an idempotent no-op.
    pub fn install_local_not_sent(
        &mut self,
        order_id: &LogicalOrderId,
        reason: LocalNotSentReason,
        evidence: &Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<LocalNotSentReceipt> {
        self.ensure_historical_order(*order_id, logical, mono)?;
        let writer_id = local_not_sent_writer_id(order_id);
        let writer_sequence = 1u64;
        let (
            state,
            writer_started,
            handed_off,
            attempt_id,
            venue_identity,
            fill_count,
            auth_generation,
            released_before,
        ) = {
            let order = self
                .orders
                .get(order_id)
                .ok_or_else(|| EconError::UnknownOrder { id: order_id.hex() })?;
            (
                order.state,
                order.writer_started,
                order.handed_off,
                order.attempt_id,
                order.venue_order_id.is_some(),
                order.fills.len(),
                order.auth_generation,
                order.released,
            )
        };
        if state == OrderState::ProvenNotSent
            || self
                .transport_seen
                .contains_key(&(writer_id.clone(), writer_sequence))
        {
            return Ok(LocalNotSentReceipt {
                order_id: *order_id,
                reason,
                writer_id,
                writer_sequence,
                released: Cash::ZERO,
                event_sequence: self.seq,
                already_installed: true,
            });
        }
        if state != OrderState::Installed
            || writer_started
            || handed_off
            || attempt_id.is_some()
            || venue_identity
            || fill_count > 0
        {
            return Err(EconError::InvalidInput(
                "order entered the actual send boundary; it cannot be proven not sent".into(),
            ));
        }
        let fact = TransportFact {
            writer_id: writer_id.clone(),
            writer_sequence,
            attempt_id: SendAttemptId::derive(*order_id, auth_generation, 0),
            logical_order_id: *order_id,
            kind: crate::event::TransportKind::ProvenNotSent,
            wire_digest: reason.wire_digest(),
            clock: mono.clone(),
            causal_ref: Some(Digest::of_json(evidence)),
        };
        let seal = (reason == LocalNotSentReason::SealedBeforeHandoff).then_some(evidence);
        self.install_transport_with_evidence(&fact, logical, mono, seal)?;
        let released_after = self
            .orders
            .get(order_id)
            .map(|order| order.released)
            .unwrap_or(released_before);
        let released = released_after
            .checked_sub(released_before)
            .unwrap_or(Cash::ZERO);
        Ok(LocalNotSentReceipt {
            order_id: *order_id,
            reason,
            writer_id,
            writer_sequence,
            released,
            event_sequence: self.seq,
            already_installed: false,
        })
    }

    /// Hold the full economic obligation of an accepted order whose delivery outcome is
    /// ambiguous (e.g. the writer outcome fact is missing after a crash).
    ///
    /// This never releases funds, never resends, never creates a new order id and never
    /// fabricates a send/not-sent claim. It records one durable, replayable observation
    /// event (`RECOVERY_OBSERVED`, `UNKNOWN_HELD`) and leaves the order non-terminal so a
    /// later verifiable fill/ACK/cancel or a proof-based [`Self::install_local_not_sent`]
    /// can still install exactly once. Orders that already have actual-send evidence or
    /// are terminal are refused: their outcome is not ambiguous.
    pub fn hold_unknown_obligation(
        &mut self,
        order_id: &LogicalOrderId,
        reason: AmbiguousDeliveryReason,
        evidence: &Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<UnknownObligationHeld> {
        self.ensure_historical_order(*order_id, logical, mono)?;
        let evidence_digest = Digest::of_json(evidence);
        let (client_order_id, strategy, state, writer_started, handed_off, fill_count, held) = {
            let order = self
                .orders
                .get(order_id)
                .ok_or_else(|| EconError::UnknownOrder { id: order_id.hex() })?;
            (
                order.client_order_id.as_str().to_string(),
                order.strategy.clone(),
                order.state,
                order.writer_started,
                order.handed_off,
                order.fills.len(),
                order.reserved_cash.is_positive() || order.reserved_qty.is_positive(),
            )
        };
        if state.is_terminal() || writer_started || handed_off || fill_count > 0 {
            return Err(EconError::InvalidInput(
                "order delivery outcome is terminal or already evidenced; no unknown obligation to hold"
                    .into(),
            ));
        }
        let payload = Json::object()
            .set("schema", Json::str(UNKNOWN_OBLIGATION_SCHEMA))
            .set("disposition", Json::str("UNKNOWN_HELD"))
            .set("order_id", Json::str(order_id.hex()))
            .set("client_order_id", Json::str(client_order_id.clone()))
            .set("strategy", Json::str(strategy.as_str()))
            .set("reason", Json::str(reason.as_str()))
            .set("evidence_digest", Json::str(evidence_digest.hex()))
            .set("delivery_outcome", Json::str("UNKNOWN"))
            .set("state", Json::str(state.as_str()))
            .set("writer_started", Json::Bool(writer_started))
            .set("handed_off", Json::Bool(handed_off))
            .set("reservation_held", Json::Bool(held));
        self.next_sequence();
        let event = self.issue_event(
            DomainEventType::RecoveryObserved,
            payload,
            Some(*order_id),
            None,
            None,
            Some(strategy.clone()),
            logical,
            mono,
        );
        self.emit(event);
        Ok(UnknownObligationHeld {
            order_id: *order_id,
            client_order_id,
            strategy,
            reason,
            state,
            writer_started,
            handed_off,
            reservation_held: held,
            released: Cash::ZERO,
            event_sequence: self.seq,
        })
    }

    /// Accepted orders with no actual-writer claim and no fill.
    ///
    /// After a restart these are exactly the orders whose delivery outcome cannot be
    /// proven from the Journal: the Service must hold their obligation
    /// ([`Self::hold_unknown_obligation`]) unless independent evidence (writer fact/venue
    /// tape) proves delivery or non-delivery. They are never auto-released or resent.
    pub fn unsubmitted_orders(&self) -> Vec<UnsubmittedOrderView> {
        self.orders
            .values()
            .filter(|order| {
                !order.writer_started
                    && !order.handed_off
                    && order.attempt_id.is_none()
                    && order.fills.is_empty()
                    && !order.state.is_terminal()
            })
            .map(|order| UnsubmittedOrderView {
                order_id: order.id,
                client_order_id: order.client_order_id.as_str().to_string(),
                strategy: order.strategy.clone(),
                state: order.state,
                deadline_mono_ns: order.deadline_mono_ns,
                reserved_cash: order.reserved_cash,
                reserved_qty: order.reserved_qty,
            })
            .collect()
    }

    pub fn settlement_blocked(&self, strategy: &StrategyId) -> bool {
        self.structural_settlement_blocked(strategy) || self.ledger
            .strategy(strategy)
            .is_some_and(|b| b.assets.has_settlement_due())
    }

    fn structural_settlement_blocked(&self, strategy: &StrategyId) -> bool {
        self.paper_quote_fee_pending(strategy)
            || self.account_observations.blocks_strategy(strategy, &self.orders, &self.client_index)
            || self.disputed_spot_transfer(strategy)
            || self.ledger.suspense_exceeds_unallocated()
            || self.orders.obligations().any(|order| &order.strategy == strategy && order.state.is_terminal() && !order.terminal_fills_complete())
            || (self.is_perp() && (self.perp.has_unknown_basis() || self.perp_owners.is_empty() && self.ledger.strategies().any(|(owner,_)| owner != strategy)))
            || self
                .pending_fills
                .values()
                .any(|(id, _, _)| self.orders.get(id).is_some_and(|o| &o.strategy == strategy))
    }

    pub fn has_unresolved_settlement(&self) -> bool {
        self.paper_fees.unresolved() || !self.pending_fills.is_empty() || self.ledger.has_settlement_due()
            || self.account_observations.unresolved() || self.perp.has_unknown_basis()
            || self.orders.discrepancy_orders().next().is_some()
            || self.orders.obligations().any(|order| order.state.is_terminal() && !order.terminal_fills_complete())
    }

    fn fill_key(report: &VenueReport) -> Result<Digest> {
        Ok(crate::ids::NativeFillKey {
            venue: report.venue.clone(),
            account: report.account.clone(),
            instrument: report.instrument.clone(),
            native_trade_id: report
                .native_trade_id
                .clone().filter(|id|!id.is_empty())
                .ok_or_else(|| EconError::InvalidInput("fill without native trade id".into()))?,
        }
        .digest())
    }

    pub(crate) fn report_already_installed(&self, digest: &Digest) -> bool {
        self.installed_reports.contains(digest)
    }

    pub(crate) fn validate_report_scope(&self, report: &VenueReport) -> Result<()> {
        self.validate_claim_proof(report)?;
        if report.venue != self.config.descriptor.venue || report.account != self.config.descriptor.account
            || self.instrument_base(&report.instrument).is_none() {
            return Err(EconError::InvalidInput("report outside real account/instrument".into()));
        }
        if crate::oms::zero_rejection_provenance(report)
            && (!self.config.descriptor.mode.uses_native_venue()
                || report.kind != VenueReportKind::Rejected || report.venue_order_id.is_empty()) {
            return Err(EconError::Conflict { what: "misplaced signed rejection proof" });
        }
        if self.config.descriptor.mode.uses_native_venue() && report.kind == VenueReportKind::Rejected
            && report.venue_order_id.is_empty() && report.gross_quote.is_some() {
            return Err(EconError::Conflict { what: "unbound rejection carries a payment" });
        }
        // One fill-quantity rule for every entry point, including reports constructed
        // natively rather than decoded from JSON. Terminal/cancel reports keep their own
        // zero semantics and are not constrained here.
        if matches!(
            report.kind,
            VenueReportKind::PartiallyFilled | VenueReportKind::Filled
        ) && !report.qty.is_positive()
        {
            return Err(EconError::InvalidInput(
                "fill report without a positive quantity".into(),
            ));
        }
        Ok(())
    }

    /// Apply one venue report and settle exact fills into the ledger.
    pub fn apply_report(
        &mut self,
        report: &VenueReport,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<()> {
        let result = self.apply_report_once(report, logical, mono);
        if self.pending_fills.is_empty() || !self.live_spot_payments() || report.gross_quote.is_none()
            || !matches!(report.kind, VenueReportKind::Filled | VenueReportKind::PartiallyFilled)
        {
            return result;
        }
        if matches!(result, Ok(()) | Err(EconError::NotFound { what: spot_pending::WAITING })) {
            self.resume_paid_spot(report, logical, mono)?;
            if self.fill_index.contains_key(&Self::fill_key(report)?) { return Ok(()); }
        }
        result
    }

    fn apply_report_once(&mut self, report: &VenueReport, logical: &LogicalTime, mono: &MonoTime) -> Result<()> {
        if self.report_already_installed(&report.report_digest()) {
            return Ok(());
        }
        self.validate_report_scope(report)?;
        self.ensure_historical_client(&report.client_order_id, logical, mono)?;
        let by_client=self.client_index.get(&report.client_order_id).copied();
        let by_venue = if report.venue_order_id.is_empty() { None } else { self.venue_index.get(&self.venue_order_key(&report.instrument, &report.venue_order_id)).copied() };
        if by_client.zip(by_venue).is_some_and(|(a,b)|a!=b) {
            return Err(EconError::Conflict{what:"venue and client report identities disagree"});
        }
        let Some(order_id) = by_client.or(by_venue) else {
            if report.native_trade_id.is_some() && matches!(report.kind, VenueReportKind::PartiallyFilled | VenueReportKind::Filled) {
                let fact = self.report_observation(report, None);
                self.observe_unclaimed(fact, logical, mono)?;
                return Ok(());
            }
            return Err(EconError::UnknownOrder { id: report.client_order_id.clone() });
        };
        if self.orders.get(&order_id).is_none_or(|entry|entry.client_order_id.as_str()!=report.client_order_id || entry.instrument!=report.instrument) {
            return Err(EconError::Conflict{what:"report does not match the bound order"});
        }
        if self.config.descriptor.mode.uses_native_venue()
            && (matches!(report.kind, VenueReportKind::Canceled | VenueReportKind::Expired | VenueReportKind::FilledCumulative)
                || report.kind == VenueReportKind::Rejected && !report.venue_order_id.is_empty())
        {
            match self.check_native_terminal(report, logical, mono)? {
                terminal_evidence::Verdict::Continue => {}
                terminal_evidence::Verdict::Repeat => return Ok(()),
                terminal_evidence::Verdict::Disputed(what) => return Err(EconError::Conflict { what }),
            }
        }
        let mut order = self
            .orders
            .remove(&order_id)
            .ok_or_else(|| EconError::UnknownOrder { id: order_id.hex() })?;
        let result = self.apply_report_inner(&mut order, report, logical, mono, false);
        self.orders.insert(order_id, order);
        self.update_local_position_claims(order_id);
        result
    }

    /// Returns the settled native execution only when its economic content agrees.
    fn match_settled_fill<'a>(&self, order: &'a OrderEntry, report: &VenueReport) -> Option<&'a crate::oms::FillRecord> {
        let fill = order.has_fill(report.native_trade_id.as_deref()?)?;
        let permits_missing_quote = order.product == Product::PredictionClaim
            || self.config.descriptor.mode.requires_native_consideration(order.product);
        (fill.venue_order_id == report.venue_order_id
            && fill.claim_position == report.claim_position
            && fill.qty == Cash::from(report.qty)
            && fill.price == report.price
            && (fill.gross_quote == report.gross_quote
                || permits_missing_quote && fill.gross_quote.is_some() && report.gross_quote.is_none())
            && fill.fee == report.fee && (fill.fee.is_zero() || fill.fee_asset == report.fee_asset)
            && order.client_order_id.as_str() == report.client_order_id).then_some(fill)
    }

    fn apply_report_inner(
        &mut self,
        order: &mut OrderEntry,
        report: &VenueReport,
        logical: &LogicalTime,
        mono: &MonoTime,
        defer_quote_fee: bool,
    ) -> Result<()> {
        if order.venue != report.venue
            || order.instrument != report.instrument
            || report.account != self.config.descriptor.account
        {
            return Err(EconError::InvalidInput("report scope mismatch".into()));
        }
        let order_id = order.id;
        let is_fill = matches!(
            report.kind,
            VenueReportKind::PartiallyFilled | VenueReportKind::Filled
        );
        let mut report = report;
        let pending_report;
        let mut prepared_release = None;
        let mut folded_terminal = false;
        if is_fill {
            let key = Self::fill_key(report)?;
            if report.account != self.config.descriptor.account {
                return Err(EconError::InvalidInput("fill account mismatch".into()));
            }
            if let Some(owner) = self.fill_index.get(&key).copied() {
                // Recovery can install the venue tape first. Receipt time, provenance
                // and the transport envelope may differ when the actual report follows.
                if owner == order.id && self.match_settled_fill(order, report).is_some() {
                    // The execution can repeat with a different final status.
                    // Deduplicate the payment while retaining a new conflict.
                    if report.kind == VenueReportKind::Filled {
                        if let Some(payload) = self.late_fill_dispute(order, order, report, logical, mono)? {
                            self.install_terminal_dispute(order.id, payload, logical, mono);
                        }
                    }
                    if Self::install_fill_time(order, report)? {
                        if self.live_spot_payments() {
                            if let Some(fill) = report.native_trade_id.as_deref().and_then(|id| order.has_fill(id)) {
                                self.posted_spot.observe(order, fill);
                            }
                        }
                        let payload = Json::object().set("disposition", Json::str("FILL_TIME_EVIDENCE"))
                            .set("report", report.to_json());
                        self.issue_account_observation(payload, Some(order.id), Some(key), logical, mono);
                        self.installed_reports.insert(report.report_digest());
                    }
                    return Ok(());
                }
                let original = self.installed_fill_observation(key, order);
                self.record_fill_conflict(key, Some(owner), original, self.report_observation(report, Some(order.side)), logical, mono);
                return Err(EconError::DuplicateConflict { key: key.hex() });
            }
            if self.account_observations.unclaimed.len() > 0 && !self.account_observations.unclaimed.contains_key(&key) {
                let incoming = self.report_observation(report, Some(order.side));
                if self.has_provisional_unclaimed(&incoming, key) {
                    self.observe_unclaimed(incoming, logical, mono)?;
                }
            }
            if let Some(original) = self.account_observations.unclaimed.get(&key) {
                let incoming = self.report_observation(report, Some(order.side));
                if !account_observations::compatible(original, &incoming) {
                    self.record_fill_conflict(key, Some(order.id), original.clone(), incoming, logical, mono);
                    return Err(EconError::DuplicateConflict { key: key.hex() });
                }
            }
            // The fill key binds venue/account/instrument/trade. A second transport
            // observation can have a different receipt time, source, or order status.
            // Retry the first complete observation so journal replay uses identical facts.
            pending_report = match self.pending_fills.get(&key) {
                Some((id, stored, stamp)) if *id == order.id && stored.same_fill_economics(report)
                    && (stored.gross_quote == report.gross_quote || (order.product == Product::PredictionClaim || self.config.descriptor.mode.requires_native_consideration(order.product)) &&
                        (stored.gross_quote.is_none() || report.gross_quote.is_none())) => {
                    let mut complete = stored.clone();
                    let mut stamp = *stamp;
                    let merged = stamp.merge(&mut complete, report, self.live_spot_payments())?;
                    // Payment evidence refines the original pending report without
                    // changing its kind. Preserve a new final reason before a
                    // durable payment correction can make that partial executable.
                    if report.kind == VenueReportKind::Filled && complete.kind != report.kind
                        && !self.account_observations.disputed_fill(key) {
                        if let Some(payload) = self.late_fill_dispute(order, order, report, logical, mono)? {
                            self.install_terminal_dispute(order.id, payload, logical, mono);
                        }
                    }
                    if let Some(payload) = merged {
                        let pending = self.pending_fills.get_mut(&key).expect("existing pending fill");
                        pending.1 = complete.clone();
                        pending.2 = stamp;
                        self.issue_account_observation(payload, Some(order.id), Some(key), logical, mono);
                    }
                    Some(complete)
                }
                Some((owner, original, _)) => {
                    let original = self.report_observation(original, Some(order.side));
                    self.record_fill_conflict(key, Some(*owner), original, self.report_observation(report, Some(order.side)), logical, mono);
                    return Err(EconError::DuplicateConflict { key: key.hex() });
                }
                None => None,
            };
            report = pending_report.as_ref().unwrap_or(report);
            if self.account_observations.disputed_fill(key) {
                return Err(EconError::DuplicateConflict { key: key.hex() });
            }
            // Preserve the established event identities for normally funded orders.
            // A late or previously unresolved terminal fill is self-contained at its durable prefix.
            let fold_terminal = order.state.is_terminal()
                || self.pending_fills.contains_key(&key)
                || report.fee_asset != self.config.quote
                || self.config.descriptor.spot_fees != SpotFeePolicy::Quote;
            let mut dispute = None;
            let (payload, released) =
                match self.stage_order_fill(order, report).and_then(|staged| {
                    if self.wait_for_predecessor(order, key, report) {
                        return Err(EconError::NotFound { what: spot_pending::WAITING });
                    }
                    dispute = self.late_fill_dispute(order, &staged, report, logical, mono)?;
                    self.post_fill(order, staged, report, key, fold_terminal, None, dispute.is_some(), defer_quote_fee)
                }) {
                    Ok(result) => result,
                    Err(error) => {
                        if !self.pending_fills.contains_key(&key) {
                            self.financial_revision += 1;
                            self.next_sequence();
                            *self.pending_instruments.entry(report.instrument.clone()).or_default()+=1;
                            self.pending_fills
                                .insert(key, (order.id, report.clone(), self.seq.into()));
                            let payload = Json::object()
                                .set("disposition", Json::str("FILL_PENDING"))
                                .set("report", report.to_json())
                                .set("reason", Json::str(error.to_string()));
                            let event = self.issue_event(
                                DomainEventType::RecoveryObserved,
                                payload,
                                Some(order.id),
                                order.attempt_id,
                                Some(key),
                                Some(order.strategy.clone()),
                                logical,
                                mono,
                            );
                            self.emit(event);
                        }
                        return Err(error);
                    }
                };
            if let Some(payload) = dispute {
                self.install_terminal_dispute(order_id, payload, logical, mono);
            }
            prepared_release = released;
            folded_terminal = payload.get("terminal_release").is_some();
            self.financial_revision += 1;
            self.next_sequence();
            let event = self.issue_event(
                DomainEventType::FillApplied,
                payload,
                Some(order.id),
                order.attempt_id,
                Some(key),
                Some(order.strategy.clone()),
                logical,
                mono,
            );
            self.emit(event);
        } else {
            let new_report = self.apply_non_fill_report(order, report)?;
            if !new_report {
                // A repeated non-fill report with identical content is a no-op.
                self.installed_reports.insert(report.report_digest());
                self.index_report_order(&report, order_id);
                return Ok(());
            }
        }
        self.finish_report(order, report, prepared_release, folded_terminal, logical, mono)
    }

    fn finish_report(
        &mut self, order: &mut OrderEntry, report: &VenueReport,
        prepared_release: Option<Cash>, folded_terminal: bool,
        logical: &LogicalTime, mono: &MonoTime,
    ) -> Result<()> {
        let order_id = order.id;
        let is_fill = matches!(report.kind, VenueReportKind::PartiallyFilled | VenueReportKind::Filled);
        self.index_report_order(&report, order_id);
        // Terminal accounting: release only when all fills are accounted for.
        if order.state.is_terminal() && order.terminal_fills_complete()
            && !self.terminal_disputed(&order.id)
            && !self.pending_fills.values().any(|(id,_,_)| *id == order.id) {
            let released = if let Some(amount) = prepared_release {
                amount
            } else {
                let amount = self.release_order_reservation(order)?;
                self.behavior.release_order(order.id);
                amount
            };
            if !folded_terminal {
                self.financial_revision += 1;
            }
            self.next_sequence();
            let payload = self.terminal_event_payload(order, released, report);
            let event = self.issue_event(
                DomainEventType::OrderTerminal,
                payload,
                Some(order_id),
                order.attempt_id,
                None,
                Some(order.strategy.clone()),
                logical,
                mono,
            );
            self.note_quote_terminal(order, &event)?;
            self.emit(event);
        } else if !is_fill {
            // Non-fill non-terminal reports (ack / unknown) still change economic order
            // state, so they must be durable replay inputs.
            self.financial_revision += 1;
            self.next_sequence();
            let payload = self.acknowledgment_event_payload(order, report);
            let event = self.issue_event(
                DomainEventType::OrderAcknowledged,
                payload,
                Some(order_id),
                order.attempt_id,
                None,
                Some(order.strategy.clone()),
                logical,
                mono,
            );
            self.emit(event);
        }
        self.installed_reports.insert(report.report_digest());
        Ok(())
    }

    /// A signed terminal witness may repeat the last execution already installed
    /// by reconciliation. Only the terminal event and reserve release are new.
    pub fn complete_recovered_quote_buy(
        &mut self, report: &VenueReport, cumulative: Qty, logical: &LogicalTime, mono: &MonoTime,
    ) -> Result<()> {
        let order = self.order_by_client_id(&report.client_order_id)
            .ok_or(EconError::NotFound { what: "recovered quote buy" })?;
        self.verify_quote_completion(order, report, Cash::from(cumulative))?;
        if order.state == OrderState::Filled {
            return Ok(());
        }
        let id = order.id;
        let mut order = self.orders.remove(&id).ok_or(EconError::UnknownOrder { id: id.hex() })?;
        let result = order.transition(OrderState::Filled).and_then(|()| {
            order.terminal_cumulative_qty = Some(order.filled_qty);
            self.finish_report(&mut order, report, None, false, logical, mono)
        });
        self.orders.insert(id, order);
        self.update_local_position_claims(id);
        result
    }

    fn verify_quote_completion(&self, order: &OrderEntry, report: &VenueReport, cumulative: Cash) -> Result<()> {
        self.validate_report_scope(report)?;
        if order.product != Product::Spot || order.side != Side::Buy || order.buy_budget.is_none()
            || self.terminal_disputed(&order.id)
            || report.kind != VenueReportKind::Filled || order.instrument != report.instrument
            || order.venue != report.venue || report.venue_order_id.is_empty()
            || order.venue_order_id.as_ref() != Some(&report.venue_order_id)
            || order.filled_qty != cumulative || !cumulative.is_positive()
            || order.terminal_cumulative_qty.is_some_and(|qty| qty != cumulative)
            || !matches!(order.state, OrderState::PartiallyFilled | OrderState::Filled)
            || self.pending_fills.values().any(|(id, _, _)| *id == order.id)
            || self.fill_index.get(&Self::fill_key(report)?) != Some(&order.id)
            || report.gross_quote.is_none()
            || self.match_settled_fill(order, report).is_none()
            || order.fills.last().is_none_or(|last| {
                Some(&last.native_trade_id) != report.native_trade_id.as_ref()
                    || last.fee_asset != report.fee_asset
            })
        {
            return Err(EconError::Conflict { what: "quote buy terminal differs from settled execution" });
        }
        Ok(())
    }

    fn ordinary_simulated_spot(&self, order: &OrderEntry) -> bool {
        matches!(self.config.descriptor.mode, Mode::Paper | Mode::Backtest)
            && order.product == Product::Spot
            && order.buy_budget.is_none()
            && !order.native_order.as_ref().is_some_and(|terms| terms.sor == Some(true))
    }

    fn stage_order_fill(&self, order: &mut OrderEntry, report: &VenueReport) -> Result<OrderEntry> {
        if report
            .native_trade_id
            .as_deref()
            .is_some_and(|id| order.has_fill(id).is_some())
        {
            return Err(EconError::Conflict {
                what: "OMS fill exists without committed report identity",
            });
        }
        if order.close_authority_ref.is_some() && order.close_activation_qty.is_none() {
            return Err(EconError::NotFound { what: "signed native close-position activation quantity" });
        }
        // Validate against the original execution prefixes before detaching
        // history. Application and Journal replay use this same staging step.
        if self.ordinary_simulated_spot(order) {
            let base = self.instrument_base(&order.instrument)
                .ok_or(EconError::NotFound { what: "simulated Spot instrument" })?;
            crate::simulation::verify_spot_amounts(order, report, &self.config, base)?;
        }
        let history = std::mem::take(&mut order.fills);
        let mut staged = order.clone();
        order.fills = history;
        staged.apply_report_counting_fee(report, report.fee_asset == self.config.quote)?;
        Ok(staged)
    }

    fn apply_non_fill_report(&mut self, order: &mut OrderEntry, report: &VenueReport) -> Result<bool> {
        if report.kind == VenueReportKind::Accepted && report.provenance == crate::oms::RECOVERED_PARTIAL_OPEN
            && self.pending_fills.values().any(|(id, _, _)| *id == order.id) {
            return Err(EconError::Conflict { what: "partial OPEN conflicts with a pending execution" });
        }
        if order.perp_estimate.is_none() || order.native_order.as_ref().is_none_or(|terms| terms.price_match.is_none())
            || report.kind != VenueReportKind::Accepted
            || !report.price.is_positive() || !order.is_open()
        {
            return order.apply_report(report);
        }
        let mut staged = order.clone();
        if !staged.apply_report(report)? { return Ok(false); }
        if staged.confirmed_working_price == Some(report.price) {
            if order.state == staged.state { return Ok(false); }
            *order = staged;
            return Ok(true);
        }
        if staged.confirmed_working_price.is_some() {
            return Err(EconError::Conflict { what: "conflicting native working price for one order" });
        }
        staged.confirmed_working_price = Some(report.price);
        let (mut ledger, lots) = self.ledger.stage_fill(&order.strategy, &self.config.base, &self.config.quote, &self.config.quote, None, Cash::ZERO)?;
        Self::revalue_estimated_reserve(&mut ledger, &mut staged, &self.config.quote, self.perp_params, self.config.fee_bps)?;
        self.ledger.commit_fill(&order.strategy, ledger, lots);
        self.settle_shared_quote(&order.strategy)?;
        *order = staged;
        Ok(true)
    }

    fn revalue_estimated_reserve(ledger: &mut DomainLedger, order: &mut OrderEntry, quote: &AssetId,
        margin: PerpMarginParams, fee: crate::fixed::Bps) -> Result<()> {
        let Some(price) = order.confirmed_working_price.or_else(|| order.perp_estimate.as_ref().map(|estimate| estimate.price)) else {
            return Ok(());
        };
        let qty = order.outstanding_qty()?;
        let requirement = margin.initial_margin(price, qty)?
            .checked_add(price.mul_qty_ceil(cash_to_qty(qty)?)?.fee_ceil(fee)?)?;
        let assets = &mut ledger.strategy_mut(&order.strategy)?.assets;
        if order.reserved_cash > requirement {
            let excess = order.reserved_cash.checked_sub(requirement)?;
            assets.release(quote, excess)?;
            order.reserved_cash = requirement;
        } else if order.reserved_cash < requirement {
            let additional = requirement.checked_sub(order.reserved_cash)?.min(assets.balance(quote).free);
            assets.reserve(quote, additional)?;
            order.reserved_cash = order.reserved_cash.checked_add(additional)?;
        }
        order.estimated_reserve_shortfall = requirement.checked_sub(order.reserved_cash)?;
        Ok(())
    }

    /// All fallible work, including a terminal release, occurs in the touched write set.
    /// Recovery also checks the recorded payload before publishing these same changes.
    fn post_fill(
        &mut self,
        order: &mut OrderEntry,
        mut staged: OrderEntry,
        report: &VenueReport,
        key: Digest,
        fold_terminal: bool,
        expected: Option<&Json>,
        new_dispute: bool,
        defer_quote_fee: bool,
    ) -> Result<(Json, Option<Cash>)> {
        let product = self.profile.posting_product(order.product, staged.product)?;
        if let Some((_, _, stamp)) = self.pending_fills.get(&key) {
            if let Some(ns) = stamp.order_transaction_ns {
                let fill = staged.fills.last_mut().ok_or(EconError::NotFound { what: "staged spot execution" })?;
                fill.order_transaction_ns = Some(ns);
            }
        }
        let base = self
            .instrument_base(&staged.instrument)
            .ok_or(EconError::NotFound {
                what: "fill instrument",
            })?
            .clone();
        // Old posted events are immutable. A new out-of-order buy names
        // the following lot, and replay must independently prove that anchor.
        let insertion = if self.live_spot_payments() && report.gross_quote.is_some()
        {
            self.spot_fifo_insertion(order, report, &base)?
        } else if self.live_claims() {
            self.claim_fifo_insertion(order, key, report, &base, expected.is_some())?
        } else { None };
        let sale_qty = if product != Product::Perpetual && staged.side == Side::Sell {
            Cash::from(report.qty).checked_add(if report.fee_asset == base {
                report.fee
            } else {
                Cash::ZERO
            })?
        } else {
            Cash::ZERO
        };
        let third = match &self.config.descriptor.spot_fees {
            SpotFeePolicy::Third { asset, .. } => Some(asset),
            _ => None,
        };
        if third.is_some_and(|asset| {
            self.ledger
                .strategy(&order.strategy)
                .is_some_and(|book| book.lots_for(asset).next().is_some())
        }) {
            return Err(EconError::Unsupported(
                "third-asset fee inventory requires an approved valuation basis",
            ));
        }
        if let SpotFeePolicy::Third {
            asset,
            max_per_order,
        } = &self.config.descriptor.spot_fees
        {
            if &report.fee_asset == asset {
                let total_fee = order
                    .fills
                    .iter()
                    .filter(|f| &f.fee_asset == asset)
                    .try_fold(report.fee, |total, fill| total.checked_add(fill.fee))?;
                if total_fee > *max_per_order {
                    return Err(EconError::LimitExceeded {
                        rule: "third_asset_fee_bound",
                        limit: max_per_order.to_canonical(),
                        observed: total_fee.to_canonical(),
                    });
                }
            }
        }
        let (mut ledger, lots) = self.ledger.stage_fill(
            &order.strategy,
            &base,
            &self.config.quote,
            &report.fee_asset,
            third,
            sale_qty,
        )?;
        let mut perp = if product == Product::Perpetual {
            self.perp.stage_position(&order.strategy, &order.instrument, order.perp_position_side()?)
        } else {
            PerpLedger::new()
        };
        if expected.is_some_and(|row| row.get("economic_fill_id").is_none()) {
            return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: missing economic fill identity"));
        }
        let settlement = match product {
            Product::Perpetual => self.settle_new_perp_fill(&mut ledger, &mut perp, &mut staged, report)?,
            // Both existing fully funded products use FIFO. Claim-specific
            // identity, budget, quote and redemption checks remain mandatory.
            Product::Spot | Product::PredictionClaim =>
                self.settle_new_fill(&mut ledger, &mut staged, report, key)?,
        };
        let revolving = if self.desk_source_active() {
            // The staged book contains only touched lots. A sale leaves no
            // inventory iff every original lot was touched and none remain.
            let flat_after_sale = staged.side == Side::Sell
                && self.ledger.strategy(&staged.strategy).is_some_and(|b| b.lots.len() == lots.len())
                && ledger.strategy(&staged.strategy).is_some_and(|b| b.lots.is_empty());
            self.stage_revolving_fill(&staged, settlement, flat_after_sale)?
        } else { None };
        let mut position_epoch = None;
        if product == Product::Perpetual {
            let side = staged.perp_position_side()?;
            let prior = self.perp.position_on(&staged.strategy, &staged.instrument, side);
            if let Some(position) = perp.position_mut(&staged.strategy, &staged.instrument, side) {
                let estimate_policy = self.perp_execution_policies.iter().any(|policy|
                    policy.strategy == staged.strategy && (policy.instrument == staged.instrument || staged.strategy.as_str()=="desk-tickets" && self.personal_markets.contains_key(&staged.instrument)) && policy.estimate_opening);
                let preserve_epoch = expected.map_or(estimate_policy || position.position_epoch > 0,
                    |recorded| recorded.get("perp_estimate_epoch").is_some());
                if preserve_epoch && !position.is_flat()
                    && prior.is_none_or(|p| p.is_flat() || p.is_long() != position.is_long())
                {
                    position.position_epoch = position.position_epoch.checked_add(1).ok_or(EconError::Overflow("estimated position epoch"))?;
                }
                if preserve_epoch { position_epoch = Some(position.position_epoch); }
                if staged.perp_estimate.is_some() { staged.estimated_position_epoch = Some(position.position_epoch); }
            }
        }
        if staged.perp_estimate.is_some() && staged.is_open() {
            Self::revalue_estimated_reserve(&mut ledger, &mut staged, &self.config.quote, self.perp_params, self.config.fee_bps)?;
        }
        let mut payload = self.fill_event_payload(&staged, report, key, settlement)?;
        let deferred = if defer_quote_fee {
            if self.capital.allocation_for_strategy(&order.strategy).is_some() || self.desk_source_active()
                || order.state.is_terminal() || staged.state != OrderState::Filled || !staged.terminal_fills_complete()
                || self.pending_fills.values().any(|(id, _, _)| id == &order.id)
                || self.terminal_disputed(&order.id) || new_dispute || fold_terminal {
                return Err(EconError::Conflict { what: "unverified pending PAPER fee order" });
            }
            let entry = self.prepare_quote_hold(order, report)?;
            // Transfer the remaining estimate to this native fill, leaving
            // the asset reservation intact across terminal release.
            staged.consumed_reservation(entry.held)?;
            let detail = payload.get("settlement").expect("fill settlement").clone()
                .set("fee_status", Json::str("PENDING_QUOTE_V1"));
            payload = payload.set("settlement", detail).set(paper_quote_fee::HOLD, entry.anchor());
            Some(entry)
        } else { None };
        if let Some((_, anchor)) = insertion {
            let name = if self.live_claims() { "claim_fifo_before_v1" } else { "spot_fifo_before_v1" };
            payload = payload.set(name, Json::str(anchor.hex()));
        }
        if let Some(epoch) = position_epoch {
            payload = payload.set("perp_estimate_epoch", Json::int(epoch as i64));
        }
        payload = payload.set("economic_fill_id", self.scoped_fill_id(&staged.instrument, report.native_trade_id.as_deref().unwrap()));
        let suspense = if let Some(original) = self.account_observations.unclaimed.get(&key) {
            if !account_observations::compatible(original, &self.report_observation(report, Some(order.side))) {
                return Err(EconError::Conflict { what: "claim differs from original external fill" });
            }
            payload = payload.set("suspense_claim", Json::str(Digest::of_json(original).hex()));
            Some(self.suspense_update(Some(original), None)?)
        } else { None };
        let asset = self.reservation_asset(order);
        let mut released = None;
        if (fold_terminal || expected.is_none())
            && !new_dispute && !self.terminal_disputed(&order.id)
            && staged.state.is_terminal()
            && staged.terminal_fills_complete()
            && !self.pending_fills.iter().any(|(k,(id,_,_))| *id == order.id && *k != key)
        {
            Self::release_fee_reserve(&self.config.descriptor.spot_fees, &mut ledger, &mut staged)?;
            let amount = staged.release_remaining()?;
            if amount.is_positive() {
                ledger
                    .strategy_mut(&order.strategy)?
                    .assets
                    .release(&asset, amount)?;
            }
            if fold_terminal
                || ledger
                    .strategy_mut(&order.strategy)?
                    .assets
                    .has_settlement_due()
            {
                payload = payload.set("terminal_release", Json::str(amount.to_canonical()));
            }
            released = Some(amount);
        }
        let due = ledger
            .strategy_mut(&order.strategy)?
            .assets
            .balance(&asset)
            .settlement_due;
        // The fill follows the transfer in the same durable prefix. Replay
        // has already released its credit. Record that prefix's liability,
        // keeping the in-memory hold and any local shortfall until exact ACK.
        let due = if due.is_positive() && asset == self.config.quote {
            let held = self.capital.pending.as_ref().and_then(|p| p.credits.get(&order.strategy))
                .copied().unwrap_or_default();
            due.checked_sub(held.min(due))?
        } else { due };
        // A confirmed execution may report a fee beyond the original estimate.
        // Only the actual unpaid quote delta can draw on settled shared funds.
        // Preserve the shortfall if scope or funding is insufficient.
        let mut shared_draw = None;
        if due.is_positive() && asset == self.config.quote && self.capital.pending.is_none()
            && expected.is_none_or(|p| p.get("shared_settlement_quote").is_some()) {
            let free = self.ledger.strategy(&order.strategy).ok_or(EconError::NotFound {
                what: "settlement strategy",
            })?.assets.balance(&asset).free;
            let target = free.checked_add(due)?;
            if self.spendable_cash(&order.strategy)? >= target {
                ledger.strategy_mut(&order.strategy)?.assets.credit_free(&asset, due)?;
                payload = payload.set("shared_settlement_quote", Json::str(due.to_canonical()));
                let sources = self.shared_draw(&order.strategy, target, expected)?;
                payload = Self::draw_payload(payload, &sources);
                shared_draw = Some(sources);
            }
        }
        if due.is_positive() && shared_draw.is_none() {
            payload = payload
                .set("settlement_due_asset", Json::str(asset.as_str()))
                .set("settlement_due_after", Json::str(due.to_canonical()));
        }
        if expected.is_some_and(|recorded| !payload_matches(recorded, &payload)) {
            return Err(EconError::Conflict {
                what: "replayed fill settlement mismatch",
            });
        }
        if let Some(sources) = shared_draw {
            // commit_fill replaces the recipient's quote balance with the
            // already settled staged value. Donors and the net flow persist.
            self.move_shared_quote(&order.strategy, sources)?;
        }
        if let Some((id, counters)) = revolving {
            self.capital.allocations.get_mut(&id).expect("staged book").revolving = Some(counters);
        }
        self.ledger.commit_fill(&order.strategy, ledger, lots);
        self.settle_shared_quote(&order.strategy)?;
        if let Some((index, _)) = insertion {
            // The prepared purchase appended exactly one lot. Moving it
            // changes neither inventory totals nor the managed cost basis.
            let book = self.ledger.strategy_mut(&order.strategy).expect("committed fill book");
            book.lots[index..].rotate_right(1);
        }
        self.refresh_position_inventory(&order.strategy, &base);
        if product == Product::Perpetual {
            self.perp.commit_position(&order.strategy, perp);
        }
        order.fills.append(&mut staged.fills);
        std::mem::swap(&mut order.fills, &mut staged.fills);
        *order = staged;
        if let Some(entry) = deferred { self.paper_fees.insert(entry); }
        self.fill_index.insert(key, order.id);
        if self.live_spot_payments() {
            self.posted_spot.observe(order, order.fills.last().expect("posted fill"));
        } else if self.live_claims() {
            self.posted_claims.observe(order, key, order.fills.last().expect("posted claim fill"));
        }
        if let Some(balances) = suspense {
            self.ledger.commit_suspense(balances);
            self.account_observations.remove_unclaimed(key);
        }
        if self.pending_fills.remove(&key).is_some(){
            if let Some(n)=self.pending_instruments.get_mut(&order.instrument){*n-=1;if *n==0{self.pending_instruments.remove(&order.instrument);}}
        }
        if released.is_some() {
            self.behavior.release_order(order.id);
        }
        Ok((payload, released))
    }

    /// Apply the exact economic settlement of a freshly installed fill.
    ///
    /// This is the single shared implementation used by the live report path and by
    /// durable event replay, so replay can never diverge from live state transitions.
    fn settle_new_fill(
        &self,
        ledger: &mut DomainLedger,
        order: &mut OrderEntry,
        report: &VenueReport,
        composite: Digest,
    ) -> Result<AppliedFillSettlement> {
        if report.fee.is_negative() {
            return Err(EconError::InvalidInput("negative venue fee".into()));
        }
        let base = self
            .instrument_base(&order.instrument)
            .ok_or(EconError::NotFound {
                what: "fill instrument",
            })?
            .clone();
        let quote_fee = if report.fee_asset == self.config.quote {
            report.fee
        } else {
            Cash::ZERO
        };
        let base_fee = if report.fee_asset == base {
            report.fee
        } else {
            Cash::ZERO
        };
        if quote_fee.is_zero() && report.fee.is_positive() {
            let book = ledger.strategy_mut(&order.strategy)?;
            if base_fee.is_zero() {
                match &self.config.descriptor.spot_fees {
                    SpotFeePolicy::Third { asset, .. } if asset == &report.fee_asset => {
                        let held = report.fee.min(order.reserved_fee);
                        book.assets.consume_reserved(asset, held)?;
                        order.reserved_fee = order.reserved_fee.checked_sub(held)?;
                        book.assets
                            .debit_free(asset, report.fee.checked_sub(held)?)?;
                    }
                    _ => return Err(EconError::Unsupported("unconfigured third-asset fee")),
                }
            }
            let total = book
                .non_quote_fees
                .entry(report.fee_asset.clone())
                .or_default();
            *total = total.checked_add(report.fee)?;
        }
        let needs_native_principal = order.buy_budget.is_some()
            || order.native_order.as_ref().is_some_and(|terms| terms.sor == Some(true))
            || self.config.descriptor.mode.requires_native_consideration(order.product);
        let principal=match report.gross_quote {
            Some(p) if p.is_positive() && (order.product == Product::PredictionClaim
                || needs_native_principal || self.ordinary_simulated_spot(order)) => p,
            Some(_)=>return Err(EconError::InvalidInput("invalid authoritative quote amount for product".into())),
            None if needs_native_principal =>
                return Err(EconError::NotFound{what:"finalized native consideration"}),
            None=>match order.side {Side::Buy=>report.price.mul_qty_ceil(report.qty)?,Side::Sell=>report.price.mul_qty_floor(report.qty)?},
        };
        if order.product==Product::PredictionClaim && report.fee_asset!=self.config.quote {return Err(EconError::InvalidInput("unrecognized claim fee asset".into()));}
        if self.orders.exposure.is_some() && order.product==Product::Spot && order.side==Side::Buy
            && order.buy_budget.is_none() && order.native_order.as_ref().is_some_and(|terms| terms.quote_notional_limit.is_some() || terms.exchange_order_count()>1) {
            order.spent_principal=order.spent_principal.checked_add(principal)?;
        }
        let need=principal.checked_add(quote_fee)?;
        match order.side {
            Side::Buy => {
                // A verifiable late fill after a terminal release is settled from
                // the strategy's free balance: real facts are never rejected.
                if order.reserved_cash < need {
                    let short = need.checked_sub(order.reserved_cash)?;
                    let book = ledger.strategy_mut(&order.strategy)?;
                    book.assets.cover_observed_fill(&self.config.quote, short)?;
                    order.reserved_cash = order.reserved_cash.checked_add(short)?;
                }
                order.consumed_reservation(need)?;
                let delivered = Cash::from(report.qty).checked_sub(base_fee)?;
                if !delivered.is_positive() {
                    return Err(EconError::InvalidInput(
                        "base fee consumes entire purchase".into(),
                    ));
                }
                let settlement = ledger.settle_buy_net(
                    &order.strategy,
                    &base,
                    &self.config.quote,
                    Cash::from(report.qty),
                    delivered,
                    principal,
                    quote_fee,
                    need,
                    report.time.ticks_ns,
                    Some(composite),
                )?;
                Ok(AppliedFillSettlement::Spot(settlement))
            }
            Side::Sell => {
                let qty = Cash::from(report.qty).checked_add(base_fee)?;
                if order.reserved_qty < qty {
                    let short = qty.checked_sub(order.reserved_qty)?;
                    let book = ledger.strategy_mut(&order.strategy)?;
                    book.assets.cover_observed_fill(&base, short)?;
                    order.reserved_qty = order.reserved_qty.checked_add(short)?;
                }
                order.consumed_reservation(qty)?;
                let settlement = ledger.settle_sell_net(
                    &order.strategy,
                    &base,
                    &self.config.quote,
                    Cash::from(report.qty),
                    qty,
                    principal,
                    quote_fee,
                    qty,
                    report.time.ticks_ns,
                    Some(composite),
                )?;
                Ok(AppliedFillSettlement::Spot(settlement))
            }
        }
    }

    /// Perpetual fill settlement: independent margin/position path, quote-only cash.
    fn settle_new_perp_fill(
        &self,
        ledger: &mut DomainLedger,
        perp: &mut PerpLedger,
        order: &mut OrderEntry,
        report: &VenueReport,
    ) -> Result<AppliedFillSettlement> {
        if report.fee.is_positive() && report.fee_asset != self.config.quote {
            return Err(EconError::Unsupported(
                "non-quote perpetual fee requires reconciliation",
            ));
        }
        let strategy = order.strategy.clone();
        let instrument = order.instrument.clone();
        let signed = perp.signed_qty(&strategy, &instrument);
        let increases = signed.is_zero() || (signed.is_positive() == (order.side == Side::Buy));
        let fee_only_reservation = if increases
            && !order.reduce_only
            && order.reserved_cash
                <= order
                    .price
                    .mul_qty_ceil(cash_to_qty(order.qty)?)?
                    .fee_ceil(self.config.fee_bps)?
        {
            self.decisions
                .values()
                .flat_map(|d| &d.receipt.order_refs)
                .find(|r| r.logical_order_id == order.id)
                .is_some_and(|r| {
                    r.price
                        .mul_qty_ceil(r.qty)
                        .and_then(|n| n.fee_ceil(self.config.fee_bps))
                        .is_ok_and(|fee| r.reserved_cash <= fee)
                })
        } else {
            false
        };
        let position_side = order.perp_position_side()?;
        if order.reduce_only || fee_only_reservation {
            perp.check_order_on(
                &strategy,
                &instrument,
                position_side,
                order.side,
                Cash::from(report.qty),
                true,
                false,
            )?;
        }
        let perp_settlement = perp.settle_fill_on(
            &strategy,
            &instrument,
            position_side,
            self.perp_params,
            order.side,
            Cash::from(report.qty),
            report.price,
            report.fee,
            report.time.ticks_ns,
        )?;
        let consumed = perp_settlement
            .margin_added
            .checked_add(perp_settlement.fee)?;
        if order.reserved_cash < consumed {
            let short = consumed.checked_sub(order.reserved_cash)?;
            let book = ledger.strategy_mut(&strategy)?;
            book.assets.cover_observed_fill(&self.config.quote, short)?;
            order.reserved_cash = order.reserved_cash.checked_add(short)?;
        }
        order.reserved_cash = order.reserved_cash.checked_sub(consumed)?;
        let notional = report.price.mul_qty_floor(report.qty)?;
        let book = ledger.strategy_mut(&strategy)?;
        book.assets.consume_reserved(&self.config.quote, consumed)?;
        book.fees_paid = book.fees_paid.checked_add(perp_settlement.fee)?;
        let credit = perp_settlement
            .margin_released
            .checked_add(perp_settlement.realized_pnl)?;
        if credit.is_positive() {
            book.assets.credit_free(&self.config.quote, credit)?;
        } else if credit.is_negative() {
            let loss = credit.checked_neg()?;
            book.assets.cover_observed_fill(&self.config.quote, loss)?;
            book.assets.consume_reserved(&self.config.quote, loss)?;
        }
        match order.side {
            Side::Buy => {
                book.lifetime_bought = book.lifetime_bought.checked_add(notional)?;
            }
            Side::Sell => {
                book.lifetime_sold = book.lifetime_sold.checked_add(notional)?;
            }
        }
        Ok(AppliedFillSettlement::Perp(perp_settlement))
    }

    fn fill_event_payload(
        &self,
        order: &OrderEntry,
        report: &VenueReport,
        composite: Digest,
        settlement: AppliedFillSettlement,
    ) -> Result<Json> {
        let payload = Json::object()
            .set("client_order_id", Json::str(order.client_order_id.as_str()))
            .set(
                "native_trade_id",
                Json::str(report.native_trade_id.clone().unwrap_or_default()),
            )
            .set("qty", Json::str(report.qty.to_canonical()))
            .set("price", Json::str(report.price.to_canonical()))
            .set("fee", Json::str(report.fee.to_canonical()))
            .set("kind", Json::str(report.kind.as_str()))
            .set("product", Json::str(order.product.as_str()))
            .set("fill_ref", Json::str(composite.hex()))
            .set("report", report.to_json());
        let payload = if report.fee_asset == self.config.quote || report.fee.is_zero() {
            payload
        } else {
            payload.set("fee_asset", Json::str(report.fee_asset.as_str()))
        };
        Ok(match settlement {
            AppliedFillSettlement::Spot(settlement) => {
                payload.set("settlement", settlement.to_json())
            }
            AppliedFillSettlement::Perp(settlement) => {
                payload.set("perp_settlement", settlement.to_json())
            }
        })
    }

    fn terminal_event_payload(&self, order: &OrderEntry, released: Cash, report: &VenueReport) -> Json {
        Json::object()
            .set("state", Json::str(order.state.as_str()))
            .set("filled_qty", Json::str(order.filled_qty.to_canonical()))
            .set("released", Json::str(released.to_canonical()))
            .set("product", Json::str(order.product.as_str()))
            .set("report", report.to_json())
    }

    /// Payload for a non-fill non-terminal report (ack / unknown).
    fn acknowledgment_event_payload(&self, order: &OrderEntry, report: &VenueReport) -> Json {
        let payload = Json::object()
            .set("report", report.to_json())
            .set("state", Json::str(order.state.as_str()))
            .set("venue_order_id", Json::str(report.venue_order_id.clone()));
        if report.kind == VenueReportKind::Accepted
            && order.perp_estimate.is_some()
            && order.confirmed_working_price == Some(report.price)
        {
            payload.set("perp_remaining_estimated_qty", Json::str(order.remaining_qty().to_canonical()))
                .set("perp_estimated_reserve_after", Json::str(order.reserved_cash.to_canonical()))
                .set("perp_estimated_reserve_shortfall", Json::str(order.estimated_reserve_shortfall.to_canonical()))
        } else {
            payload
        }
    }

    fn decode_pending(
        &self,
        id: Option<LogicalOrderId>,
        payload: &Json,
    ) -> Result<(LogicalOrderId, Digest, VenueReport)> {
        let report = VenueReport::from_json(payload.get("report").ok_or(EconError::NotFound {
            what: "pending report",
        })?)?;
        self.validate_claim_proof(&report)?;
        let key = Self::fill_key(&report)?;
        let order = id
            .and_then(|id| self.orders.get(&id))
            .ok_or(EconError::NotFound {
                what: "pending order",
            })?;
        if order.client_order_id.as_str() != report.client_order_id
            || report.account != self.config.descriptor.account
            || order.venue != report.venue
            || order.instrument != report.instrument
            || self.fill_index.contains_key(&key)
            || !matches!(
                report.kind,
                VenueReportKind::PartiallyFilled | VenueReportKind::Filled
            )
        {
            return Err(EconError::Conflict {
                what: "invalid pending fill",
            });
        }
        Ok((order.id, key, report))
    }

    /// Reconcile against an independent venue observation. Never fabricates orders.
    pub fn reconcile(
        &mut self,
        observed: &ObservedVenueState,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<ReconcileReport> {
        self.check_open_spot_fifo(logical, mono);
        let mut report = ReconcileReport {
            can_send: false,
            installed_fills: Vec::new(),
            unresolved_fills: Vec::new(),
            unknown_open_orders: Vec::new(),
            unattributable_trades: Vec::new(),
        };
        // Reuse the original venue report, including its identity and fee evidence.
        // An independent tape can disagree with a still-unposted observation.
        // Check it before the retry, while both OMS and assets are untouched.
        let mut disputed = std::collections::BTreeSet::new();
        // Validate the entire tape before posting. A pending FULL report can
        // arrive before an earlier trade on another order. Settle matched
        // payments in tape order, including a restart after FILL_PENDING_QUOTE.
        let mut consideration = std::collections::BTreeMap::<Digest, &VenueTrade>::new();
        let live_spot = self.config.descriptor.mode == Mode::Live
            && self.config.descriptor.product == Product::Spot;
        let claims = self.live_claims();
        if !self.pending_fills.is_empty() {
            for trade in &observed.trades {
                let symbol = trade.instrument.as_ref().or_else(|| {
                    self.order_by_client_id(&trade.client_order_id).map(|order| &order.instrument)
                }).unwrap_or(&self.config.descriptor.instrument);
                let key = crate::ids::NativeFillKey {
                    venue: self.config.descriptor.venue.clone(),
                    account: self.config.descriptor.account.clone(),
                    instrument: symbol.clone(),
                    native_trade_id: trade.native_trade_id.clone(),
                }.digest();
                let Some((owner, original, _)) = self.pending_fills.get(&key) else { continue };
                let fee_matches = match &trade.fee_asset {
                    Some(asset) => *asset == original.fee_asset,
                    None => trade.fee.is_zero() || (self.config.descriptor.spot_fees == SpotFeePolicy::Quote
                        && original.fee_asset == self.config.quote),
                };
                let prior = consideration.get(&key).copied();
                let prior_amount = original.gross_quote.or_else(|| prior.and_then(|t| t.gross_quote));
                let conflicting_amount = (live_spot || claims) && trade.gross_quote.is_some_and(|amount|
                    !amount.is_positive() || prior_amount.is_some_and(|known| known != amount));
                let simulated_mismatch = self.orders.get(owner).is_some_and(|order|
                    self.ordinary_simulated_spot(order) && original.gross_quote != trade.gross_quote);
                if conflicting_amount || simulated_mismatch || trade.claim_position != original.claim_position
                    || trade.client_order_id != original.client_order_id
                    || trade.venue_order_id != original.venue_order_id
                    || trade.qty != original.qty || trade.price != original.price
                    || trade.fee != original.fee || !fee_matches
                    || self.order(owner).is_none_or(|order| order.side != trade.side)
                    || (trade.instrument.is_none() && !self.additional_spot_bases.is_empty())
                {
                    disputed.insert(key);
                    let original_fact = match prior {
                        Some(first) if conflicting_amount => self.trade_observation(first),
                        _ => self.report_observation(original, self.order(owner).map(|o| o.side)),
                    };
                    self.record_fill_conflict(key, Some(*owner), original_fact, self.trade_observation(trade), logical, mono);
                } else if (live_spot || claims) && trade.gross_quote.is_some()
                    && trade.instrument.is_some() && trade.fee_asset.is_some()
                {
                    consideration.entry(key).or_insert(trade);
                }
            }
        }
        let mut pending: Vec<_> = self
            .pending_fills
            .iter()
            .map(|(key, (_, r, stamp))| (stamp.sequence, *key, r.clone()))
            .collect();
        pending.sort_by_key(|(seq, _, _)| *seq);
        let mut paid = Vec::new();
        let mut pending_claims = Vec::new();
        for (_, key, original) in pending {
            if consideration.contains_key(&key) && !disputed.contains(&key)
                && !self.account_observations.disputed_fill(key) {
                continue;
            }
            if claims && original.claim_position.is_some() && original.gross_quote.is_some()
                && !disputed.contains(&key) && !self.account_observations.disputed_fill(key)
            {
                pending_claims.push(original);
                continue;
            }
            if self.live_spot_payments() && original.gross_quote.is_some()
                && !disputed.contains(&key) && !self.account_observations.disputed_fill(key)
            {
                paid.push(original);
                continue;
            }
            let id = original
                .native_trade_id
                .clone()
                .expect("validated pending fill");
            if !disputed.contains(&key) && !self.account_observations.disputed_fill(key)
                && self.apply_report_once(&original, logical, mono).is_ok() {
                report.installed_fills.push(id);
            } else {
                report.unresolved_fills.push(id);
            }
        }
        let retained = self.unclaimed_trades()?;
        spot_pending::sort_payments(&mut paid);
        let mut tape = observed.trades.iter().chain(retained.iter()).map(claim_fifo::Row::Trade);
        let mut ordered = Vec::new();
        if claims {
            ordered.extend(tape.by_ref());
            ordered.extend(pending_claims.iter().map(claim_fifo::Row::Pending));
            ordered.sort_by_key(claim_fifo::Row::key);
            self.quarantine_claim_page(&mut ordered, logical, mono)?;
        }
        for row in ordered.into_iter().chain(tape) {
            let trade = match row {
                claim_fifo::Row::Trade(trade) => trade,
                claim_fifo::Row::Pending(original) => {
                    let id = original.native_trade_id.clone().expect("validated pending fill");
                    if self.apply_report_once(original, logical, mono).is_ok() {
                        report.installed_fills.push(id);
                    } else {
                        report.unresolved_fills.push(id);
                    }
                    continue;
                }
            };
            if !paid.is_empty() {
                self.retry_paid_before(&mut paid, Some(trade), &mut report, logical, mono);
            }
            if trade.instrument.as_ref().is_none_or(|instrument| self.instrument_base(instrument).is_some()) {
                self.ensure_historical_client(&trade.client_order_id, logical, mono)?;
            }
            let composite = crate::ids::NativeFillKey {
                venue: self.config.descriptor.venue.clone(),
                account: self.config.descriptor.account.clone(),
                instrument: match self.order_by_client_id(&trade.client_order_id) {
                    Some(order)
                        if trade
                            .instrument
                            .as_ref()
                            .map_or(self.additional_spot_bases.is_empty(), |symbol| {
                                symbol == &order.instrument
                            }) =>
                    {
                        order.instrument.clone()
                    }
                    Some(_) => {
                        self.observe_unclaimed(self.trade_observation(trade), logical, mono)?;
                        report.unresolved_fills.push(trade.native_trade_id.clone());
                        continue;
                    }
                    None => {
                        self.observe_unclaimed(self.trade_observation(trade), logical, mono)?;
                        continue;
                    }
                },
                native_trade_id: trade.native_trade_id.clone(),
            }
            .digest();
            let fee_asset = match &trade.fee_asset {
                Some(asset) => asset.clone(),
                // Legacy controlled venue tapes encoded quote-only fees.
                None if self.config.descriptor.spot_fees == SpotFeePolicy::Quote
                    || trade.fee.is_zero() =>
                {
                    self.config.quote.clone()
                }
                // An exact redelivery can omit the currency the account witness
                // later supplied. Reuse it only to compare an installed Spot
                // fill. The full identity and economic checks below still apply.
                None if self.fill_index.contains_key(&composite)
                    && trade.instrument.is_some()
                    && self.config.descriptor.product == Product::Spot =>
                {
                    let installed = self.fill_index.get(&composite)
                        .and_then(|owner| self.orders.get(owner))
                        .and_then(|order| order.has_fill(&trade.native_trade_id))
                        .filter(|fill| fill.gross_quote == trade.gross_quote && fill.at_ns == trade.at_ns);
                    let Some(fill) = installed else {
                        self.observe_unclaimed(self.trade_observation(trade), logical, mono)?;
                        report.unresolved_fills.push(trade.native_trade_id.clone());
                        continue;
                    };
                    fill.fee_asset.clone()
                }
                None => {
                    self.observe_unclaimed(self.trade_observation(trade), logical, mono)?;
                    report.unresolved_fills.push(trade.native_trade_id.clone());
                    continue;
                }
            };
            if self.pending_fills.contains_key(&composite) {
                if disputed.contains(&composite) || self.account_observations.disputed_fill(composite)
                    || consideration.get(&composite).copied() != Some(trade) {
                    continue;
                }
                // Retry only the first complete row. apply_report merges the
                // payment into the original report. The tape occurrence below
                // is separate from both FULL and authenticated myTrades times.
                consideration.remove(&composite);
            }
            if let Some(owner) = self.fill_index.get(&composite) {
                let matches = self.orders.get(owner).is_some_and(|order| {
                    order.client_order_id.as_str() == trade.client_order_id
                        && order.side == trade.side
                        && order.has_fill(&trade.native_trade_id).is_some_and(|fill| {
                            fill.venue_order_id == trade.venue_order_id
                                // A later receipt can locate a legacy posted trade without
                                // changing its immutable FIFO position or its economics.
                                && (fill.claim_position == trade.claim_position
                                    || (self.live_claims() && fill.claim_position.is_none()
                                        && trade.claim_position.is_some_and(|p| p.validate(&trade.native_trade_id).is_ok())
                                        && trade.instrument.as_ref() == Some(&order.instrument)
                                        && trade.fee_asset.as_ref() == Some(&fill.fee_asset)
                                        && fill.gross_quote.is_some() && fill.gross_quote == trade.gross_quote))
                                && fill.qty == Cash::from(trade.qty)
                                && fill.price == trade.price
                                && if self.ordinary_simulated_spot(order) {
                                    trade.gross_quote == fill.gross_quote
                                } else {
                                    trade.gross_quote.is_none_or(|q|fill.gross_quote==Some(q))
                                }
                                && fill.fee == trade.fee
                                && (fill.fee.is_zero() || fill.fee_asset == fee_asset)
                        })
                });
                if !matches {
                    let owner = *owner;
                    let original = self.installed_fill_observation(composite, &self.orders[&owner]);
                    self.record_fill_conflict(composite, Some(owner), original, self.trade_observation(trade), logical, mono);
                    report.unresolved_fills.push(trade.native_trade_id.clone());
                }
                continue;
            }
            let Some(order_id) = self.client_index.get(&trade.client_order_id).copied() else {
                report
                    .unattributable_trades
                    .push(trade.native_trade_id.clone());
                continue;
            };
            let Some(order) = self.orders.get(&order_id) else {
                report
                    .unattributable_trades
                    .push(trade.native_trade_id.clone());
                continue;
            };
            // A newly allocated client ordinal can collide with an orphan from a
            // missing prefix. Only an independent native order binding can transfer it.
            if self.account_observations.unclaimed.contains_key(&composite)
                && order.venue_order_id.as_deref()!=Some(trade.venue_order_id.as_str()) {
                continue;
            }
            if order.side != trade.side
                || order
                    .venue_order_id
                    .as_ref()
                    .is_some_and(|id| id != &trade.venue_order_id)
            {
                let configured = Json::object().set("order", order.to_state_json());
                self.record_fill_conflict(composite, Some(order_id), configured, self.trade_observation(trade), logical, mono);
                report.unresolved_fills.push(trade.native_trade_id.clone());
                continue;
            }
            let venue_order_id = order
                .venue_order_id
                .clone()
                .unwrap_or_else(|| trade.venue_order_id.clone());
            let synthetic = VenueReport {
                claim_position: trade.claim_position,
                gross_quote: trade.gross_quote,
                venue: self.config.descriptor.venue.clone(),
                account: self.config.descriptor.account.clone(),
                instrument: order.instrument.clone(),
                venue_order_id,
                client_order_id: trade.client_order_id.clone(),
                native_trade_id: Some(trade.native_trade_id.clone()),
                kind: VenueReportKind::PartiallyFilled,
                qty: trade.qty,
                price: trade.price,
                fee: trade.fee,
                fee_asset,
                time: LogicalTime::new(logical.timeline_id.clone(), trade.at_ns),
                provenance: "recovery-observed".into(),
            };
            if let Err(error) = self.apply_report_once(&synthetic, logical, mono) {
                // A later row can supply the missing cross-sequence time.
                // Retry paid observations in execution order after the page.
                if matches!(error, EconError::NotFound { what: spot_pending::WAITING }) {
                    if let Some((_, row, _)) = self.pending_fills.get(&composite) {
                        paid.push(row.clone());
                        continue;
                    }
                }
                if self.pending_fills.contains_key(&composite) || matches!(error, EconError::DuplicateConflict { .. }) {
                    report.unresolved_fills.push(trade.native_trade_id.clone());
                    continue;
                }
                return Err(error);
            }
            self.next_sequence();
            let event = self.issue_event(
                DomainEventType::RecoveryObserved,
                Json::object()
                    .set("native_trade_id", Json::str(trade.native_trade_id.clone()))
                    .set("qty", Json::str(trade.qty.to_canonical()))
                    .set("price", Json::str(trade.price.to_canonical()))
                    .set("economic_fill_id", self.scoped_fill_id(&synthetic.instrument, &trade.native_trade_id))
                    .set("source", Json::str("venue-account-trade-tape"))
                    .set("occurrence_ns", Json::int(trade.at_ns))
                    .set("observed_logical_ns", Json::int(logical.ticks_ns)) ,
                Some(order_id),
                None,
                Some(composite),
                None,
                logical,
                mono,
            );
            self.emit(event);
            report.installed_fills.push(trade.native_trade_id.clone());
        }
        spot_pending::sort_payments(&mut paid);
        self.retry_paid_before(&mut paid, None, &mut report, logical, mono);
        for client_id in &observed.open_client_order_ids {
            self.ensure_historical_client(client_id, logical, mono)?;
            match self.client_index.get(client_id) {
                Some(order_id) => match self.orders.get(order_id) {
                    Some(order) if order.is_open() => {}
                    _ => report.unknown_open_orders.push(client_id.clone()),
                },
                None => report.unknown_open_orders.push(client_id.clone()),
            }
        }
        self.add_account_liabilities(&mut report);
        report.can_send = !self.stopped
            && !self.has_unresolved_settlement()
            && report.unresolved_fills.is_empty()
            && report.unknown_open_orders.is_empty()
            && report.unattributable_trades.is_empty();
        Ok(report)
    }

    /// Exact economic integrity check used by recovery and joint acceptance.
    ///
    /// `expected_totals` are the externally verified settlement-asset totals of the
    /// `DomainLedger`. For a perpetual domain the ledger cash excludes posted position
    /// margin (tracked independently in `PerpLedger`); full account equity is
    /// `ledger total + perp.total_margin()`.
    pub fn check_integrity(&self, expected_totals: &std::collections::BTreeMap<AssetId, Cash>) -> Result<()> {
        self.ledger.check_conservation(expected_totals)?;
        self.ledger.check_invariants()?;
        self.perp.check_invariants()?;
        for order in self.orders.values() {
            if order.buy_budget.is_none() && order.filled_qty > order.close_activation_qty.unwrap_or(order.qty) {
                return Err(EconError::Conflict {
                    what: "order overfilled",
                });
            }
            if order.product != self.config.descriptor.product {
                return Err(EconError::Conflict {
                    what: "order product differs from domain product",
                });
            }
            if !self.ledger.strategies().any(|(id, _)| id == &order.strategy) {
                return Err(EconError::Conflict {
                    what: "order strategy book missing",
                });
            }
        }
        self.check_reservation_consistency()?;
        Ok(())
    }

    /// Every reserved balance has an order, redemption or unacknowledged capital credit.
    fn check_reservation_consistency(&self) -> Result<()> {
        self.validate_quote_book()?;
        let mut held = std::collections::BTreeMap::new();
        let mut redemptions = self.pending_redemption_reservations()?;
        if let Some((desk, asset, amount)) = self.capital.pending_position_credit() {
            held.insert((desk, asset.clone()), amount);
        }
        if let Some(pending) = &self.capital.pending {
            for (owner, amount) in &pending.credits {
                held.insert((owner, self.config.quote.clone()), *amount);
            }
        }
        for order in self.orders.values() {
            let mut add = |asset: &AssetId, amount: Cash| -> Result<()> {
                if amount.is_positive() {
                    let sum = held
                        .entry((&order.strategy, asset.clone()))
                        .or_insert(Cash::ZERO);
                    *sum = sum.checked_add(amount)?;
                }
                Ok(())
            };
            add(&self.config.quote, order.reserved_cash)?;
            add(
                self.instrument_base(&order.instrument)
                    .ok_or(EconError::NotFound {
                        what: "order instrument",
                    })?,
                order.reserved_qty,
            )?;
            if let SpotFeePolicy::Third { asset, .. } = &self.config.descriptor.spot_fees {
                add(asset, order.reserved_fee)?;
            } else if !order.reserved_fee.is_zero() {
                return Err(EconError::Conflict {
                    what: "orphan fee reserve",
                });
            }
        }
        for (owner, amount) in self.paper_fees.pending() {
            if amount.is_positive() {
                let total = held.entry((owner, self.config.quote.clone())).or_insert(Cash::ZERO);
                *total = total.checked_add(amount)?;
            }
        }
        // Both DECISION_ACCEPTED and an admitted PERSONAL_REQUEST_CHANGED reserve
        // assets before ORDER_INSTALLED creates the OMS row. Count only outstanding
        // installations. A completed order's original reserve is no longer held.
        let strategy_refs = self.decisions.values()
            .filter(|d| d.receipt.accepted_cursor > self.seq || d.receipt.order_refs.iter()
                .any(|r| self.pending_installs.contains(&r.logical_order_id)))
            .flat_map(|d| &d.receipt.order_refs);
        let personal_refs = (!self.pending_installs.is_empty())
            .then(|| self.personal_requests.values())
            .into_iter()
            .flatten()
            .filter_map(|request| request.approved.as_ref())
            .filter(|r| self.pending_installs.contains(&r.logical_order_id));
        for r in strategy_refs.chain(personal_refs) {
            if self.orders.contains_key(&r.logical_order_id) {
                continue;
            }
            let mut add = |asset: &AssetId, amount: Cash| -> Result<()> {
                if amount.is_positive() {
                    let sum = held
                        .entry((&r.strategy_instance, asset.clone()))
                        .or_insert(Cash::ZERO);
                    *sum = sum.checked_add(amount)?;
                }
                Ok(())
            };
            add(&self.config.quote, r.reserved_cash)?;
            add(
                self.instrument_base(&r.instrument)
                    .ok_or(EconError::NotFound {
                        what: "order reference instrument",
                    })?,
                Cash::from(r.reserved_qty),
            )?;
            if let SpotFeePolicy::Third { asset, .. } = &self.config.descriptor.spot_fees {
                add(asset, r.reserved_fee)?;
            }
        }
        for (id, book) in self.ledger.strategies() {
            for (asset, balance) in book.assets.assets() {
                let mut expected = held.remove(&(id, asset.clone())).unwrap_or_default();
                if !redemptions.is_empty() {
                    expected = expected.checked_add(redemptions.remove(&(id.clone(), asset.clone())).unwrap_or_default())?;
                }
                if balance.reserved != expected {
                    return Err(EconError::Conflict {
                        what: "asset reservation vs order obligations",
                    });
                }
            }
        }
        if !held.is_empty() || !redemptions.is_empty() {
            return Err(EconError::Conflict {
                what: "unfunded order reservation",
            });
        }
        Ok(())
    }

    /// Install opening balance through the management path (not a trading decision).
    pub fn install_balance(&mut self, asset: &AssetId, amount: Cash) -> Result<()> {
        self.ledger.install_unallocated(asset, amount)
    }

    pub fn allocate(&mut self, strategy: &StrategyId, asset: &AssetId, amount: Cash) -> Result<()> {
        if self.capital.allocation_for_strategy(strategy).is_some()
            || self.desk_source_active() && strategy.as_str() != crate::capital::DESK {
            return Err(EconError::Conflict { what: "managed strategy requires a durable capital command" });
        }
        if self.is_perp() && self.orders.values().any(|order| &order.strategy != strategy
            && order.close_authority_ref.is_some() && self.order_obligation_open(order))
        {
            return Err(EconError::Conflict { what: "whole-side close retains ownership until terminal reconciliation" });
        }
        self.ledger.allocate(strategy, asset, amount)?;
        if asset!=&self.config.quote { self.refresh_position_inventory(strategy,asset); }
        Ok(())
    }

    pub fn allocate_inventory(
        &mut self,
        strategy: &StrategyId,
        asset: &AssetId,
        qty: Cash,
        cost: Cash,
    ) -> Result<()> {
        if self.capital.allocation_for_strategy(strategy).is_some()
            || self.desk_source_active() && strategy.as_str() != crate::capital::DESK {
            return Err(EconError::Conflict { what: "managed strategy requires a durable capital command" });
        }
        if matches!(&self.config.descriptor.spot_fees, SpotFeePolicy::Third {asset: fee, ..} if fee == asset)
        {
            return Err(EconError::Unsupported(
                "allocate third-asset fee balance in native units without an inventory cost lot",
            ));
        }
        self.ledger.allocate_inventory(strategy, asset, qty, cost)?;
        if self.position_inventory.is_some() {
            if self.config.descriptor.product==Product::PredictionClaim { self.ledger.restore_managed_lot_basis(strategy)?; }
            self.refresh_position_inventory(strategy,asset);
        }
        Ok(())
    }

    /// Deterministic canonical snapshot of all economic state (no outbox, no replay cache).
    pub fn semantic_snapshot(&self) -> Json {
        self.state_body_json()
    }

    /// Digest of the full semantic state; durable replay must reproduce it exactly.
    pub fn semantic_digest(&self) -> Digest {
        Digest::of_json(&self.state_body_json())
    }

    fn state_body_json(&self) -> Json {
        let orders = self
            .orders
            .values()
            .map(OrderEntry::to_state_json)
            .collect::<Vec<_>>();
        let client_index = self
            .client_index
            .iter()
            .map(|(client, order)| {
                Json::object()
                    .set("client_order_id", Json::str(client.clone()))
                    .set("order", Json::str(order.hex()))
            })
            .collect::<Vec<_>>();
        let venue_index = self
            .venue_index
            .iter()
            .map(|(venue_order, order)| {
                Json::object()
                    .set("venue_order_id", Json::str(venue_order.clone()))
                    .set("order", Json::str(order.hex()))
            })
            .collect::<Vec<_>>();
        let decisions = self
            .decisions
            .iter()
            .map(|(key, record)| {
                let mut body = Json::object();
                if let Some(proposal) = &record.original_proposal {
                    body = body.set("original_proposal", proposal.to_json());
                } else if record.receipt.order_refs.is_empty() {
                    if let Some(strategy) = &record.strategy {body=body.set("strategy",Json::str(strategy.as_str()));}
                }
                body.set("decision_key", Json::str(key.as_ref()))
                    .set("payload_digest", Json::str(record.payload_digest.hex()))
                    .set("receipt", record.receipt.to_json())
            })
            .collect::<Vec<_>>();
        let transport_seen = self
            .transport_seen
            .keys()
            .map(|(writer, sequence)| {
                Json::object()
                    .set("writer_id", Json::str(writer.clone()))
                    .set("writer_sequence", Json::int(*sequence as i64))
            })
            .collect::<Vec<_>>();
        let writer_sequences = self
            .writer_sequences
            .iter()
            .map(|(writer, sequence)| {
                Json::object()
                    .set("writer_id", Json::str(writer.clone()))
                    .set("writer_sequence", Json::int(*sequence as i64))
            })
            .collect::<Vec<_>>();
        let installed_reports = self
            .installed_reports
            .iter()
            .map(|digest| Json::str(digest.hex()))
            .collect::<Vec<_>>();
        let fill_index = self
            .fill_index
            .iter()
            .map(|(fill, order)| {
                Json::object()
                    .set("fill", Json::str(fill.hex()))
                    .set("order", Json::str(order.hex()))
            })
            .collect::<Vec<_>>();
        let mut body = Json::object();
        body = self.stop_commands.snapshot(body);
        if let Some((epoch, seq)) = self.shutdown_boundary {
            body = body.set("shutdown_boundary_v1", Json::object()
                .set("epoch", Json::int(epoch as i64)).set("sequence", Json::int(seq as i64)));
        }
        if !self.pending_installs.is_empty(){body=body.set("pending_order_installations",Json::array(self.pending_installs.iter().map(|id|Json::str(id.hex())).collect()));}
        if let Some(risk)=&self.risk_records { body=body.set("risk_protection",risk.snapshot()); }
        body = body.set("book_authority_v2", self.capital.to_state_json());
        if let Some(input) = &self.archived.held { body = body.set("held_historical_input", input.clone()); }
        if self.archived.count > 0 {
            body = body.set("archived_local_unsent_orders", Json::int(self.archived.count as i64));
        }
        if !self.personal_requests.is_empty() {
            body = body.set("personal_requests_v1", self.personal_requests_json());
        }
        if !self.account_observations.is_empty() {
            body = body.set("account_observations", self.account_observations.to_json());
        }
        if !self.applied_redemptions.is_empty() {
            body = body.set("applied_redemptions", Json::array(self.applied_redemptions.iter()
                .map(|(id, (digest, source))| {
                    Json::object().set("id", Json::str(id.hex())).set("digest", Json::str(digest.hex()))
                        .set("settlement_fact", source.as_deref().cloned().unwrap_or(Json::Null))
                }).collect()));
        }
        if !self.personal_markets.is_empty() {
            body = body.set("personal_markets_v1", Json::Object(self.personal_markets.iter()
                .map(|(i, row)| (i.as_str().to_owned(), row.clone())).collect()));
        }
        if !self.pending_redemptions.is_empty() {
            body = body.set("pending_redemptions", Json::array(self.pending_redemptions.values().cloned().collect()));
        }
        if !self.perp_owners.is_empty() {
            body = body.set("perp_books_v1", Json::array(self.perp_owners.iter().map(|(i,s)| {
                Json::object().set("instrument",Json::str(i.as_str()))
                    .set("strategy",Json::str(s.as_str()))
                    .set("base",Json::str(self.instrument_base(i).expect("bound asset").as_str()))
            }).collect()));
        } else if !self.additional_spot_bases.is_empty() {
            body = body.set(
                "spot_instruments",
                Json::Object(
                    self.additional_spot_bases
                        .iter()
                        .map(|(i, b)| (i.as_str().to_owned(), Json::str(b.as_str())))
                        .collect(),
                ),
            );
        }
        if !self.pending_fills.is_empty() {
            let rows = self
                .pending_fills
                .values()
                .map(|(order, report, stamp)| {
                    stamp.write(Json::object()
                        .set("order", Json::str(order.hex()))
                        .set("report", report.to_json())
                        .set("observed_sequence", Json::int(stamp.sequence as i64)))
                })
                .collect();
            body = body.set("pending_fills", Json::array(rows));
        }
        if let Some(detail) = &self.paper_maintenance_breach {
            body = body.set("paper_perp_maintenance_breach", detail.clone());
        }
        if self.paper_margin_policy_recorded { body = body.set("paper_margin_policy_recorded", Json::Bool(true)); }
        if self.perp_hedge_mode { body = body.set("perp_hedge_mode", Json::Bool(true)); }
        if !self.perp_execution_policies.is_empty() {
            body = body.set("perp_execution_policies", Json::array(self.perp_execution_policies.iter().map(crate::perp_execution::PerpExecutionPolicy::to_json).collect()));
        }
        if let Some(ranges) = &self.client_ranges {
            body = body.set("client_ranges", ranges.json());
        }
        if !self.cancel_refusals.is_empty() {
            body = body.set("cancel_refusals_v1", self.cancel_refusals.json());
        }
        let schema = cancel_refusal::state_schema(
            self.client_ranges.is_some(), !self.account_observations.terminal_disputes.is_empty(),
            !self.cancel_refusals.is_empty(),
        );
        let (mut body, schema) = self.write_cancel_history(body, schema);
        let schema = if self.account_observations.reverted_fees.is_empty() {
            schema
        } else {
            body = body.set("redemption_base_schema", Json::str(schema));
            prediction_redemption::REVERTED_STATE
        };
        self.paper_fees.state(body, schema)
            .set("config", self.config.to_json())
            .set("timeline", Json::str(self.timeline.as_str()))
            .set("ledger", self.ledger.to_state_json())
            .set("perp", self.perp.to_state_json())
            .set("perp_params", self.perp_params.to_json())
            .set("orders", Json::array(orders))
            .set("client_index", Json::array(client_index))
            .set("venue_index", Json::array(venue_index))
            .set("decisions", Json::array(decisions))
            .set("transport_seen", Json::array(transport_seen))
            .set("writer_sequences", Json::array(writer_sequences))
            .set("installed_reports", Json::array(installed_reports))
            .set("fill_index", Json::array(fill_index))
            .set("behavior", self.behavior.to_state_json())
            .set("seq", Json::int(self.seq as i64))
            .set(
                "financial_revision",
                Json::int(self.financial_revision as i64),
            )
            .set("stream_epoch", Json::int(self.stream_epoch as i64))
            .set("auth_generation", Json::int(self.auth_generation as i64))
            .set(
                "next_client_ordinal",
                Json::int(self.next_client_ordinal as i64),
            )
            .set("stopped", Json::Bool(self.stopped))
            .set(
                "stop_reason",
                match &self.stop_reason {
                    Some(reason) => Json::str(reason.clone()),
                    None => Json::Null,
                },
            )
            .set(
                "stop_effective_event",
                match self.stop_effective_event {
                    Some(sequence) => Json::int(sequence as i64),
                    None => Json::Null,
                },
            )
            .set(
                "last_event_id",
                match self.last_event_id {
                    Some(digest) => Json::str(digest.hex()),
                    None => Json::Null,
                },
            )
    }

    /// Durable snapshot used by recovery: semantic state plus its self-digest.
    ///
    /// The snapshot contains no outbox and no replay cache: the caller must journal the
    /// pending `drain_events()` output before (or instead of) treating the snapshot as a
    /// durable prefix; recovery replays the journal tail on top of a restored snapshot.
    pub fn to_state_json(&self) -> Json {
        let body = self.state_body_json();
        let body = if self.client_range_pending() {
            body.set("schema", Json::str("myrmeon-client-range-readback-required/1"))
        } else { body };
        let body = if self.interval_registry.is_some(){body.set("schema",Json::str("interval-full-replay-required/1"))}else{body};
        let digest = Digest::of_json(&body);
        body.set("digest", Json::str(digest.hex()))
    }

    /// Versioned, sealed recovery image for an independently verified durable prefix.
    /// The caller must bind this image to the Journal anchor before publication/use.
    /// Recovery images seal the current ledger and admission identities together.
    pub fn recovery_image(&self) -> Result<Json> {
        if self.client_range_pending() {
            return Err(EconError::Conflict { what: "client range readback required" });
        }
        if self.interval_registry.is_some() {
            return Err(EconError::Unsupported("controlled interval registration requires full Journal replay"));
        }
        if !self.outbox.is_empty() || self.pending_capital_receipt().is_some() {
            return Err(EconError::Conflict { what: "recovery image has uncommitted outbox" });
        }
        let mut transport = Vec::with_capacity(self.transport_seen.len());
        for ((writer, sequence), digest) in &self.transport_seen {
            let digest = digest.ok_or(EconError::Conflict { what: "transport fact digest not proven for recovery image" })?;
            transport.push(Json::object().set("writer_id", Json::str(writer))
                .set("writer_sequence", Json::int(*sequence as i64))
                .set("fact_digest", Json::str(digest.hex())));
        }
        let body = Json::object().set("schema", Json::str("myrmeon-economic-recovery-image/3"))
            .set("state", self.to_state_json())
            .set("decision_identity", self.decision_identity_state_json())
            .set("transport_identity", Json::array(transport));
        let seal = Digest::of_json(&body);
        Ok(body.set("image_digest", Json::str(seal.hex())))
    }

    fn recovery_image_is_compact(image: &Json) -> Result<bool> {
        match image.str_field("schema")? {
            "myrmeon-economic-recovery-image/3" => Ok(false),
            compact_recovery_image::SCHEMA => Ok(true),
            _ => Err(EconError::Unsupported("REINITIALIZE_REQUIRED: incompatible economic recovery image schema")),
        }
    }

    /// Check inactive slots before a writer can overwrite a newer format.
    /// Admission still requires the full seal, identities and Journal anchor.
    pub fn check_recovery_schema(image: &Json) -> Result<()> {
        Self::recovery_image_is_compact(image)?;
        Self::check_state_schema(image.get("state").ok_or(EconError::NotFound { what: "economic recovery state" })?)
    }

    pub fn from_recovery_image(mut image: Json) -> Result<Self> {
        let compact = Self::recovery_image_is_compact(&image)?;
        let declared = Digest::parse_hex(image.str_field("image_digest")?)?;
        let Json::Object(ref mut fields) = image else { return Err(EconError::InvalidJson("economic recovery image object".into())); };
        fields.remove("image_digest");
        if Digest::of_json(&image) != declared {
            return Err(EconError::Conflict { what: "economic recovery image digest mismatch" });
        }
        if compact {
            return Self::from_compact_recovery_image(&image);
        }
        let state = image.get("state").ok_or(EconError::NotFound { what: "economic recovery state" })?;
        let mut core = Self::from_state_json(state)?;
        core.merge_decision_identity_state(image.get("decision_identity")
            .ok_or(EconError::NotFound { what: "economic recovery decision identity" })?)?;
        let rows = image.get("transport_identity").and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("transport identity rows".into()))?;
        if rows.len() != core.transport_seen.len() {
            return Err(EconError::Conflict { what: "transport identity coverage mismatch" });
        }
        for row in rows {
            let key = (row.str_field("writer_id")?.to_string(), row.uint_field::<u64>("writer_sequence")?);
            let entry = core.transport_seen.get_mut(&key).ok_or(EconError::Conflict { what: "transport identity absent from state" })?;
            if entry.is_some() { return Err(EconError::Conflict { what: "duplicate recovery transport identity" }); }
            *entry = Some(Digest::parse_hex(row.str_field("fact_digest")?)?);
        }
        if core.transport_seen.values().any(Option::is_none) {
            return Err(EconError::Conflict { what: "transport identity incomplete" });
        }
        core.validate_cancel_refusals()?;
        Ok(core)
    }

    /// Restore an `EconomicCore` from a previously emitted `to_state_json()` snapshot.
    ///
    /// The snapshot is self-contained (domain configuration and timeline included), is
    /// validated structurally, and is rejected unless its recorded semantic digest is
    /// reproduced exactly.
    pub fn from_state_json(state: &Json) -> Result<EconomicCore> {
        Self::restore_state_json(state, None)
    }

    fn check_state_schema(state: &Json) -> Result<()> {
        let disputes = state.get("account_observations").and_then(|row| row.get("terminal_disputes_v1"));
        if disputes.is_some_and(|rows| rows.as_object().is_none_or(|map| map.is_empty())) {
            return Err(EconError::InvalidJson("terminal dispute map must be nonempty".into()));
        }
        let expected_schema = cancel_refusal::state_schema(
            state.get("client_ranges").is_some(), disputes.is_some(), state.get("cancel_refusals_v1").is_some(),
        );
        let expected_schema = risk_records::cancel_history_schema(state, expected_schema)?;
        let reverted = state.get("account_observations").and_then(|a| a.get("reverted_fees_v1"));
        let expected_schema = if let Some(map) = reverted {
            if map.as_object().is_none_or(|entries| entries.is_empty())
                || state.str_field("redemption_base_schema")? != expected_schema
            {
                return Err(EconError::InvalidJson("invalid reverted fee state".into()));
            }
            prediction_redemption::REVERTED_STATE
        } else {
            if state.get("redemption_base_schema").is_some() {
                return Err(EconError::InvalidJson("missing reverted fees".into()));
            }
            expected_schema
        };
        let deferred = state.get("paper_quote_fees");
        let version = state.str_field("schema")?;
        if deferred.is_some() && (version != paper_quote_fee::STATE || state.str_field("base_schema")? != expected_schema)
            || deferred.is_none() && (version != expected_schema || state.get("base_schema").is_some()) {
            return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: incompatible core state schema"));
        }
        Ok(())
    }

    fn restore_state_json(
        state: &Json,
        transport: Option<compact_recovery_image::TransportIdentities>,
    ) -> Result<Self> {
        let compact = transport.is_some();
        Self::check_state_schema(state)?;
        let config = EconomicCoreConfig::from_json(
            state
                .get("config")
                .ok_or_else(|| EconError::InvalidJson("missing config".into()))?,
        )?;
        let timeline = TimelineId::new(state.str_field("timeline")?)?;
        let mut core = EconomicCore::new(config, timeline)?;
        if core.profile.markets == MarketBindings::Symbols {
            if let Some(markets)=state.get("personal_markets_v1") {
                for (symbol,row) in markets.as_object().ok_or(EconError::Unsupported("invalid symbol map"))? {
                    core.personal_markets.insert(InstrumentId::new(symbol)?,row.clone());
                }
            }
        }
        if let Some(rows) = state.get("perp_books_v1") {
            let mut bindings = vec![];
            for row in rows.as_array().ok_or_else(|| EconError::InvalidJson("perpetual books".into()))? {
                bindings.push((InstrumentId::new(row.str_field("instrument")?)?,
                    AssetId::new(row.str_field("base")?)?, StrategyId::new(row.str_field("strategy")?)?));
            }
            core.bind_perp_books(bindings)?;
        }
        if let Some(rows) = state.get("spot_instruments") {
            for (i, b) in rows
                .as_object()
                .ok_or_else(|| EconError::InvalidJson("spot instrument map".into()))?
            {
                core.install_spot_instrument(
                    InstrumentId::new(i)?,
                    AssetId::new(
                        b.as_str()
                            .ok_or_else(|| EconError::InvalidJson("base asset".into()))?,
                    )?,
                )?;
            }
        }
        if let Some(markets) = state.get("personal_markets_v1") {
            for (symbol, row) in markets.as_object().ok_or(EconError::Unsupported("invalid ticket markets"))? {
                let id = InstrumentId::new(symbol)?;
                if core.profile.markets == MarketBindings::Symbols {
                    let base=AssetId::new(row.str_field("base")?)?;
                    if core.instrument_base(&id)!=Some(&base) || row.int_field("fee_upper_bps")?!=core.config.fee_bps.0
                        || core.is_perp() && core.perp_owners.get(&id)!=Some(&StrategyId::new(row.str_field("owner")?)?) {
                        return Err(EconError::Unsupported("invalid restored symbol"));
                    }
                    continue;
                }
                if core.additional_spot_bases.get(&id) != Some(&AssetId::new(symbol)?)
                    || core.config.descriptor.product != Product::PredictionClaim
                    || core.profile.markets != MarketBindings::Outcomes
                    || !core.config.descriptor.settlement_assets.contains(&AssetId::new(symbol)?) {
                    return Err(EconError::Unsupported("ticket market missing from recovery domain"));
                }
                core.record_market_binding(id, row.clone())?;
            }
        }
        core.ledger = DomainLedger::from_state_json(
            state
                .get("ledger")
                .ok_or_else(|| EconError::InvalidJson("missing ledger".into()))?,
        )?;
        core.rebuild_position_inventory()?;
        core.perp = PerpLedger::from_state_json(
            state
                .get("perp")
                .ok_or_else(|| EconError::InvalidJson("missing perp".into()))?,
        )?;
        core.perp_hedge_mode = state.config_bool("perp_hedge_mode")?.unwrap_or(false);
        let policies = state.config_array("perp_execution_policies")?.into_iter().flatten()
            .map(crate::perp_execution::PerpExecutionPolicy::from_json).collect::<Result<Vec<_>>>()?;
        core.install_perp_execution_policies(policies)?;
        if !core.perp_owners.is_empty() && (core.perp_hedge_mode
            || core.perp.strategies().any(|(s,rows)| rows.values().any(|p| core.perp_owners.get(&p.instrument) != Some(s)))) {
            return Err(EconError::InvalidJson("perpetual book ownership changed".into()));
        }
        if core.perp_hedge_mode && (!core.is_perp() || !core.config.descriptor.mode.uses_native_venue())
            || core.perp.strategies().any(|(_, positions)| positions.values().any(|p| {
                core.perp_hedge_mode != (p.position_side != PositionSide::Both)
            }))
        {
            return Err(EconError::InvalidJson("perpetual positions disagree with account mode".into()));
        }
        core.perp_params = PerpMarginParams::from_json(
            state
                .get("perp_params")
                .ok_or_else(|| EconError::InvalidJson("missing perp_params".into()))?,
        )?;
        if let Some(input) = state.get("held_historical_input") {
            Self::validate_held_input(input)?;
            core.archived.held = Some(input.clone());
        }
        core.archived.count = if state.get("archived_local_unsent_orders").is_some() {
            state.uint_field("archived_local_unsent_orders")?
        } else { 0 };
        core.orders.clear();
        for order in state
            .get("orders")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing orders".into()))?
        {
            let entry = OrderEntry::from_state_json(order)?;
            if entry.product == Product::Perpetual && core.perp_hedge_mode != (entry.perp_position_side()? != PositionSide::Both) {
                return Err(EconError::InvalidJson("perpetual order disagrees with account mode".into()));
            }
            if core.live_spot_payments() {
                for fill in &entry.fills {
                    core.posted_spot.observe(&entry, fill);
                }
            }
            for fill in &entry.fills {
                if core.live_claims() || fill.claim_position.is_some() {
                    core.restore_claim_fill(&entry, fill)?;
                }
            }
            core.index_strategy_order(&entry);
            if core.orders.insert(entry.id, entry).is_some() {
                return Err(EconError::InvalidJson("duplicate order in snapshot".into()));
            }
        }
        if compact && state.get("client_index").is_none() {
            core.client_index = core.client_index_from_orders();
        } else {
            core.client_index.clear();
            for item in state
                .get("client_index")
                .and_then(Json::as_array)
                .ok_or_else(|| EconError::InvalidJson("missing client_index".into()))?
            {
                let client = item.str_field("client_order_id")?.to_string();
                let order = LogicalOrderId(Digest::parse_hex(item.str_field("order")?)?);
                if !core.orders.contains_key(&order) {
                    return Err(EconError::Conflict {
                        what: "client index points at a missing order",
                    });
                }
                core.client_index.insert(client, order);
            }
        }
        if compact && state.get("venue_index").is_none() {
            core.venue_index = core.venue_index_from_orders();
        } else {
            core.venue_index.clear();
            for item in state
                .get("venue_index")
                .and_then(Json::as_array)
                .ok_or_else(|| EconError::InvalidJson("missing venue_index".into()))?
            {
                let venue_order = item.str_field("venue_order_id")?.to_string();
                let order = LogicalOrderId(Digest::parse_hex(item.str_field("order")?)?);
                if !core.orders.contains_key(&order) {
                    return Err(EconError::Conflict {
                        what: "venue index points at a missing order",
                    });
                }
                let entry=&core.orders[&order];
                if venue_order == core.venue_order_key(&entry.instrument, "") && entry.venue_order_id.is_none() {
                    continue;
                }
                core.venue_index.insert(venue_order, order);
            }
        }
        core.decisions.clear();
        for item in state
            .get("decisions")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing decisions".into()))?
        {
            let key = item.str_field("decision_key")?.to_string();
            let digest = Digest::parse_hex(item.str_field("payload_digest")?)?;
            let receipt = DecisionReceipt::from_json(item.get("receipt")
                .ok_or_else(|| EconError::InvalidJson("missing receipt".into()))?)?;
            if receipt.decision_key != key || core.decisions.contains_key(key.as_str()) {
                return Err(EconError::Conflict { what: "stored decision key does not uniquely identify its original receipt" });
            }
            let strategy = item.get("strategy").map(|_|StrategyId::new(item.str_field("strategy")?)).transpose()?;
            let proposal = Self::verified_proposal(item, &receipt, digest, strategy.as_ref())?;
            let record = DecisionRecord {
                strategy: strategy.or_else(||proposal.as_ref().map(|p|p.strategy_instance.clone()))
                    .or_else(||receipt.order_refs.first().map(|order|order.strategy_instance.clone())),
                original_proposal: proposal, payload_digest: digest, receipt,
            };
            core.decisions.insert(Arc::from(key), record);
        }
        // Restart reconstruction entry (§06a): a restored state/checkpoint carries decision
        // records but not the additive origin sidecar. Rebuild the consumed-trigger index
        // from verified resident proposals so a restart cannot treat a consumed trigger's
        // absent origin as "never executed". Unprovable legacy records are reported
        // (unknown identity), never fabricated. The frozen semantic snapshot bytes stay
        // unchanged; the additive sidecar is still merged separately by the caller.
        core.reconstruct_decision_origins()?;
        core.duplicate_decisions = 0;
        core.conflict_decisions = 0;
        core.accepted_decisions = core
            .decisions
            .values()
            .filter(|record| record.receipt.disposition == Disposition::Accepted)
            .count() as u64;
        core.rejected_decisions = core
            .decisions
            .values()
            .filter(|record| {
                matches!(record.receipt.disposition, Disposition::Rejected { .. })
            })
            .count() as u64;
        if let Some(transport) = transport {
            core.transport_seen = transport;
        } else {
            core.transport_seen.clear();
            for item in state
                .get("transport_seen")
                .and_then(Json::as_array)
                .ok_or_else(|| EconError::InvalidJson("missing transport_seen".into()))?
            {
                core.transport_seen.insert((
                    item.str_field("writer_id")?.to_string(),
                    item.int_field("writer_sequence")? as u64,
                ), None);
            }
        }
        if compact && state.get("writer_sequences").is_none() {
            core.writer_sequences = core.writer_sequences_from_transport();
        } else {
            core.writer_sequences.clear();
            for item in state
                .get("writer_sequences")
                .and_then(Json::as_array)
                .ok_or_else(|| EconError::InvalidJson("missing writer_sequences".into()))?
            {
                core.writer_sequences.insert(
                    item.str_field("writer_id")?.to_string(),
                    item.int_field("writer_sequence")? as u64,
                );
            }
        }
        core.installed_reports.clear();
        for item in state
            .get("installed_reports")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing installed_reports".into()))?
        {
            core.installed_reports.insert(Digest::parse_hex(
                item.as_str()
                    .ok_or_else(|| EconError::InvalidJson("report digest not a string".into()))?,
            )?);
        }
        if compact && state.get("fill_index").is_none() {
            core.fill_index = core.fill_index_from_orders()?;
        } else {
            core.fill_index.clear();
            for item in state
                .get("fill_index")
                .and_then(Json::as_array)
                .ok_or_else(|| EconError::InvalidJson("missing fill_index".into()))?
            {
                let fill = Digest::parse_hex(item.str_field("fill")?)?;
                let order = LogicalOrderId(Digest::parse_hex(item.str_field("order")?)?);
                if !core.orders.contains_key(&order) {
                    return Err(EconError::Conflict {
                        what: "fill index points at a missing order",
                    });
                }
                core.fill_index.insert(fill, order);
            }
        }
        core.behavior = BehaviorCoordinator::from_state_json(
            state
                .get("behavior")
                .ok_or_else(|| EconError::InvalidJson("missing behavior".into()))?,
        )?;
        core.seq = state.int_field("seq")? as u64;
        // Asset versions are not persisted; a restored core cannot know which
        // assets changed before the checkpoint.  Flooring at `seq` makes every
        // pre-checkpoint observation stale until a fresh one is accepted.
        core.asset_version_floor = core.seq;
        core.auth_generation = state.int_field("auth_generation")? as u64;
        if let Some(value) = state.get("personal_requests_v1") {
            core.restore_personal_requests(value)?;
            if !core.is_perp() {
                if let Some(owner) = &core.personal_book {
                    core.ledger.restore_managed_lot_basis(owner)?;
                }
            }
        }

        if let Some(ids)=state.config_array("pending_order_installations")?{
            for id in ids{
                let id=LogicalOrderId(Digest::parse_hex(id.as_str().ok_or(EconError::InvalidJson("missing installation id".into()))?)?);
                if core.orders.contains_key(&id) || !core.personal_requests.values().any(|p|p.approved.as_ref().is_some_and(|r|r.logical_order_id==id)) && !core.decisions.values().any(|d|d.receipt.order_refs.iter().any(|r|r.logical_order_id==id)){
                    return Err(EconError::Conflict{what:"unbound pending installation"});
                }
                core.pending_installs.insert(id);
            }
        }
        for d in core.decisions.values().filter(|d|d.receipt.accepted_cursor>core.seq){
            for r in &d.receipt.order_refs{if !core.orders.contains_key(&r.logical_order_id){core.pending_installs.insert(r.logical_order_id);}}
        }
        core.evidence_sequence=core.seq;
        if let Some(rows) = state.get("cancel_refusals_v1") {
            core.cancel_refusals = cancel_refusal::Evidence::read(rows)?;
        }
        core.financial_revision = state.int_field("financial_revision")? as u64;
        core.stream_epoch = state.int_field("stream_epoch")? as u64;
        {
            let capital = state.get("book_authority_v2")
                .filter(|_| state.get("capital_management").is_none())
                .ok_or(EconError::Unsupported("REINITIALIZE_REQUIRED: missing book authority"))?;
            core.capital = CapitalState::from_state_json(capital)?;
            for allocation in core.capital.allocations() {
                core.ledger.restore_managed_lot_basis(&allocation.strategy)?;
            }
        }
        risk_records::restore(&mut core, state.get("risk_protection"))?;
        // A durable allocation can precede activation. Such a book has no
        // registered route and cannot send or own a position until activation.
        if !core.perp_owners.is_empty() && core.ledger.strategies().any(|(s,_)| {
            !core.perp_owners.values().any(|owner| owner == s)
                && !core.capital.allocation_for_strategy(s).is_some_and(|a|
                    a.task_id == "desktop" && core.capital.contract(s).is_none()
                    && a.bound_instrument.as_ref().is_some_and(|id| core.instrument_base(id).is_none())
                    && core.capital.grant().is_some_and(|g|g.principal=="private-operator"))
        }) {
            return Err(EconError::InvalidJson("perpetual book ownership changed".into()));
        }
        core.next_client_ordinal = state.uint_field("next_client_ordinal")?;
        if core.next_client_ordinal < core.config.next_client_ordinal {
            return Err(EconError::Conflict { what: "client ordinal before opening" });
        }
        core.stopped = state.bool_field("stopped")?;
        core.stop_commands = shutdown::StopCommands::restore(state)?;
        if let Some(row) = state.get("shutdown_boundary_v1") {
            let epoch = row.uint_field("epoch")?;
            let sequence = row.uint_field("sequence")?;
            if epoch == 0 || epoch > core.stream_epoch || sequence == 0 || sequence > core.seq {
                return Err(EconError::Conflict { what: "invalid prior shutdown boundary" });
            }
            core.shutdown_boundary = Some((epoch, sequence));
        }
        core.paper_maintenance_breach = state.get("paper_perp_maintenance_breach").cloned();
        core.paper_margin_policy_recorded = state.config_bool("paper_margin_policy_recorded")?.unwrap_or(false);
        core.stop_reason = match state.get("stop_reason") {
            None | Some(Json::Null) => None,
            Some(value) => Some(
                value
                    .as_str()
                    .ok_or_else(|| EconError::InvalidJson("stop_reason not a string".into()))?
                    .to_string(),
            ),
        };
        core.stop_effective_event = match state.get("stop_effective_event") {
            None | Some(Json::Null) => None,
            Some(value) => Some(
                value
                    .as_i64()
                    .ok_or_else(|| EconError::InvalidJson("stop_effective_event not int".into()))?
                    as u64,
            ),
        };
        core.last_event_id = match state.get("last_event_id") {
            None | Some(Json::Null) => None,
            Some(value) => Some(Digest::parse_hex(value.as_str().ok_or_else(|| {
                EconError::InvalidJson("last_event_id not a string".into())
            })?)?),
        };
        if let Some(pending) = state.get("pending_fills") {
            for row in pending
                .as_array()
                .ok_or_else(|| EconError::InvalidJson("pending_fills array".into()))?
            {
                let id = LogicalOrderId(Digest::parse_hex(row.str_field("order")?)?);
                let (id, key, report) = core.decode_pending(Some(id), row)?;
                let seq = row.int_field("observed_sequence")?;
                if seq <= 0 || seq as u64 > core.seq {
                    return Err(EconError::Conflict {
                        what: "invalid pending observation sequence",
                    });
                }
                let stamp = PendingStamp::read(row, seq as u64, &report, core.live_spot_payments())?;
                *core.pending_instruments.entry(report.instrument.clone()).or_default()+=1;
                if core
                    .pending_fills
                    .insert(key, (id, report, stamp))
                    .is_some()
                {
                    return Err(EconError::Conflict {
                        what: "duplicate pending fill",
                    });
                }
            }
        }
        if let Some(value) = state.get("account_observations") {
            core.account_observations = AccountObservations::from_json(value)?;
        }
        if let Some(value) = state.get("applied_redemptions") {
            for row in value.as_array().ok_or_else(|| EconError::InvalidJson("invalid redemption index".into()))? {
                let id = Digest::parse_hex(row.str_field("id")?)?;
                let digest = Digest::parse_hex(row.str_field("digest")?)?;
                let source = match row.get("settlement_fact") {
                    Some(Json::Null) => None,
                    Some(fact) => Some(Box::new(fact.clone())),
                    None => return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: incomplete redemption evidence")),
                };
                if core.applied_redemptions.insert(id, (digest, source)).is_some() {
                    return Err(EconError::DuplicateConflict { key: id.hex() });
                }
            }
        }
        core.validate_reverted_fees()?;
        core.restore_claim_disposals()?;
        if let Some(value) = state.get("pending_redemptions") {
            for row in value.as_array().ok_or_else(|| EconError::InvalidJson("invalid pending redemptions".into()))? {
                let id = Digest::of_json(row);
                if core.pending_redemptions.insert(id, row.clone()).is_some() {
                    return Err(EconError::DuplicateConflict { key: id.hex() });
                }
            }
        }
        core.outbox.clear();
        core.replay_seen.clear();
        if let Some(rows) = state.get("client_ranges") {
            core.restore_client_ranges(rows)?;
        }
        if let Some(rows) = state.get("paper_quote_fees") {
            core.restore_quote_fees(rows)?;
        }
        core.validate_external_orders()?;
        core.validate_spot_inventory()?;
        core.restore_uncertain_cancels(state)?;
        core.validate_terminal_disputes()?;
        core.validate_cancel_refusals()?;
        core.check_integrity_state()?;
        core.restore_claim_fifo()?;
        let recorded = Digest::parse_hex(state.str_field("digest")?)?;
        let restored_body = core.state_body_json();
        if recorded != Digest::of_json(&restored_body) {
            return Err(EconError::Conflict {
                what: "semantic state digest mismatch",
            });
        }
        if compact && core.compact_state(restored_body.set("digest", Json::str(recorded.hex())))? != *state {
            return Err(EconError::Conflict { what: "noncanonical compact economic state" });
        }
        core.order_instruments = core
            .orders
            .values()
            .filter(|order| !order.state.is_terminal())
            .map(|order| (order.id, order.instrument.clone()))
            .collect();
        Ok(core)
    }

    /// Structural consistency of a restored/current state (no external totals).
    fn check_integrity_state(&self) -> Result<()> {
        self.ledger.check_invariants()?;
        self.perp.check_invariants()?;
        if self.is_perp() { self.perp.check_snapshot_fills(self.orders.values(), self.perp_params)?; }
        self.check_capital_state()?;
        self.check_paper_maintenance_state()?;
        if let Some(id) = self.active_stop_command_id() {
            if self.stop_command(id).map(|(_, reason, _)| reason) != self.stop_reason() {
                return Err(EconError::Conflict { what: "active STOP command mismatch" });
            }
        }
        if self.stopped && self.stop_reason.is_none() {
            return Err(EconError::Conflict {
                what: "stopped core without reason",
            });
        }
        for order in self.orders.values() {
            if order.buy_budget.is_none() && order.filled_qty > order.close_activation_qty.unwrap_or(order.qty) {
                return Err(EconError::Conflict {
                    what: "order overfilled",
                });
            }
            if order.product != self.config.descriptor.product {
                return Err(EconError::Conflict {
                    what: "order product differs from domain product",
                });
            }
            if self.client_index.get(order.client_order_id.as_str()) != Some(&order.id) {
                return Err(EconError::Conflict {
                    what: "order missing from client index",
                });
            }
            if let Some(venue_order_id) = &order.venue_order_id {
                if self
                    .venue_index
                    .get(&self.venue_order_key(&order.instrument, venue_order_id))
                    != Some(&order.id)
                {
                    return Err(EconError::Conflict {
                        what: "order missing from venue index",
                    });
                }
            }
            if order.product == Product::Perpetual && !self.is_perp() {
                return Err(EconError::Conflict {
                    what: "perpetual order in a spot core",
                });
            }
        }
        // Old snapshots with base/third fees charged to quote must be reconciled,
        // even if their Canonical JSON digest matches the old program.
        let redemption_fees = self.native_redemption_fees()?;
        let mut fees_by_strategy = std::collections::BTreeMap::new();
        for ((owner, asset), fee) in &redemption_fees {
            fees_by_strategy.insert((owner, asset), *fee);
        }
        for order in self.orders.values() {
            let mut quote_fees = Cash::ZERO;
            for fill in &order.fills {
                if fill.fee_asset == self.config.quote {
                    quote_fees = quote_fees.checked_add(self.effective_fill_fee(order, fill))?;
                } else if fill.fee.is_positive() {
                    let total = fees_by_strategy
                        .entry((&order.strategy, &fill.fee_asset))
                        .or_insert(Cash::ZERO);
                    *total = total.checked_add(fill.fee)?;
                }
            }
            if order.fees != quote_fees {
                return Err(EconError::Conflict {
                    what: "OMS fee currency mismatch",
                });
            }
        }
        for (id, book) in self.ledger.strategies() {
            for (asset, amount) in &book.non_quote_fees {
                if fees_by_strategy.remove(&(id, asset)) != Some(*amount) {
                    return Err(EconError::Conflict {
                        what: "native fee ledger mismatch",
                    });
                }
            }
        }
        if !fees_by_strategy.is_empty() {
            return Err(EconError::Conflict {
                what: "missing native fee ledger",
            });
        }
        if self.fill_index_from_orders()? != self.fill_index {
            return Err(EconError::Conflict {
                what: "OMS and settled fill index disagree",
            });
        }
        self.check_reservation_consistency()?;
        Ok(())
    }

    fn fill_index_from_orders(&self) -> Result<std::collections::BTreeMap<Digest, LogicalOrderId>> {
        let mut expected_fills = std::collections::BTreeMap::new();
        for order in self.orders.values() {
            for fill in &order.fills {
                let key = crate::ids::NativeFillKey {
                    venue: order.venue.clone(),
                    account: self.config.descriptor.account.clone(),
                    instrument: order.instrument.clone(),
                    native_trade_id: fill.native_trade_id.clone(),
                }
                .digest();
                if !self.installed_reports.contains(&fill.source_report_digest)
                    || expected_fills.insert(key, order.id).is_some()
                {
                    return Err(EconError::Conflict {
                        what: "uncommitted or duplicate OMS fill",
                    });
                }
            }
        }
        Ok(expected_fills)
    }

    /// Read-only semantic digest for recovery comparison.
    pub fn durable_state_digest(&self) -> Digest {
        self.semantic_digest()
    }

    fn order_from_installed_event(&self, event: &DomainEvent) -> Result<OrderEntry> {
        let payload = &event.payload;
        let order_id = event
            .order_ref
            .ok_or_else(|| EconError::InvalidJson("order event without order_ref".into()))?;
        let payload_order_id = LogicalOrderId(Digest::parse_hex(payload.str_field("order_id")?)?);
        if payload_order_id != order_id {
            return Err(EconError::Conflict {
                what: "order event id mismatch",
            });
        }
        let owner = if let Some(id) = payload.config_str("request_id")? {
            let reference = self.personal_order_ref(id).ok_or(EconError::Conflict { what: "unapproved personal order" })?;
            if event.strategy_instance.is_some() || payload.get("decision_key").is_some()
                || payload.get("strategy").is_some() || reference.logical_order_id != order_id
                || reference.strategy_instance.as_str()!=payload.str_field("personal_book")? {
                return Err(EconError::Conflict { what: "personal order owner mismatch" });
            }
            reference.strategy_instance.clone()
        } else {
        if payload.str_field("strategy")? != event
            .strategy_instance
            .as_ref()
            .ok_or_else(|| EconError::InvalidJson("order event without strategy".into()))?
            .as_str()
        {
            return Err(EconError::Conflict {
                what: "order event strategy mismatch",
            });
        }
        StrategyId::new(payload.str_field("strategy")?)?
        };
        let qty_text = payload.str_field("qty")?;
        let qty = Qty::parse(qty_text)?;
        let reserved_qty_text = payload.str_field("reserved_qty")?;
        let reserved_qty = Cash::from(Qty::parse(reserved_qty_text)?);
        let mut order = OrderEntry::install_with_flags(
            order_id,
            ClientOrderId::from_encoded(payload.str_field("client_order_id")?)?,
            owner,
            VenueId::new(payload.str_field("venue")?)?,
            InstrumentId::new(payload.str_field("instrument")?)?,
            Product::parse(payload.str_field("product")?)?,
            Side::parse(payload.str_field("side")?)?,
            Price::parse(payload.str_field("price")?)?,
            Cash::from(qty),
            Cash::parse(payload.str_field("reserved_cash")?)?,
            reserved_qty,
            payload.int_field("created_logical_ns")?,
            payload.int_field("deadline_mono_ns")?,
            payload.int_field("auth_generation")? as u64,
            payload.bool_field("reduce_only")?,
            payload.bool_field("close_only")?,
        );
        if order.product != self.config.descriptor.product {
            return Err(EconError::Conflict {
                what: "order event product mismatch",
            });
        }
        if order.venue != self.config.descriptor.venue
            || self.instrument_base(&order.instrument).is_none()
        {
            return Err(EconError::Conflict {
                what: "order event scope mismatch",
            });
        }
        order.buy_budget=crate::event::BuyBudget::read(payload)?;
        order.native_order = crate::native_order::NativeOrder::read(payload)?;
        order.perp_estimate = crate::perp_execution::PerpEstimate::read(payload)?;
        order.close_authority_ref = payload.config_str("close_authority_ref")?.map(str::to_owned);
        if order.native_order.as_ref().is_some_and(|terms| terms.close_position == Some(true))
            != order.close_authority_ref.as_ref().is_some_and(|authority| !authority.trim().is_empty())
        {
            return Err(EconError::Conflict { what: "replayed close-position authority does not match its terms" });
        }
        if order.product == Product::Perpetual && self.perp_hedge_mode != (order.perp_position_side()? != PositionSide::Both) {
            return Err(EconError::Conflict { what: "replayed perpetual order disagrees with account mode" });
        }
        if let Some(terms) = &order.native_order {
            let with_pusd_budget = order.product == Product::PredictionClaim && order.buy_budget.is_some();
            terms.validate(&order.venue, order.product, order.side, with_pusd_budget, order.reduce_only)?;
        }
        if let Some(b)=order.buy_budget {
            let valid_product = order.product == Product::PredictionClaim || order.product == Product::Spot
                && order.native_order.as_ref().and_then(|terms| terms.quote_order_qty) == Some(b.max_principal);
            if !valid_product || order.side!=Side::Buy || !order.qty.is_zero() || order.reserved_cash!=b.total {
                return Err(EconError::InvalidJson("budget order installation disagrees with reservation".into()));
            }
        } else if !order.qty.is_positive() {
            return Err(EconError::InvalidJson("non-positive order quantity".into()));
        }
        order.opportunity_occurrence=payload.get("opportunity_occurrence").map(|_|payload.str_field("opportunity_occurrence").map(str::to_owned)).transpose()?;
        order.reserved_fee = payload
            .get("reserved_fee")
            .map(|_| Cash::parse(payload.str_field("reserved_fee")?))
            .transpose()?
            .unwrap_or(Cash::ZERO);
        Ok(order)
    }

    /// Reserve the funds attributed to one accepted order reference.
    fn reserve_for_order_ref(&mut self, order_ref: &ApprovedOrderRef) -> Result<()> {
        let base = self
            .instrument_base(&order_ref.instrument)
            .ok_or(EconError::NotFound {
                what: "order reference instrument",
            })?
            .clone();
        let book = self
            .ledger
            .strategy_mut(&order_ref.strategy_instance)
            .map_err(|_| EconError::Conflict {
                what: "accepted order without strategy book",
            })?;
        if let SpotFeePolicy::Third {
            asset,
            max_per_order,
        } = &self.config.descriptor.spot_fees
        {
            if order_ref.reserved_fee != *max_per_order {
                return Err(EconError::Conflict {
                    what: "replayed fee reservation",
                });
            }
            book.assets.reserve(asset, order_ref.reserved_fee)?;
        } else if !order_ref.reserved_fee.is_zero() {
            return Err(EconError::Conflict {
                what: "unexpected fee reserve",
            });
        }
        if order_ref.product == Product::Perpetual {
            if order_ref.reserved_cash.is_positive() {
                book.assets.reserve(&self.config.quote, order_ref.reserved_cash)?;
            }
            return Ok(());
        }
        match order_ref.side {
            Side::Buy => {
                if order_ref.reserved_cash.is_positive() {
                    book.assets.reserve(&self.config.quote, order_ref.reserved_cash)?;
                }
            }
            Side::Sell => {
                let reserved = Cash::from(order_ref.reserved_qty);
                if reserved.is_positive() {
                    book.assets.reserve(&base, reserved)?;
                }
            }
        }
        Ok(())
    }

    /// Replay one durable domain event onto live-equivalent state.
    ///
    /// Idempotent for an identical event (same `stream_epoch`/`sequence` and `event_id`);
    /// rejects a different event with the same identity, a sequence gap/regression and a
    /// post-transition financial revision mismatch. Either the whole event is applied or
    /// the core state is left exactly as before (`Err` restores a snapshot).
    ///
    /// Recovery usage: restore a `from_state_json` snapshot at durable prefix `S`, then
    /// replay the contiguous journal tail starting at `S + 1`. Management-path opening
    /// balances/allocations are not domain events, so replaying from an entirely empty
    /// core is rejected rather than guessed.
    pub fn replay_event(&mut self, event: &DomainEvent) -> Result<ReplayOutcome> {
        let backup = self.clone();
        match self.replay_transition(event) {
            Ok(outcome) => Ok(outcome),
            Err(error) => {
                *self = backup;
                Err(error)
            }
        }
    }

    fn replay_transition(&mut self, event: &DomainEvent) -> Result<ReplayOutcome> {
        let outcome = self.replay_event_inner(event)?;
        if let Some(id) = event.order_ref {
            if !matches!(event.event_type, DomainEventType::DecisionAccepted | DomainEventType::OrderInstalled) {
                self.update_local_position_claims(id);
            }
        }
        Ok(outcome)
    }

    /// Apply a verified recovery batch, preserving per-event validation and rolling
    /// back the entire batch if any event fails. One backup, not one per event.
    /// The existing single-event and partial-prefix APIs retain their contracts.
    pub fn replay_batch_atomic(&mut self, events: &[&DomainEvent]) -> Result<()> {
        self.replay_batch_observed(events, |_, _| {})
    }

    /// Inspect pre-event state during a single atomic history replay. Discard all
    /// observations if validation fails anywhere in the batch.
    pub fn replay_batch_observed(
        &mut self, events: &[&DomainEvent], mut before: impl FnMut(&Self, &DomainEvent),
    ) -> Result<()> {
        if events.is_empty() { return Ok(()); }
        let backup = self.clone();
        for event in events {
            before(self, event);
            if let Err(error) = self.replay_transition(event) {
                *self = backup;
                return Err(EconError::InvalidInput(format!(
                    "durable replay failed at epoch {} sequence {}: {error}", event.stream_epoch, event.sequence)));
            }
        }
        Ok(())
    }

    /// Advance privately owned recovery state through a verified batch. A failed batch
    /// consumes the staging Core so no caller can observe a partially applied prefix.
    pub fn replay_owned_batch(mut self, events: &[DomainEvent]) -> Result<Self> {
        for event in events {
            self.replay_transition(event).map_err(|error| EconError::InvalidInput(format!(
                "durable replay failed at epoch {} sequence {}: {error}", event.stream_epoch, event.sequence
            )))?;
        }
        Ok(self)
    }

    /// Replay a contiguous durable prefix in order; returns applied/duplicate counts.
    pub fn replay_events(&mut self, events: &[DomainEvent]) -> Result<ReplaySummary> {
        let mut summary = ReplaySummary::default();
        for event in events {
            summary.record(self.replay_event(event)?);
        }
        Ok(summary)
    }

    fn replay_event_inner(&mut self, event: &DomainEvent) -> Result<ReplayOutcome> {
        #[cfg(feature = "local-covered-journal")]
        if event.event_type == DomainEventType::LocalCoveredTransition {
            return Err(EconError::Unsupported("separate local delivery history"));
        }
        if event.event_type == DomainEventType::RecoveryObserved && event.sequence <= self.seq
            && event.payload.str_field("disposition") == Ok(terminal_evidence::DISPOSITION)
            && event.order_ref.and_then(|id| self.account_observations.terminal_disputes.get(&id)) != Some(event) {
            return Err(EconError::Conflict { what: "terminal dispute redelivery mismatch" });
        }
        if event.event_type == DomainEventType::RecoveryObserved && event.sequence <= self.seq
            && event.payload.str_field("disposition") == Ok("SPOT_INVENTORY_OBSERVED") {
            self.check_inventory_redelivery(event)?;
        }
        if event.event_type == DomainEventType::RecoveryObserved && event.sequence <= self.seq
            && event.payload.str_field("disposition") == Ok("EXTERNAL_ORDER_OBSERVED")
            && !self.account_observations.external_orders.values().any(|known| known == event) {
            return Err(EconError::Conflict { what: "external order redelivery differs from the recorded event" });
        }
        if event.event_type == DomainEventType::ClientRangeReserved && event.sequence <= self.seq {
            self.check_range_redelivery(event)?;
        }
        if event.event_id != event.compute_event_id() {
            return Err(EconError::InvalidInput(
                "event_id does not match event identity".into(),
            ));
        }
        if event.payload_digest != Digest::of_json(&event.payload) {
            return Err(EconError::InvalidInput(
                "payload digest does not match payload".into(),
            ));
        }
        if event.domain_id != self.config.descriptor.risk_domain {
            return Err(EconError::ModeViolation {
                expected: self.config.descriptor.risk_domain.as_str().to_string(),
                observed: event.domain_id.as_str().to_string(),
            });
        }
        if event.logical_run != self.config.logical_run {
            return Err(EconError::ModeViolation {
                expected: self.config.logical_run.as_str().to_string(),
                observed: event.logical_run.as_str().to_string(),
            });
        }
        let duplicate = |event: &DomainEvent| ReplayOutcome {
            event_id: event.event_id,
            sequence: event.sequence,
            stream_epoch: event.stream_epoch,
            disposition: ReplayDisposition::Duplicate,
        };
        if let Some(seen) = self
            .replay_seen
            .get(&(event.stream_epoch, event.sequence))
            .copied()
        {
            if seen == event.event_id {
                return Ok(duplicate(event));
            }
            return Err(EconError::DuplicateConflict {
                key: format!(
                    "replay event {}:{}",
                    event.stream_epoch, event.sequence
                ),
            });
        }
        if event.stream_epoch < self.stream_epoch {
            return Err(EconError::Conflict {
                what: "replay event from a superseded epoch",
            });
        }
        if event.sequence == self.seq {
            if self.last_event_id == Some(event.event_id) {
                return Ok(duplicate(event));
            }
            return Err(EconError::DuplicateConflict {
                key: format!("replay sequence {} already applied", event.sequence),
            });
        }
        if event.sequence <= self.seq {
            return Err(EconError::Conflict {
                what: "replay sequence regression",
            });
        }
        if event.sequence != self.seq + 1 {
            return Err(EconError::Conflict {
                what: "replay sequence gap",
            });
        }
        self.set_stream_epoch(event.stream_epoch);
        if event.auth_generation < self.auth_generation {
            return Err(EconError::StaleGeneration {
                expected: self.auth_generation,
                observed: event.auth_generation,
            });
        }
        if event.auth_generation > self.auth_generation {
            self.auth_generation = event.auth_generation;
        }
        self.replay_apply(event)?;
        if self.financial_revision != event.financial_revision {
            return Err(EconError::Conflict {
                what: "replayed financial revision mismatch",
            });
        }
        self.note_asset_event(event);
        self.record_usdm_economic_transition(event);
        self.seq = event.sequence;
        self.last_event_id = Some(event.event_id);
        self.replay_seen
            .insert((event.stream_epoch, event.sequence), event.event_id);
        Ok(ReplayOutcome {
            event_id: event.event_id,
            sequence: event.sequence,
            stream_epoch: event.stream_epoch,
            disposition: ReplayDisposition::Applied,
        })
    }

    fn replay_apply(&mut self, event: &DomainEvent) -> Result<()> {
        match event.event_type {
            #[cfg(feature = "local-covered-journal")]
            DomainEventType::LocalCoveredTransition => Err(EconError::Unsupported("separate local delivery history")),
            DomainEventType::PersonalMarketRegistered => self.replay_personal_market(event),
            DomainEventType::PersonalRequestChanged => self.replay_personal_request(event),
            DomainEventType::ClientRangeReserved => self.apply_client_range(event, false),
            DomainEventType::IntervalPairRegistered => self.apply_interval_pair(event),
            DomainEventType::RiskProtectionChanged=>self.replay_risk(event),
            DomainEventType::CapitalManagementInstalled => self.replay_capital_command(event),
            DomainEventType::PaperPerpMarginPolicyInstalled => {
                if event.sequence != 1 || self.config.descriptor.mode != Mode::Paper || !self.is_perp() || self.paper_margin_policy_recorded {
                    return Err(EconError::Conflict { what: "invalid opening Paper margin policy event" });
                }
                self.perp_params = PerpMarginParams::configured(Product::Perpetual, Some(&event.payload))?;
                self.paper_margin_policy_recorded = true;
                Ok(())
            }
            DomainEventType::DecisionAccepted => self.replay_decision_accepted(event),
            DomainEventType::DecisionRejected => self.replay_decision_rejected(event),
            DomainEventType::OrderInstalled => self.replay_order_installed(event),
            DomainEventType::ReservationReleased => {
                let order_id = event.order_ref.ok_or_else(|| {
                    EconError::InvalidJson("reservation event without order_ref".into())
                })?;
                if !self.orders.contains_key(&order_id) {
                    return Err(EconError::UnknownOrder {
                        id: order_id.hex(),
                    });
                }
                self.index_seal(event);
                Ok(())
            }
            DomainEventType::TransportInstalled => self.replay_transport_installed(event),
            DomainEventType::FillApplied => self.replay_fill_applied(event),
            DomainEventType::OrderTerminal => self.replay_order_terminal(event),
            DomainEventType::OrderAcknowledged => self.replay_order_acknowledged(event),
            DomainEventType::ConflictObserved => {
                let payload = &event.payload;
                if payload.get("code").and_then(Json::as_str) == Some("SAME_KEY_DIFFERENT_PAYLOAD") {
                    let first = self.decisions.get(payload.str_field("decision_key")?)
                        .ok_or(EconError::NotFound{what:"original conflicted decision"})?;
                    if let Some(detail) = payload.get("detail").filter(|v| v.get("observed_proposal").is_some()) {
                        let observed = DecisionProposal::from_json(detail.get("observed_proposal").unwrap())?;
                        if detail.str_field("first_payload_digest")? != first.payload_digest.hex()
                            || observed.payload_digest().hex() != detail.str_field("observed_payload_digest")?
                            || observed.payload_digest() == first.payload_digest
                            || event.strategy_instance.as_ref()!=Some(&observed.strategy_instance)
                            || observed.decision_key.as_string()!=payload.str_field("decision_key")? {
                            return Err(EconError::Conflict{what:"decision conflict evidence mismatch"});
                        }
                    }
                    self.account_observations.decision_conflicts.insert(Digest::of_json(payload), payload.clone());
                }
                Ok(())
            },
            DomainEventType::PersonalMaintenanceEnded => {
                self.validate_maintenance_end(&event.payload)?;
                self.clear_stop();
                Ok(())
            },
            DomainEventType::StopEffective => self.replay_stop(event),
            DomainEventType::ShutdownBoundaryRecorded => self.replay_shutdown_boundary(event),
            DomainEventType::RecoveryObserved => {
                match event.payload.get("disposition").and_then(Json::as_str) {
                    Some(paper_quote_fee::POSTED) => return self.replay_quote_fee(event),
                    Some(paper_quote_fee::REVERSED) => return self.replay_local_fee_reversal(event),
                    Some("HISTORICAL_INPUT_HELD") => return self.replay_historical_input(event, true),
                    Some("HISTORICAL_INPUT_APPLIED") => return self.replay_historical_input(event, false),
                    Some("ORDER_ARCHIVED") => return self.replay_archive_disposition(event, true),
                    Some("ORDER_REHYDRATED") => return self.replay_archive_disposition(event, false),
                    _ => {}
                }
                if self.replay_redemption(event)? { return Ok(()); }
                let pending_fact = event.payload.get("disposition").and_then(Json::as_str);
                if matches!(pending_fact, Some("FILL_PENDING_QUOTE" | "FILL_PENDING_TIME")) {
                    let observation = VenueReport::from_json(event.payload.get("observed").ok_or(EconError::NotFound{what:"fill quote evidence"})?)?;
                    let key=Self::fill_key(&observation)?;
                    let live_spot = self.live_spot_payments();
                    let (owner, original, stamp) = self.pending_fills.get_mut(&key)
                        .ok_or(EconError::NotFound { what: "original fill pending quote" })?;
                    if event.fill_ref != Some(key) || event.order_ref != Some(*owner)
                        || (pending_fact == Some("FILL_PENDING_QUOTE") && observation.gross_quote.is_none())
                        || !original.same_fill_economics(&observation)
                        || !(self.config.descriptor.product==Product::PredictionClaim || self.config.descriptor.mode.requires_native_consideration(self.config.descriptor.product)) {
                        return Err(EconError::Conflict{what:"invalid pending consideration evidence"});
                    }
                    stamp.replay(original, &observation, &event.payload, live_spot)?;
                    self.financial_revision+=1;
                    return Ok(());
                }
                if self.replay_account_observation(event)? { return Ok(()); }
                if event.payload.get("disposition").and_then(Json::as_str) == Some("FILL_PENDING") {
                    let (order, key, report) =
                        self.decode_pending(event.order_ref, &event.payload)?;
                    if event.fill_ref != Some(key) || self.pending_fills.contains_key(&key) {
                        return Err(EconError::Conflict {
                            what: "invalid pending fill identity",
                        });
                    }
                    *self.pending_instruments.entry(report.instrument.clone()).or_default()+=1;
                    self.pending_fills.insert(key, (order, report, event.sequence.into()));
                    self.financial_revision += 1;
                    self.update_local_position_claims(order);
                }
                Ok(())
            }
            DomainEventType::ReconciliationInstalled => self.replay_reconciliation(event),
            DomainEventType::OrderSent
            | DomainEventType::NoOrderRecorded => Err(EconError::Unsupported(
                "event type is not emitted by the economic core",
            )),
        }
    }

    fn replay_decision_rejected(&mut self, event: &DomainEvent) -> Result<()> {
        let payload = &event.payload;
        let key = payload.str_field("decision_key")?.to_string();
        let payload_digest = Digest::parse_hex(payload.str_field("payload_digest")?)?;
        let receipt = DecisionReceipt::from_json(
            payload
                .get("receipt")
                .ok_or_else(|| EconError::InvalidJson("missing rejected receipt".into()))?,
        )?;
        if receipt.decision_key != key {
            return Err(EconError::Conflict {
                what: "rejected decision receipt key mismatch",
            });
        }
        let mut legacy_identity_upgrade = false;
        if let Some(existing) = self.decisions.get(key.as_str()) {
            if existing.payload_digest != payload_digest || existing.receipt != receipt {
                return Err(EconError::DuplicateConflict {
                    key: format!("decision {key}"),
                });
            }
            if existing.original_proposal.is_some() {
                return Ok(());
            }
            legacy_identity_upgrade = true;
        }
        if legacy_identity_upgrade {
            // The decision was restored from a legacy state that lost the consumed-trigger
            // origin. Rebuild identity from this raw authoritative Journal event only.
            let _ = self.rebuild_legacy_decision_origin(&payload, &receipt, payload_digest, event)?;
            return Ok(());
        }
        let original_proposal = Self::verified_proposal(payload, &receipt, payload_digest, event.strategy_instance.as_ref())?;
        let unproven_origin = original_proposal.is_none();
        let key: Arc<str> = Arc::from(key);
        if let Some(proposal) = &original_proposal {
            let origin = decision_origin_digest(proposal);
            if self.decision_origins.get(&origin).is_some_and(|first| first != &key) {
                return Err(EconError::Conflict { what: "replayed decision origin conflict" });
            }
            self.decision_origins.insert(origin, key.clone());
        }
        self.decisions.insert(
            key,
            DecisionRecord {
                original_proposal,
                strategy: event.strategy_instance.clone().or_else(||receipt.order_refs.first().map(|order|order.strategy_instance.clone())),
                payload_digest,
                receipt,
            },
        );
        if unproven_origin {
            // Legacy journal payload without an embedded proposal: the trigger origin is
            // unknown, not "never executed"; expose the coverage gap instead of inventing it.
            self.recompute_unproven_decision_origins();
        }
        Ok(())
    }

    fn replay_order_behavior(&mut self, order_ref: &ApprovedOrderRef, opportunity: Option<String>) -> Result<()> {
            let intent = BehaviorIntent {
                strategy: order_ref.strategy_instance.clone(),
                scope: ScopeId::new(format!(
                    "{}-{}",
                    order_ref.venue.as_str(),
                    order_ref.instrument.as_str()
                ))?,
                order: Some(order_ref.logical_order_id),
                asset: self
                    .instrument_base(&order_ref.instrument)
                    .ok_or(EconError::NotFound {
                        what: "order reference instrument",
                    })?
                    .clone(),
                side: order_ref.side,
                opportunity,
            };
            if self.behavior.applicable(&intent) {
                let deltas = self.behavior.prepare(&intent)?;
                self.behavior.validate(&deltas, &intent)?;
                self.behavior.commit(&deltas, &intent)?;
            }
        Ok(())
    }

    fn replay_decision_accepted(&mut self, event: &DomainEvent) -> Result<()> {
        let payload = &event.payload;
        let key = payload.str_field("decision_key")?.to_string();
        let payload_digest = Digest::parse_hex(payload.str_field("payload_digest")?)?;
        let receipt = DecisionReceipt::from_json(
            payload
                .get("receipt")
                .ok_or_else(|| EconError::InvalidJson("missing accepted receipt".into()))?,
        )?;
        if receipt.decision_key != key {
            return Err(EconError::Conflict {
                what: "accepted decision receipt key mismatch",
            });
        }
        if receipt.disposition != Disposition::Accepted {
            return Err(EconError::Conflict {
                what: "accepted event carries a non-accepted receipt",
            });
        }
        if receipt.order_refs.iter().any(|r| self.paper_quote_fee_pending(&r.strategy_instance)) {
            return Err(EconError::Conflict { what: "order while PAPER fee unresolved" });
        }
        let expected_cursor = event.sequence + receipt.order_refs.len() as u64;
        if receipt.accepted_cursor != expected_cursor {
            return Err(EconError::Conflict {
                what: "accepted receipt cursor mismatch",
            });
        }
        let mut legacy_identity_upgrade = false;
        if let Some(existing) = self.decisions.get(key.as_str()) {
            if existing.payload_digest != payload_digest || existing.receipt != receipt {
                return Err(EconError::DuplicateConflict {
                    key: format!("decision {key}"),
                });
            }
            if existing.original_proposal.is_some() {
                return Ok(());
            }
            legacy_identity_upgrade = true;
        }
        if legacy_identity_upgrade {
            // The decision was restored from a legacy state that lost the consumed-trigger
            // origin. Rebuild identity from this raw authoritative Journal event only.
            let _ = self.rebuild_legacy_decision_origin(&payload, &receipt, payload_digest, event)?;
            return Ok(());
        }
        let original_proposal = Self::verified_proposal(payload, &receipt, payload_digest, event.strategy_instance.as_ref())?;
        let source = original_proposal.as_ref().map(|p| (&p.strategy_instance, p.decision_key.strategy_version.as_str()));
        if self.client_ranges.is_some() && !receipt.order_refs.is_empty() && source.is_none() {
            return Err(EconError::Conflict { what: "missing range-bound strategy proposal" });
        }
        let next = self.replay_client_batch(&receipt.order_refs, source)?;
        if (self.client_ranges.is_some() || payload.get("next_client_ordinal").is_some())
            && payload.uint_field::<u64>("next_client_ordinal")? != next {
            return Err(EconError::Conflict { what: "accepted client ordinal mismatch" });
        }
        let proof = self.replay_independent_spot(event, original_proposal.as_ref())?;
        self.replay_capital_order_owner(event, &receipt,
            proof.as_ref(),
        )?;
        if let Some(rows) = payload.get("cancellations") {
            let rows = rows
                .as_array()
                .ok_or_else(|| EconError::InvalidJson("cancellations array required".into()))?;
            for row in rows {
                let id = LogicalOrderId(Digest::parse_hex(row.str_field("target")?)?);
                if self.orders.changes.unproven_cancel_origins.contains(&id)
                    || self.operator_cancel_key_used(&key, &id)
                {
                    return Err(EconError::Conflict { what: "cancel target or attempt lacks authorization" });
                }
                let mut order = self.orders.get_mut(&id).ok_or(EconError::NotFound {
                    what: "cancel target",
                })?;
                if event.strategy_instance.as_ref() != Some(&order.strategy)
                    || event.auth_generation != order.auth_generation
                {
                    return Err(EconError::Conflict {
                        what: "cancel decision does not match target grant",
                    });
                }
                crate::cancel::replay_attempt(&mut order, row, &key, &self.config.descriptor.account)?;
            }
        }
        self.replay_draw(&receipt.order_refs, payload)?;
        for order_ref in &receipt.order_refs {
            self.reserve_for_order_ref(order_ref)?;
            self.pending_installs.insert(order_ref.logical_order_id);
        }
        for order_ref in &receipt.order_refs {
            self.replay_order_behavior(order_ref,Some(payload.get("opportunity_occurrence").and_then(Json::as_str).unwrap_or(&key).to_owned()))?;
        }
        self.financial_revision += 1;
        self.next_client_ordinal = next;
        let unproven_origin = original_proposal.is_none();
        let key: Arc<str> = Arc::from(key);
        if let Some(proposal) = &original_proposal {
            let origin = decision_origin_digest(proposal);
            if self.decision_origins.get(&origin).is_some_and(|first| first != &key) {
                return Err(EconError::Conflict { what: "replayed decision origin conflict" });
            }
            self.decision_origins.insert(origin, key.clone());
        }
        self.decisions.insert(
            key,
            DecisionRecord {
                original_proposal,
                strategy: event.strategy_instance.clone().or_else(||receipt.order_refs.first().map(|order|order.strategy_instance.clone())),
                payload_digest,
                receipt,
            },
        );
        if unproven_origin {
            // Legacy journal payload without an embedded proposal: the trigger origin is
            // unknown, not "never executed"; expose the coverage gap instead of inventing it.
            self.recompute_unproven_decision_origins();
        }
        Ok(())
    }

    /// Rebuild the consumed-trigger identity of a resident legacy decision from the raw
    /// authoritative Journal event (contract §06a "旧 state/1 仅 identity，从权威原始
    /// Journal event 精确重建"). Only the additive in-memory origin index and the record's
    /// proposal evidence are updated: no receipt, cursor, reservation or order is replayed,
    /// and a payload that predates embedded proposals leaves the identity unproven instead
    /// of fabricating an origin.
    fn rebuild_legacy_decision_origin(
        &mut self,
        payload: &Json,
        receipt: &DecisionReceipt,
        payload_digest: Digest,
        event: &DomainEvent,
    ) -> Result<bool> {
        let Some(proposal) =
            Self::verified_proposal(payload, receipt, payload_digest, event.strategy_instance.as_ref())?
        else {
            return Ok(false);
        };
        let key = receipt.decision_key.clone();
        let key_arc: Arc<str> = match self.decisions.get_key_value(key.as_str()) {
            Some((shared, record)) => {
                if record.payload_digest != payload_digest || record.receipt != *receipt {
                    return Err(EconError::Conflict { what: "legacy proposal differs from the resident receipt or digest" });
                }
                if let Some(existing) = &record.original_proposal {
                    return if existing == &proposal { Ok(false) } else {
                        Err(EconError::Conflict { what: "cannot replace a verified original proposal" })
                    };
                }
                Arc::clone(shared)
            },
            None => return Err(EconError::NotFound { what: "resident legacy decision" }),
        };
        let origin = decision_origin_digest(&proposal);
        if let Some(first) = self.decision_origins.get(&origin) {
            if first.as_ref() != key_arc.as_ref() {
                return Err(EconError::DuplicateConflict {
                    key: format!("decision origin {}", origin.hex()),
                });
            }
        } else {
            self.decision_origins.insert(origin, Arc::clone(&key_arc));
        }
        if let Some(record) = self.decisions.get_mut(key.as_str()) {
            record.original_proposal = Some(proposal);
        }
        self.recompute_unproven_decision_origins();
        Ok(true)
    }

    /// Identity-only rebuild evidence from raw authoritative Journal events.
    ///
    /// Restart/backfill entry for legacy states that lost additive identity evidence: the
    /// canonical full-fact digests and consumed-trigger origins are re-derived **only** from
    /// verified raw durable events, never fabricated and never applied as economics. An
    /// identity absent from the resident state is counted, not invented.
    pub fn rebuild_identity_from_events(
        &mut self,
        events: &[DomainEvent],
    ) -> Result<IdentityRebuildSummary> {
        #[cfg(feature = "local-covered-journal")]
        if events.iter().any(|e| e.event_type == DomainEventType::LocalCoveredTransition) {
            return Err(EconError::Unsupported("separate local delivery history"));
        }
        let mut summary = IdentityRebuildSummary::default();
        for event in events {
            if event.event_id != event.compute_event_id() {
                return Err(EconError::InvalidInput(
                    "event_id does not match event identity".into(),
                ));
            }
            if event.payload_digest != Digest::of_json(&event.payload) {
                return Err(EconError::InvalidInput(
                    "payload digest does not match payload".into(),
                ));
            }
            if event.domain_id != self.config.descriptor.risk_domain {
                return Err(EconError::ModeViolation {
                    expected: self.config.descriptor.risk_domain.as_str().to_string(),
                    observed: event.domain_id.as_str().to_string(),
                });
            }
            summary.events_considered += 1;
            match event.event_type {
                DomainEventType::DecisionAccepted | DomainEventType::DecisionRejected => {
                    let key = event.payload.str_field("decision_key")?.to_string();
                    let payload_digest =
                        Digest::parse_hex(event.payload.str_field("payload_digest")?)?;
                    let receipt = DecisionReceipt::from_json(
                        event
                            .payload
                            .get("receipt")
                            .ok_or_else(|| EconError::InvalidJson("missing receipt".into()))?,
                    )?;
                    match self.decisions.get(key.as_str()) {
                        Some(record)
                            if record.payload_digest == payload_digest
                                && record.receipt == receipt =>
                        {
                            if record.original_proposal.is_none()
                                && self.rebuild_legacy_decision_origin(
                                    &event.payload,
                                    &receipt,
                                    payload_digest,
                                    event,
                                )?
                            {
                                summary.decision_proposals_rebuilt += 1;
                            }
                        }
                        Some(_) => {
                            return Err(EconError::DuplicateConflict {
                                key: format!("decision {key}"),
                            })
                        }
                        None => summary.identities_absent_from_state += 1,
                    }
                }
                DomainEventType::ReservationReleased if event.logical_run == self.config.logical_run
                    && event.sequence <= self.seq => self.index_seal(event),
                DomainEventType::TransportInstalled => {
                    let fact = TransportFact::from_json(&event.payload)?;
                    let key = (fact.writer_id.clone(), fact.writer_sequence);
                    let digest = fact.content_digest();
                    match self.transport_seen.get(&key) {
                        Some(Some(seen)) if *seen == digest => {}
                        Some(Some(_)) => {
                            return Err(EconError::DuplicateConflict {
                                key: format!("transport {}:{}", key.0, key.1),
                            })
                        }
                        Some(None) => {
                            self.transport_seen.insert(key, Some(digest));
                            summary.transport_digests_rebuilt += 1;
                        }
                        None => summary.identities_absent_from_state += 1,
                    }
                    if fact.kind == crate::event::TransportKind::ProvenNotSent
                        && event.logical_run == self.config.logical_run && event.sequence <= self.seq
                    {
                        if let Some(order) = self.orders.get(&fact.logical_order_id).cloned() {
                            self.index_unsent(&order, &fact, event);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(summary)
    }

    fn replay_order_installed(&mut self, event: &DomainEvent) -> Result<()> {
        let order = self.order_from_installed_event(event)?;
        if let Some(existing) = self.orders.get(&order.id) {
            // Identical event redelivery already returned at the replay
            // sequence gate. A second managed Spot installation would
            // detach this order from the accepted decision cursor.
            if existing != &order || (self.config.descriptor.mode.uses_native_venue()
                && order.product == Product::Spot && self.capital.order_owner(&order.id).is_some()) {
                return Err(EconError::DuplicateConflict {
                    key: format!("order {}", order.id.hex()),
                });
            }
        } else {
            if let Some(id) = event.payload.config_str("request_id")? {
                self.verify_personal_install(id, &order, event)?;
            } else {
            let decision_key = event.payload.str_field("decision_key")?;
            let record = self.decisions.get(decision_key).ok_or(EconError::Conflict {
                what: "order event without its accepted decision",
            })?;
            self.check_independent_install(&order, record, event)?;
            if !record.receipt.order_refs.iter().any(|reference| {
                reference.logical_order_id == order.id && reference.native_order == order.native_order
                    && reference.client_order_id == order.client_order_id
                    && reference.strategy_instance == order.strategy
                    && reference.auth_generation == order.auth_generation
                    && reference.perp_estimate == order.perp_estimate
                    && reference.close_authority_ref == order.close_authority_ref
            }) {
                return Err(EconError::Conflict {
                    what: "installed order terms disagree with the accepted decision",
                });
            }
            }
            self.ledger.ensure_strategy(&order.strategy);
            if (self.position_inventory.is_some() && order.product == Product::PredictionClaim)
                || (self.personal_book.as_ref() == Some(&order.strategy) && !self.is_perp()) {
                self.ledger.restore_managed_lot_basis(&order.strategy)?;
            }
            self.client_index
                .insert(order.client_order_id.as_str().to_string(), order.id);
            self.pending_installs.remove(&order.id);
            if event.payload.get("request_id").is_none() {
                self.index_strategy_order(&order);
                self.index_replayed_approval(&order, event.payload.str_field("decision_key")?);
            }
            self.orders.insert(order.id, order);
        }
        Ok(())
    }

    fn replay_transport_installed(&mut self, event: &DomainEvent) -> Result<()> {
        let fact = TransportFact::from_json(&event.payload)?;
        let order_id = event
            .order_ref
            .ok_or_else(|| EconError::InvalidJson("transport event without order_ref".into()))?;
        if fact.logical_order_id != order_id {
            return Err(EconError::Conflict {
                what: "transport fact order mismatch",
            });
        }
        self.check_refusal_event(&fact, event)?;
        let key = (fact.writer_id.clone(), fact.writer_sequence);
        let digest = fact.content_digest();
        if let Some(seen) = self.transport_seen.get(&key) {
            return Self::verify_transport_duplicate(&key, *seen, digest);
        }
        let last = self
            .writer_sequences
            .get(&fact.writer_id)
            .copied()
            .unwrap_or(0);
        if fact.writer_sequence <= last && last > 0 {
            return Err(EconError::Conflict {
                what: "replayed writer sequence regression",
            });
        }
        self.check_unsent_transport(&fact, Some(event))?;
        let mut order = self
            .orders
            .remove(&order_id)
            .ok_or(EconError::UnknownOrder { id: order_id.hex() })?;
        let result = (|| -> Result<()> {
            self.apply_order_transport(&mut order, &fact, &event.logical_time, &event.mono_time)?;
            if fact.kind == crate::event::TransportKind::ProvenNotSent {
                self.release_order_reservation(&mut order)?;
                self.behavior.release_order(order.id);
            }
            self.transport_seen.insert(key, Some(digest));
            self.writer_sequences
                .insert(fact.writer_id.clone(), fact.writer_sequence);
            self.index_unsent(&order, &fact, event);
            self.financial_revision += 1;
            Ok(())
        })();
        self.orders.insert(order_id, order);
        self.update_local_position_claims(order_id);
        result
    }

    fn replay_fill_applied(&mut self, event: &DomainEvent) -> Result<()> {
        let order_id = event
            .order_ref
            .ok_or_else(|| EconError::InvalidJson("fill event without order_ref".into()))?;
        let report = VenueReport::from_json(
            event
                .payload
                .get("report")
                .ok_or_else(|| EconError::InvalidJson("fill event without report".into()))?,
        )?;
        self.validate_claim_proof(&report)?;
        let native_trade_id = report
            .native_trade_id
            .clone()
            .ok_or_else(|| EconError::InvalidJson("replayed fill without native id".into()))?;
        let composite = crate::ids::NativeFillKey {
            venue: report.venue.clone(),
            account: report.account.clone(),
            instrument: report.instrument.clone(),
            native_trade_id: native_trade_id.clone(),
        }
        .digest();
        if event.fill_ref != Some(composite) {
            return Err(EconError::Conflict {
                what: "fill event native identity mismatch",
            });
        }
        if self.pending_fills.get(&composite)
            .is_some_and(|(owner, original, _)| *owner != order_id || original != &report)
        {
            return Err(EconError::Conflict { what: "journal fill differs from pending observation" });
        }
        if let Some(indexed) = self.fill_index.get(&composite) {
            if indexed != &order_id {
                return Err(EconError::DuplicateConflict {
                    key: format!("native fill {native_trade_id}"),
                });
            }
            return Err(EconError::Conflict {
                what: "duplicate fill at a new Journal sequence",
            });
        }
        let mut order = self
            .orders
            .remove(&order_id)
            .ok_or(EconError::UnknownOrder { id: order_id.hex() })?;
        if order.client_order_id.as_str() != report.client_order_id
            || report.account != self.config.descriptor.account
        {
            self.orders.insert(order_id, order);
            return Err(EconError::Conflict {
                what: "replayed fill ownership mismatch",
            });
        }
        if event.payload.get(paper_quote_fee::HOLD).is_some()
            && (event.strategy_instance.as_ref() != Some(&order.strategy) || event.attempt_ref != order.attempt_id) {
            self.orders.insert(order_id, order);
            return Err(EconError::Conflict { what: "unverified pending PAPER fee owner" });
        }
        let result = self
            .stage_order_fill(&mut order, &report)
            .and_then(|staged| {
                self.post_fill(
                    &mut order,
                    staged,
                    &report,
                    composite,
                    event.payload.get("terminal_release").is_some(),
                    Some(&event.payload),
                    false,
                    event.payload.get(paper_quote_fee::HOLD).is_some(),
                )
            });
        self.orders.insert(order_id, order);
        self.update_local_position_claims(order_id);
        result?;
        self.financial_revision += 1;
        self.index_report_order(&report, order_id);
        self.installed_reports.insert(report.report_digest());
        Ok(())
    }

    fn replay_order_terminal(&mut self, event: &DomainEvent) -> Result<()> {
        let order_id = event
            .order_ref
            .ok_or_else(|| EconError::InvalidJson("terminal event without order_ref".into()))?;
        if self.terminal_disputed(&order_id) {
            return Err(EconError::Conflict { what: "terminal release after dispute" });
        }
        let payload = &event.payload;
        let state = order_state_parse(payload.str_field("state")?)?;
        let filled_qty = Cash::parse(payload.str_field("filled_qty")?)?;
        let recorded_released = Cash::parse(payload.str_field("released")?)?;
        let report = VenueReport::from_json(
            payload
                .get("report")
                .ok_or_else(|| EconError::InvalidJson("terminal event without report".into()))?,
        )?;
        if crate::oms::zero_rejection_provenance(&report) {
            let order = self.order(&order_id).ok_or(EconError::UnknownOrder { id: order_id.hex() })?;
            self.verify_zero_rejection(order, &report)?;
            let mut rejected = order.clone();
            if !rejected.apply_report(&report)? || state != OrderState::Rejected || !filled_qty.is_zero()
                || self.financial_revision.checked_add(1) != Some(event.financial_revision)
                || event.attempt_ref != order.attempt_id || event.fill_ref.is_some()
                || event.strategy_instance.as_ref() != Some(&order.strategy)
                || *payload != self.terminal_event_payload(&rejected, recorded_released, &report) {
                return Err(EconError::Conflict { what: "invalid signed rejection receipt" });
            }
        }
        if matches!(
            report.kind,
            VenueReportKind::PartiallyFilled | VenueReportKind::Filled
        ) && (self.fill_index.get(&Self::fill_key(&report)?) != Some(&order_id)
            || self.live_claims() && self.order(&order_id)
                .and_then(|order| self.match_settled_fill(order, &report)).is_none())
        {
            return Err(EconError::Conflict {
                what: "terminal fill lacks a settled Journal predecessor",
            });
        }
        let mut order = self
            .orders
            .remove(&order_id)
            .ok_or(EconError::UnknownOrder { id: order_id.hex() })?;
        let already_applied = self.financial_revision == event.financial_revision;
        let result = (|| -> Result<()> {
            // A terminal-only report (cancel/reject/expire) has no separate fill event;
            // applying it here reconstructs the exact live order terminal state first.
            if order.state != state || (!already_applied
                && !matches!(report.kind, VenueReportKind::PartiallyFilled | VenueReportKind::Filled)) {
                if already_applied {
                    return Err(EconError::Conflict {
                        what: "folded terminal order state mismatch",
                    });
                }
                let new_report = if state == OrderState::Filled && report.kind == VenueReportKind::Filled
                    && order.buy_budget.is_some() && order.product == Product::Spot
                {
                    self.verify_quote_completion(&order, &report, filled_qty)?;
                    order.transition(OrderState::Filled)?;
                    order.terminal_cumulative_qty = Some(filled_qty);
                    true
                } else {
                    self.apply_non_fill_report(&mut order, &report)?
                };
                if !new_report || order.state != state {
                    return Err(EconError::Conflict {
                        what: "replayed terminal report state mismatch",
                    });
                }
            }
            if order.filled_qty != filled_qty {
                return Err(EconError::Conflict {
                    what: "replayed terminal filled quantity mismatch",
                });
            }
            if already_applied {
                if order.released < recorded_released
                    || !(order.reserved_cash.is_zero() && order.reserved_qty.is_zero())
                {
                    return Err(EconError::Conflict {
                        what: "folded terminal order not released",
                    });
                }
            } else {
                if !order.terminal_fills_complete() {
                    return Err(EconError::Conflict { what: "terminal release with outstanding execution" });
                }
                let released = self.release_order_reservation(&mut order)?;
                if released != recorded_released {
                    return Err(EconError::Conflict {
                        what: "replayed terminal release mismatch",
                    });
                }
                self.financial_revision += 1;
            }
            self.note_quote_terminal(&order, event)
        })();
        let order_id = order.id;
        self.orders.insert(order_id, order);
        self.update_local_position_claims(order_id);
        result?;
        self.index_report_order(&report, order_id);
        self.installed_reports.insert(report.report_digest());
        Ok(())
    }

    fn replay_order_acknowledged(&mut self, event: &DomainEvent) -> Result<()> {
        let order_id = event
            .order_ref
            .ok_or_else(|| EconError::InvalidJson("ack event without order_ref".into()))?;
        let payload = &event.payload;
        let state = order_state_parse(payload.str_field("state")?)?;
        let report = VenueReport::from_json(
            payload
                .get("report")
                .ok_or_else(|| EconError::InvalidJson("ack event without report".into()))?,
        )?;
        if crate::oms::zero_rejection_provenance(&report) {
            return Err(EconError::Conflict { what: "signed rejection cannot be acknowledged as working" });
        }
        let already_applied = self.financial_revision == event.financial_revision;
        if self.terminal_disputed(&order_id)
            && matches!(report.kind, VenueReportKind::Canceled | VenueReportKind::Expired
                | VenueReportKind::Rejected | VenueReportKind::FilledCumulative) {
            return Err(EconError::Conflict { what: "terminal overwrite after dispute" });
        }
        let mut order = self
            .orders
            .remove(&order_id)
            .ok_or(EconError::UnknownOrder { id: order_id.hex() })?;
        let result = (|| -> Result<()> {
            if already_applied {
                if order.state != state
                    || (!report.venue_order_id.is_empty() && order.venue_order_id.as_deref() != Some(report.venue_order_id.as_str()))
                {
                    return Err(EconError::Conflict {
                        what: "folded ack order state mismatch",
                    });
                }
            } else {
                let new_report = self.apply_non_fill_report(&mut order, &report)?;
                if !new_report || order.state != state {
                    return Err(EconError::Conflict {
                        what: "replayed ack report state mismatch",
                    });
                }
                if payload.get("perp_remaining_estimated_qty").is_some()
                    && *payload != self.acknowledgment_event_payload(&order, &report)
                {
                    return Err(EconError::Conflict { what: "replayed USD-M revaluation differs from its durable receipt" });
                }
                self.financial_revision += 1;
            }
            Ok(())
        })();
        self.orders.insert(order_id, order);
        self.update_local_position_claims(order_id);
        result?;
        self.index_report_order(&report, order_id);
        self.installed_reports.insert(report.report_digest());
        Ok(())
    }

    fn replay_stop(&mut self, event: &DomainEvent) -> Result<()> {
        let reason = event.payload.str_field("reason")?.to_string();
        if let Some(detail) = event.payload.get("paper_perp_maintenance_breach") {
            self.perp_params = self.replay_paper_breach(event, detail)?;
            self.paper_maintenance_breach = Some(detail.clone());
        }
        if event.payload.get("command_id").is_some() || event.payload.get("scope").is_some() {
            if event.payload.uint_field::<u64>("auth_generation")? != event.auth_generation
                || self.stopped && !(self.stop_reason().is_some_and(Self::maintenance_stop)
                    && !Self::maintenance_stop(&reason))
            { return Err(EconError::Conflict { what: "invalid STOP command transition" }); }
            self.stop_commands.record(event.payload.str_field("scope")?, event.payload.str_field("command_id")?,
                &reason, event.sequence, (event.stream_epoch, event.auth_generation, &event.mono_time.boot_namespace))?;
        }
        if self.stopped && self.stop_reason.as_deref() == Some(reason.as_str()) {
            return Ok(());
        }
        self.stopped = true;
        self.stop_reason = Some(reason);
        self.stop_effective_event = Some(event.sequence);
        Ok(())
    }
}

/// Compare the durable payload with the payload a replay recomputed.
fn payload_matches(recorded: &Json, recomputed: &Json) -> bool {
    recorded == recomputed
}

fn order_state_parse(text: &str) -> Result<OrderState> {
    Ok(match text {
        "INSTALLED" => OrderState::Installed,
        "SENT" => OrderState::Sent,
        "ACKED" => OrderState::Acked,
        "PARTIALLY_FILLED" => OrderState::PartiallyFilled,
        "FILLED" => OrderState::Filled,
        "CANCELED" => OrderState::Canceled,
        "REJECTED" => OrderState::Rejected,
        "EXPIRED" => OrderState::Expired,
        "PROVEN_NOT_SENT" => OrderState::ProvenNotSent,
        "UNKNOWN" => OrderState::Unknown,
        other => return Err(EconError::InvalidInput(format!("unknown order state {other}"))),
    })
}

/// Helper used by tests and adapters to build a minimal descriptor.
pub fn descriptor_for(
    domain: &str,
    risk_domain: &str,
    mode: Mode,
    venue: &str,
    account: &str,
    instrument: &str,
    product: Product,
    assets: &[&str],
) -> Result<DomainDescriptor> {
    Ok(DomainDescriptor {
        spot_fees: SpotFeePolicy::Quote,
        domain_id: DomainId::new(domain)?,
        risk_domain: RiskDomainId::new(risk_domain)?,
        mode,
        product,
        venue: VenueId::new(venue)?,
        instrument: InstrumentId::new(instrument)?,
        account: crate::ids::AccountId::new(account)?,
        settlement_assets: assets
            .iter()
            .map(|a| AssetId::new(*a))
            .collect::<Result<_>>()?,
        contract_revision: "2.1".into(),
        stream_epoch: 1,
    })
}

/// Fixed cut reference helper for tests and replay adapters.
pub fn cut_ref(scope: &str, seq: u64, timeline: &TimelineId) -> Result<ExactCutRef> {
    Ok(ExactCutRef {
        scope: ScopeId::new(scope)?,
        source_generation: 1,
        apply_sequence: seq,
        source_identity: format!("{scope}:{seq}"),
        schedule_digest: Digest::of(b"schedule"),
        rules_version: "rules-1".into(),
        occurred_at_ns: Some(seq as i64),
        received_at_ns: seq as i64,
        available_at_ns: seq as i64,
        logical_time: LogicalTime::new(timeline.clone(), seq as i64),
        original_deadline_ns: seq as i64 + 5_000_000_000,
    })
}

/// Convenience constructor for a proposal in tests/tools.
#[allow(clippy::too_many_arguments)]
pub fn proposal_for(
    decision_key: crate::ids::DecisionKey,
    trigger: crate::ids::TriggerKey,
    cut: ExactCutRef,
    strategy: StrategyId,
    logical_run: LogicalRunId,
    auth_generation: u64,
    predecessor_revision: u64,
    actions: Vec<Action>,
) -> DecisionProposal {
    DecisionProposal {
        position_guard: None,
        perp_options: Vec::new(),
        decision_key,
        trigger_key: trigger,
        cut_ref: cut,
        predecessor_revision,
        state_before_ref: Digest::ZERO,
        proposed_state_after_ref: Digest::of(b"after"),
        dependencies: Vec::new(),
        actions,
        strategy_instance: strategy,
        logical_run,
        auth_generation,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Action, VenueReport};
    use crate::ids::{DecisionKey, DecisionSlot, TriggerKey};
    use crate::time::{AuthorityClock, AuthorityClockHandle, LogicalTime, TimelineId};

    include!("compact_recovery_image_tests.rs");
    include!("archive_parity_tests.rs");
    include!("client_range_tests.rs");
    include!("spot_settlement_tests.rs");
    include!("claim_fifo_tests.rs");
    include!("shutdown_tests.rs");
    include!("terminal_evidence_tests.rs");
    include!("cancel_refusal_tests.rs");
    include!("cancel_binding_tests.rs");
    include!("prediction_recovery_tests.rs");
    include!("perp_value_tests.rs");

    struct Fixture {
        core: EconomicCore,
        strategy: StrategyId,
        timeline: TimelineId,
        logical: LogicalTime,
        mono: MonoTime,
    }

    #[test]
    fn direct_lot_change_cannot_leave_a_stale_admission_limit() {
        let mut f = fixture_in(Mode::LiveControlled, "binance");
        f.core.config.capital = CapitalAuthorization::fixed(Cash::parse("1000").unwrap());
        f.core.restore_managed_lot_basis(&f.strategy).unwrap();
        let amount = Cash::parse("900").unwrap();
        let check = |core: &EconomicCore| core.check_capital(
            &f.strategy, amount, amount, Cash::ZERO, RiskView::default());
        assert!(check(&f.core).is_ok());
        f.core.ledger_mut().strategy_mut(&f.strategy).unwrap().lots[0].cost = Cash::parse("101").unwrap();
        assert!(check(&f.core).is_err());
    }

    #[test]
    fn adaptive_book_snapshot_includes_only_settled_basis_and_known_projection() {
        use crate::strategy::{EconomicField as F, EconomicInputs};
        let mut f=fixture();
        f.core.restore_managed_lot_basis(&f.strategy).unwrap();
        let i=&f.core.config.descriptor.instrument;
        let q=&f.core.config.quote;
        let p=f.core.strategy_position(&f.strategy,i).unwrap();
        let v=EconomicInputs::capture(&f.core,&f.strategy,i,q,p).unwrap();
        assert_eq!(v.read(F::AverageEntry),Some(Cash::parse("100").unwrap().raw()));
        assert_eq!(v.read(F::CostBasis),v.read(F::AverageEntry));
        assert_eq!(v.read(F::Reserved),Some(0));
        assert_eq!(v.read(F::GrossOpen),Some(0));
        assert_eq!(v.read(F::QuoteFeesPaid),Some(0));
        assert_eq!(v.read(F::SettledFunding),None);
        let marked=v.marked(&f.core,&f.strategy,i,q,p.0,Some(Price::parse("110").unwrap()));
        assert_eq!(marked.read(F::ScopeEquity),Some(Cash::parse("6110").unwrap().raw()));
        assert_eq!(marked.read(F::Unrealized),Some(Cash::parse("10").unwrap().raw()));
        assert_eq!(v.read(F::Unrealized),None);
        assert_eq!(EconomicInputs::decode(&v.json()),Some(v));
        let u=EconomicInputs::capture(&f.core,&f.strategy,i,q,(p.0,None)).unwrap();
        assert_eq!(u.read(F::PendingNet),None);
        assert_eq!(u.read(F::Projected),None);
    }

    fn fixture() -> Fixture {
        fixture_in(Mode::Paper, "sim")
    }

    include!("order_lifecycle_probe.rs");
    include!("paper_quote_fee_tests.rs");

    #[test]
    fn legacy_bindings_preserve_mode_and_exact_native_name_after_restore() {
        for (name, expected) in [
            ("binance", MarketBindings::Symbols),
            ("binance-spot", MarketBindings::None),
            ("other", MarketBindings::None),
        ] {
            let f = fixture_in(Mode::LiveControlled, name);
            let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
            for core in [&f.core, &restored] {
                assert_eq!(core.profile.markets, expected);
                assert!(!core.live_spot_payments());
                assert!(!core.live_claims());
                assert!(core.profile.posting_product(Product::Perpetual, Product::Spot).is_err());
                assert!(core.profile.posting_product(Product::Spot, Product::PredictionClaim).is_err());
            }
        }
        for (mode, venue, native) in [
            (Mode::LiveControlled, "polymarket", true),
            (Mode::LiveControlled, "pm-alias", false),
            (Mode::Paper, "polymarket", false),
            (Mode::Backtest, "polymarket", false),
        ] {
            let f = fixture_in(mode, "sim");
            let mut cfg = f.core.config().clone();
            cfg.descriptor.product = Product::PredictionClaim;
            cfg.descriptor.venue = VenueId::new(venue).unwrap();
            cfg.descriptor.instrument = InstrumentId::new("yes-1").unwrap();
            cfg.base = AssetId::new("yes-1").unwrap();
            cfg.quote = AssetId::new("pUSD").unwrap();
            cfg.descriptor.settlement_assets = vec![cfg.base.clone(), cfg.quote.clone()];
            let core = EconomicCore::new(cfg, f.timeline).unwrap();
            let restored = EconomicCore::from_state_json(&core.to_state_json()).unwrap();
            assert_eq!(core.live_claims(), native);
            assert_eq!(restored.live_claims(), native);
            assert!(!restored.live_spot_payments());
        }
    }

    fn fixture_in(mode: Mode, venue: &str) -> Fixture {
        fixture_for(mode, venue, Product::Spot)
    }

    fn fixture_for(mode: Mode, venue: &str, product: Product) -> Fixture {
        fixture_with_inventory(mode, venue, product, product == Product::Spot)
    }

    fn fixture_with_inventory(mode: Mode, venue: &str, product: Product, inventory: bool) -> Fixture {
        let timeline = TimelineId::new("tl-test").unwrap();
        let descriptor = descriptor_for(
            "dom-sim",
            "risk-sim",
            mode,
            venue,
            "acct-sim",
            "BTCUSDT",
            product,
            &["BTC", "USDT"],
        )
        .unwrap();
        let config = EconomicCoreConfig {
            descriptor,
            base: AssetId::new("BTC").unwrap(),
            quote: AssetId::new("USDT").unwrap(),
            fee_bps: Bps(10),
            limits: RiskLimits {
                max_order_notional: Cash::parse("10000").unwrap(),
                min_order_notional: Cash::parse("1").unwrap(),
                max_in_flight_notional: Cash::parse("20000").unwrap(),
                max_open_orders: 8,
                max_position_notional: Cash::ZERO,
                max_account_position_notional: Cash::ZERO,
                price_band_bps: Some(Bps::ONE_HUNDRED_PERCENT),
            },
            capital: CapitalAuthorization::fixed(Cash::parse("10000").unwrap()),
            client_namespace: "acct.run".into(),
            logical_run: LogicalRunId::new("run-1").unwrap(),
            next_client_ordinal: 1,
            order_deadline_ns: 5_000_000_000,
            risk_contract_version: "risk/1".into(),
        };
        let mut core = EconomicCore::new(config, timeline.clone()).unwrap();
        core.install_balance(&AssetId::new("USDT").unwrap(), Cash::parse("10000").unwrap())
            .unwrap();
        core.install_balance(&AssetId::new("BTC").unwrap(), Cash::parse("5").unwrap())
            .unwrap();
        let strategy = StrategyId::new("s1").unwrap();
        core.allocate(&strategy, &AssetId::new("USDT").unwrap(), Cash::parse("6000").unwrap())
            .unwrap();
        if inventory {
            core.allocate_inventory(
                &strategy,
                &AssetId::new("BTC").unwrap(),
                Cash::parse("1").unwrap(),
                Cash::parse("100").unwrap(),
            )
            .unwrap();
        }
        let clock = AuthorityClockHandle::new("boot-test");
        let mono = clock.now();
        Fixture {
            core,
            strategy,
            logical: LogicalTime::new(timeline.clone(), 1000),
            mono,
            timeline,
        }
    }

    fn make_proposal(fixture: &Fixture, slot: u32, side: Side, price: &str, qty: &str) -> DecisionProposal {
        let venue = &fixture.core.config().descriptor.venue;
        let scope = format!("{venue}-BTCUSDT");
        let trigger = TriggerKey {
            mode: fixture.core.config().descriptor.mode,
            logical_run: LogicalRunId::new("run-1").unwrap(),
            scope: ScopeId::new(&scope).unwrap(),
            schedule_digest: Digest::of(b"schedule"),
            channel: crate::ids::ChannelId::new("trade").unwrap(),
            canonical_occurrence_key: format!("trade:{slot}"),
        };
        let decision_key = DecisionKey {
            strategy_id: fixture.strategy.clone(),
            strategy_version: "1".into(),
            trigger_digest: trigger.digest(),
            predecessor_revision: 0,
            decision_slot: DecisionSlot(slot),
        };
        let cut = cut_ref(&scope, slot as u64 + 1, &fixture.timeline).unwrap();
        proposal_for(
            decision_key,
            trigger,
            cut,
            fixture.strategy.clone(),
            LogicalRunId::new("run-1").unwrap(),
            1,
            0,
            vec![Action::PlaceIoc {
                venue: venue.clone(),
                instrument: InstrumentId::new("BTCUSDT").unwrap(),
                product: Product::Spot,
                side,
                price: Price::parse(price).unwrap(),
                qty: Qty::parse(qty).unwrap(),
            }],
        )
    }

    #[test]
    fn admit_reserves_and_is_idempotent() {
        let mut fixture = fixture();
        let proposal = make_proposal(&fixture, 0, Side::Buy, "100", "2");
        let receipt = fixture
            .core
            .admit(&proposal, &fixture.logical, &fixture.mono, Some(Price::parse("100").unwrap()))
            .unwrap();
        assert_eq!(receipt.disposition, Disposition::Accepted);
        assert_eq!(receipt.order_refs.len(), 1);
        let order_ref = &receipt.order_refs[0];
        assert_eq!(order_ref.reserved_cash, Cash::parse("200.2").unwrap());
        let again = fixture
            .core
            .admit(&proposal, &fixture.logical, &fixture.mono, Some(Price::parse("100").unwrap()))
            .unwrap();
        assert_eq!(again.disposition, Disposition::Duplicate);
        // A second order is a genuinely new decision and is allowed (multi-order OMS).
        let proposal2 = make_proposal(&fixture, 1, Side::Buy, "100", "1");
        let receipt2 = fixture
            .core
            .admit(&proposal2, &fixture.logical, &fixture.mono, Some(Price::parse("100").unwrap()))
            .unwrap();
        assert_eq!(receipt2.disposition, Disposition::Accepted);
        assert_eq!(fixture.core.metrics().open_orders, 2);
        // Two open orders each reserve quote funds.
        assert_eq!(
            fixture
                .core
                .ledger()
                .strategy(&fixture.strategy)
                .unwrap()
                .assets
                .balance(&AssetId::new("USDT").unwrap())
                .reserved,
            Cash::parse("300.3").unwrap()
        );
    }

    #[test]
    fn repair_core_multi_action_limits_remain_cumulative_and_atomic() {
        for (open_limit, flight_limit, turnover_limit, expected_code) in [
            (2, "10000", None, Some("RISK_LIMIT")),
            (8, "250", None, Some("RISK_LIMIT")),
            (8, "10000", Some("250"), Some("CAPITAL_AUTHORIZATION")),
            (8, "300", Some("300"), None),
        ] {
            let mut f = fixture();
            f.mono = MonoTime::new("repair-core-fixed", 1000);
            f.core.config.limits.max_open_orders = open_limit;
            f.core.config.limits.max_in_flight_notional = Cash::parse(flight_limit).unwrap();
            f.core.config.capital.max_cumulative_notional =
                turnover_limit.map(|value| Cash::parse(value).unwrap());
            let first = make_proposal(&f, 0, Side::Buy, "100", "1");
            assert_eq!(f.core.admit(&first, &f.logical, &f.mono, None).unwrap().disposition,
                Disposition::Accepted);
            let before_orders = f.core.orders.len();
            let before_reserved = f.core.ledger.strategy(&f.strategy).unwrap().assets
                .balance(&f.core.config.quote).reserved;
            let mut proposal = make_proposal(&f, 1, Side::Buy, "100", "1");
            proposal.actions.push(proposal.actions[0].clone());
            let receipt = f.core.admit(&proposal, &f.logical, &f.mono, None).unwrap();
            if let Some(code) = expected_code {
                assert_eq!(receipt.disposition, Disposition::Rejected { code: code.into() });
                assert_eq!(f.core.orders.len(), before_orders, "no partial installation");
                assert_eq!(f.core.ledger.strategy(&f.strategy).unwrap().assets
                    .balance(&f.core.config.quote).reserved, before_reserved, "no partial reserve");
            } else {
                assert_eq!(receipt.disposition, Disposition::Accepted);
                assert_eq!(receipt.order_refs.len(), 2);
                assert_eq!(f.core.risk_view(&f.strategy).unwrap().open_orders, 3);
                assert_eq!(f.core.risk_view(&f.strategy).unwrap().in_flight_notional,
                    Cash::parse("300").unwrap());
            }
        }
    }

    #[test]
    fn repair_core_acceptance_identity_and_replay_are_stable() {
        let mut f = fixture();
        f.mono = MonoTime::new("repair-core-fixed", 1000);
        let mut proposal = make_proposal(&f, 0, Side::Buy, "100", "0.1");
        proposal.actions = vec![proposal.actions[0].clone(); MAX_PROPOSAL_ACTIONS];
        let expected_json = proposal.to_json();
        let expected_digest = proposal.payload_digest();
        let opening = f.core.to_state_json();
        f.core.drain_events();
        let receipt = f.core.admit(&proposal, &f.logical, &f.mono, None).unwrap();
        assert_eq!(receipt.disposition, Disposition::Accepted);
        assert_eq!(receipt.order_refs.len(), MAX_PROPOSAL_ACTIONS);
        assert!(receipt.order_refs.iter().all(|order| order.logical_payload_digest == expected_digest));
        let state = f.core.to_state_json();
        let events = f.core.drain_events();
        let accepted = events.iter().find(|event| event.event_type == DomainEventType::DecisionAccepted).unwrap();
        assert_eq!(accepted.payload.get("original_proposal"), Some(&expected_json));
        assert_eq!(accepted.payload.str_field("payload_digest").unwrap(), expected_digest.hex());
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&events).unwrap();
        assert_eq!(replay.to_state_json(), state);
        let stable = Json::array(vec![receipt.to_json(), state,
            Json::array(events.iter().map(DomainEvent::to_json).collect())]);
        // Fixed-clock state, receipt and ordered events in the new ledger format.
        assert_eq!(Digest::of_json(&stable).hex(),
            "fe1a11f38982081c1df1cc252a5be127293476fdd30706eb9dbcbc3e5610e0fe");
    }

    #[test]
    fn round9_final_replay_rebuilds_consumed_origin_from_verified_proposal() {
        let mut f = fixture();
        let opening = f.core.to_state_json();
        let proposal = make_proposal(&f, 0, Side::Buy, "100", "1");
        let receipt = f.core.admit(&proposal, &f.logical, &f.mono, Some(Price::parse("100").unwrap())).unwrap();
        assert_eq!(receipt.disposition, Disposition::Accepted);
        let events = f.core.drain_events();
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&events).unwrap();
        assert_eq!(replay.decision_identity_state_json(), f.core.decision_identity_state_json());
        let mut repeated = proposal.clone();
        repeated.decision_key.predecessor_revision += 1;
        let result = replay.admit(&repeated, &f.logical, &f.mono, Some(Price::parse("100").unwrap())).unwrap();
        assert_eq!(result.disposition, Disposition::Duplicate);
        assert_eq!(result.order_refs, receipt.order_refs);
    }

    #[test]
    fn round9_final_transport_identity_checks_payload_and_survives_recovery_image() {
        let mut f = fixture();
        let opening = f.core.to_state_json();
        let p = make_proposal(&f, 0, Side::Buy, "100", "1");
        let order = f.core.admit(&p, &f.logical, &f.mono, Some(Price::parse("100").unwrap())).unwrap().order_refs.remove(0);
        let fact = TransportFact { writer_id: "r9-final-transport".into(), writer_sequence: 1,
            attempt_id: SendAttemptId::derive(order.logical_order_id, 1, 0), logical_order_id: order.logical_order_id,
            kind: crate::event::TransportKind::WriterStarted, wire_digest: Digest::of(b"wire"),
            clock: f.mono.clone(), causal_ref: None };
        f.core.install_transport_fact(&fact, &f.logical, &f.mono).unwrap();
        let events = f.core.drain_events();
        let before = f.core.to_state_json();
        let image = f.core.recovery_image().unwrap();
        let mut restored = EconomicCore::from_recovery_image(image).unwrap();
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&events).unwrap();
        let mut changed = fact.clone();
        changed.wire_digest = Digest::of(b"different wire");
        let mut changed_clock = fact.clone();
        changed_clock.clock.ticks_ns += 1;
        for core in [&mut f.core, &mut restored, &mut replay] {
            core.install_transport_fact(&fact, &f.logical, &f.mono).unwrap();
            assert!(matches!(core.install_transport_fact(&changed, &f.logical, &f.mono), Err(EconError::DuplicateConflict { .. })));
            assert!(matches!(core.install_transport_fact(&changed_clock, &f.logical, &f.mono), Err(EconError::DuplicateConflict { .. })));
            assert_eq!(core.to_state_json(), before);
            assert!(core.drain_events().is_empty());
        }
        let mut legacy = EconomicCore::from_state_json(&before).unwrap();
        assert!(legacy.install_transport_fact(&fact, &f.logical, &f.mono).is_err());
        assert!(legacy.recovery_image().is_err());
        assert_eq!(legacy.to_state_json(), before);
    }

    // ---------------------------------------------------------------------------
    // R9 T06 / 06a: transport + trigger identity close-out.
    // ---------------------------------------------------------------------------

    fn identity_transport_fact(
        fixture: &Fixture,
        order: &crate::event::ApprovedOrderRef,
        writer: &str,
        sequence: u64,
    ) -> TransportFact {
        TransportFact {
            writer_id: writer.into(),
            writer_sequence: sequence,
            attempt_id: SendAttemptId::derive(order.logical_order_id, 1, 0),
            logical_order_id: order.logical_order_id,
            kind: crate::event::TransportKind::WriterStarted,
            wire_digest: Digest::of(b"wire"),
            clock: fixture.mono.clone(),
            causal_ref: None,
        }
    }

    /// Remove the embedded `original_proposal` from every decision record of a durable
    /// state and re-seal it, producing the legacy `/1` economy this round must tolerate.
    fn without_decision_proposals(state: &Json) -> Json {
        let Json::Object(fields) = state else {
            panic!("economic state must be an object");
        };
        let mut body = fields.clone();
        if let Some(Json::Array(rows)) = body.get_mut("decisions") {
            for row in rows {
                if let Json::Object(record) = row {
                    record.remove("original_proposal");
                }
            }
        }
        body.remove("digest");
        let digest = Digest::of_json(&Json::Object(body.clone()));
        Json::Object(body).set("digest", Json::str(digest.hex()))
    }

    /// Remove the transport identity rows from a sealed recovery image and re-seal it.
    fn image_without_transport_identity(image: &Json) -> Json {
        let Json::Object(fields) = image else {
            panic!("recovery image must be an object");
        };
        let mut body = fields.clone();
        body.remove("image_digest");
        body.insert("transport_identity".into(), Json::array(Vec::new()));
        let seal = Digest::of_json(&Json::Object(body.clone()));
        Json::Object(body).set("image_digest", Json::str(seal.hex()))
    }

    fn accepted_order(
        f: &mut Fixture,
        slot: u32,
    ) -> (DecisionProposal, DecisionReceipt, crate::event::ApprovedOrderRef) {
        let proposal = make_proposal(f, slot, Side::Buy, "100", "1");
        let receipt = f
            .core
            .admit(&proposal, &f.logical, &f.mono, Some(Price::parse("100").unwrap()))
            .unwrap();
        assert_eq!(receipt.disposition, Disposition::Accepted);
        let order = receipt.order_refs[0].clone();
        (proposal, receipt, order)
    }

    #[test]
    fn round9_final_identity_transport_same_key_same_fact_idempotent() {
        let mut f = fixture();
        let (_proposal, _receipt, order) = accepted_order(&mut f, 0);
        f.core.drain_events();
        let fact = identity_transport_fact(&f, &order, "r9-idem-writer", 1);
        f.core.install_transport_fact(&fact, &f.logical, &f.mono).unwrap();
        let installed_events = f.core.drain_events();
        assert!(!installed_events.is_empty(), "first fact install must emit events");
        let state = f.core.to_state_json();
        let seq = f.core.seq();
        let financial = f.core.financial_revision();
        // Exact same canonical content under the same (writer_id, writer_sequence) is a
        // no-op: no sequence, financial revision or outbox change.
        f.core.install_transport_fact(&fact, &f.logical, &f.mono).unwrap();
        assert_eq!(f.core.to_state_json(), state);
        assert_eq!(f.core.seq(), seq);
        assert_eq!(f.core.financial_revision(), financial);
        assert!(f.core.drain_events().is_empty());
    }

    #[test]
    fn round9_final_identity_transport_same_key_conflict_evidence() {
        use crate::event::TransportKind;
        let mut f = fixture();
        let (_proposal, _receipt, order) = accepted_order(&mut f, 0);
        f.core.drain_events();
        let fact = identity_transport_fact(&f, &order, "r9-conflict-writer", 1);
        f.core.install_transport_fact(&fact, &f.logical, &f.mono).unwrap();
        f.core.drain_events();
        let state = f.core.to_state_json();
        let seq = f.core.seq();
        let financial = f.core.financial_revision();
        let mut variants = Vec::new();
        let mut changed = fact.clone();
        changed.attempt_id = SendAttemptId::derive(order.logical_order_id, 1, 1);
        variants.push(changed);
        let mut changed = fact.clone();
        changed.logical_order_id = LogicalOrderId(Digest::of(b"different logical order"));
        variants.push(changed);
        let mut changed = fact.clone();
        changed.kind = TransportKind::HandedOff;
        variants.push(changed);
        let mut changed = fact.clone();
        changed.wire_digest = Digest::of(b"different wire");
        variants.push(changed);
        let mut changed = fact.clone();
        changed.clock.ticks_ns += 1;
        variants.push(changed);
        let mut changed = fact.clone();
        changed.causal_ref = Some(Digest::of(b"causal reference"));
        variants.push(changed);
        // The canonical content digest covers every field, including writer clock and
        // causal reference; a key-only hash would miss these conflicts.
        for (index, changed) in variants.iter().enumerate() {
            assert_ne!(fact.content_digest(), changed.content_digest(), "variant {index}");
            match f.core.install_transport_fact(changed, &f.logical, &f.mono) {
                Err(EconError::DuplicateConflict { .. }) => {}
                other => panic!("variant {index} must be a duplicate conflict, got {other:?}"),
            }
            // A conflict is evidence only: no financial state, sequence or event mutation.
            assert_eq!(f.core.to_state_json(), state, "variant {index}");
            assert_eq!(f.core.seq(), seq, "variant {index}");
            assert_eq!(f.core.financial_revision(), financial, "variant {index}");
            assert!(f.core.drain_events().is_empty(), "variant {index}");
        }
    }

    #[test]
    fn round9_final_identity_transport_live_replay_image_agree() {
        let mut f = fixture();
        let opening = f.core.to_state_json();
        let (_proposal, _receipt, order) = accepted_order(&mut f, 0);
        let fact = identity_transport_fact(&f, &order, "r9-agree-writer", 7);
        f.core.install_transport_fact(&fact, &f.logical, &f.mono).unwrap();
        let events = f.core.drain_events();
        let live_state = f.core.to_state_json();
        let image = f.core.recovery_image().unwrap();
        let mut restored = EconomicCore::from_recovery_image(image.clone()).unwrap();
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&events).unwrap();
        let mut changed = fact.clone();
        changed.wire_digest = Digest::of(b"different wire");
        for core in [&mut f.core, &mut restored, &mut replay] {
            core.install_transport_fact(&fact, &f.logical, &f.mono).unwrap();
            assert!(matches!(
                core.install_transport_fact(&changed, &f.logical, &f.mono),
                Err(EconError::DuplicateConflict { .. })
            ));
            assert_eq!(core.to_state_json(), live_state);
            assert!(core.drain_events().is_empty());
        }
        // A legacy identity-only state (key without digest) rejects the duplicate and can
        // never publish a recovery image claiming an unproven digest.
        let mut legacy_image_identity = EconomicCore::from_state_json(&live_state).unwrap();
        assert!(matches!(
            legacy_image_identity.install_transport_fact(&fact, &f.logical, &f.mono),
            Err(EconError::Conflict { .. })
        ));
        assert!(legacy_image_identity.recovery_image().is_err());
        assert_eq!(legacy_image_identity.to_state_json(), live_state);
        // A sealed image whose transport identity rows were dropped must fail closed.
        match EconomicCore::from_recovery_image(image_without_transport_identity(&image)) {
            Err(EconError::Conflict { .. }) => {}
            other => panic!("missing transport identity image must fail closed, got {other:?}"),
        }
    }

    #[cfg(feature = "local-covered-journal")]
    #[test]
    fn dated_fixture_cannot_enter_ordinary_replay_or_identity_backfill() {
        let mut f = fixture();
        f.core.config.descriptor.risk_domain = RiskDomainId::new("dated").unwrap();
        let (_proposal, _receipt, order) = accepted_order(&mut f, 0);
        let fact = identity_transport_fact(&f, &order, "isolated-writer", 3);
        f.core.install_transport_fact(&fact, &f.logical, &f.mono).unwrap();
        let mut events = f.core.drain_events();
        let mut row = events.last().unwrap().clone();
        row.event_type = DomainEventType::LocalCoveredTransition;
        row.event_id = row.compute_event_id();
        let state = f.core.to_state_json();
        let mut legacy = EconomicCore::from_state_json(&state).unwrap();
        let isolated = EconError::Unsupported("separate local delivery history");
        assert_eq!(legacy.replay_event(&row).unwrap_err(), isolated);
        assert_eq!(legacy.rebuild_identity_from_events(std::slice::from_ref(&row)).unwrap_err(), isolated);
        events.push(row);
        assert_eq!(legacy.rebuild_identity_from_events(&events).unwrap_err(), isolated);
        assert!(legacy.install_transport_fact(&fact, &f.logical, &f.mono).is_err());
        assert_eq!(legacy.to_state_json(), state);
    }

    #[test]
    fn round9_final_identity_legacy_transport_rebuilt_from_journal_only() {
        let mut f = fixture();
        let opening = f.core.to_state_json();
        let (_proposal, _receipt, order) = accepted_order(&mut f, 0);
        let fact = identity_transport_fact(&f, &order, "r9-legacy-writer", 3);
        f.core.install_transport_fact(&fact, &f.logical, &f.mono).unwrap();
        let events = f.core.drain_events();
        let live_state = f.core.to_state_json();
        // Legacy durable state keeps the identity key but not the canonical digest: the
        // duplicate is refused rather than assumed identical.
        let mut legacy = EconomicCore::from_state_json(&live_state).unwrap();
        assert!(matches!(
            legacy.install_transport_fact(&fact, &f.logical, &f.mono),
            Err(EconError::Conflict { .. })
        ));
        // Full raw-event replay is authoritative: it rebuilds the exact content digest.
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&events).unwrap();
        assert_eq!(replay.to_state_json(), live_state);
        replay.install_transport_fact(&fact, &f.logical, &f.mono).unwrap();
        let mut changed = fact.clone();
        changed.causal_ref = Some(Digest::of(b"causal"));
        assert!(matches!(
            replay.install_transport_fact(&changed, &f.logical, &f.mono),
            Err(EconError::DuplicateConflict { .. })
        ));
        // Identity-only rebuild entry: the precise digest comes from the raw durable event
        // with no economic re-application and no fabricated evidence.
        let mut upgraded = EconomicCore::from_state_json(&live_state).unwrap();
        let summary = upgraded.rebuild_identity_from_events(&events).unwrap();
        assert_eq!(summary.transport_digests_rebuilt, 1);
        assert_eq!(summary.decision_proposals_rebuilt, 0);
        assert_eq!(summary.identities_absent_from_state, 0);
        assert_eq!(upgraded.to_state_json(), live_state);
        upgraded.install_transport_fact(&fact, &f.logical, &f.mono).unwrap();
        assert!(matches!(
            upgraded.install_transport_fact(&changed, &f.logical, &f.mono),
            Err(EconError::DuplicateConflict { .. })
        ));
        // A tampered raw event is not trusted for identity rebuild.
        let mut tampered = events.clone();
        if let Some(event) = tampered.iter_mut().find(|event| {
            event.event_type == DomainEventType::TransportInstalled
        }) {
            event.payload = Json::object().set("writer_id", Json::str("forged"));
        }
        assert!(EconomicCore::from_state_json(&live_state)
            .unwrap()
            .rebuild_identity_from_events(&tampered)
            .is_err());
    }

    #[test]
    fn round9_final_identity_origin_replay_and_changed_predecessor() {
        let mut f = fixture();
        let opening = f.core.to_state_json();
        let (proposal, receipt, _order) = accepted_order(&mut f, 0);
        let live_identity = f.core.decision_identity_state_json();
        let events = f.core.drain_events();
        // Replay rebuilds the consumed-trigger index from the verified proposal payload.
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&events).unwrap();
        assert_eq!(replay.decision_identity_state_json(), live_identity);
        // Restart reconstruction entry: the durable state carries the decision records but
        // not the identity sidecar; the origin index is rebuilt instead of staying empty.
        let mut restarted = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        assert_eq!(restarted.decision_identity_state_json(), live_identity);
        assert!(restarted.decision_identity_coverage_complete());
        assert_eq!(restarted.unproven_decision_origins(), 0);
        // A worker inventing a new predecessor cannot mint a second order.
        let mut changed = proposal.clone();
        changed.decision_key.predecessor_revision += 1;
        let financial_before = restarted.financial_revision();
        let orders_before_repeat = restarted.orders().count();
        let repeated = restarted
            .admit_decision(&changed, &f.logical, &f.mono, None)
            .unwrap();
        assert_eq!(repeated.receipt.disposition, Disposition::Duplicate);
        assert_eq!(repeated.receipt.order_refs, receipt.order_refs);
        assert!(!repeated.installed && !repeated.should_submit);
        // No financial mutation/reservation is made by the duplicate answer.
        assert_eq!(restarted.financial_revision(), financial_before);
        assert_eq!(restarted.orders().count(), orders_before_repeat);
        // Same trigger occurrence, different decision identity: blocked with conflict
        // evidence, never a new order.
        let mut same_origin = proposal.clone();
        same_origin.decision_key.strategy_version = "2".into();
        assert_eq!(
            decision_origin_digest(&same_origin),
            decision_origin_digest(&proposal)
        );
        let orders_before = restarted.orders().count();
        let observed = restarted
            .admit_decision(&same_origin, &f.logical, &f.mono, None)
            .unwrap();
        assert!(!observed.installed && !observed.should_submit);
        assert_eq!(restarted.orders().count(), orders_before);
        let conflicts = restarted.drain_events();
        assert!(conflicts.iter().any(|event| {
            event.event_type == DomainEventType::ConflictObserved
                && event.payload.get("code").and_then(Json::as_str)
                    == Some("SAME_TRIGGER_DIFFERENT_DECISION")
        }));
    }

    #[test]
    fn round9_final_identity_legacy_missing_proposal_marks_unproven() {
        let mut f = fixture();
        let (proposal, _receipt, _order) = accepted_order(&mut f, 0);
        let events = f.core.drain_events();
        let live_state = f.core.to_state_json();
        let legacy_state = without_decision_proposals(&live_state);
        assert_ne!(legacy_state, live_state);
        let mut restored = EconomicCore::from_state_json(&legacy_state).unwrap();
        // No origin is fabricated for a legacy record without its original proposal.
        assert_eq!(restored.decision_origin_count(), 0);
        assert_eq!(restored.unproven_decision_origins(), 1);
        assert!(!restored.decision_identity_coverage_complete());
        assert!(!restored.decision_origin_reconstruction().is_complete());
        assert_eq!(
            restored.decision_identity_state_json(),
            Json::object()
                .set("schema", Json::str("myrmeon-decision-identity/1"))
                .set("origins", Json::array(Vec::new()))
        );
        // The resident decision key still answers exact duplicates, but the rebuilt index
        // reports the gap so restart-under-eviction/eviction paths can fail closed.
        let before = restored.to_state_json();
        assert_eq!(restored.reconstruct_decision_origins().unwrap().unproven, 1);
        assert_eq!(restored.to_state_json(), before);
        let repeated = restored
            .admit_decision(&proposal, &f.logical, &f.mono, None)
            .unwrap();
        assert_eq!(repeated.receipt.disposition, Disposition::Duplicate);
        assert!(!repeated.installed);
        // Identity-only rebuild from the raw durable events restores the proposal evidence
        // and origin; without a proposal payload the identity stays unproven, not invented.
        let mut with_events = EconomicCore::from_state_json(&legacy_state).unwrap();
        let summary = with_events.rebuild_identity_from_events(&events).unwrap();
        assert_eq!(summary.decision_proposals_rebuilt, 1);
        assert_eq!(with_events.unproven_decision_origins(), 0);
        assert!(with_events.decision_identity_coverage_complete());
        assert_eq!(with_events.decision_origin_count(), 1);
        assert_eq!(with_events.to_state_json(), live_state);
    }

    #[test]
    fn round9_final_identity_metadata_additive_no_snapshot_change() {
        // The additive reconstruction metadata never enters the frozen semantic snapshot or
        // the decision identity sidecar bytes.
        let mut f = fixture();
        accepted_order(&mut f, 0);
        f.core.drain_events();
        let state = f.core.to_state_json();
        let identity = f.core.decision_identity_state_json();
        let mut restarted = EconomicCore::from_state_json(&state).unwrap();
        assert_eq!(restarted.to_state_json(), state);
        assert_eq!(restarted.decision_identity_state_json(), identity);
        assert_eq!(restarted.metrics().unproven_decision_origins, 0);
        assert_eq!(restarted.metrics().decision_origins, 1);
    }

    #[test]
    fn cancellation_binds_owner_grant_deadline_and_retains_reservation_across_recovery() {
        use crate::event::TransportKind::*;
        let mut f = fixture();
        let place = make_proposal(&f, 0, Side::Buy, "100", "2");
        let order = f
            .core
            .admit(&place, &f.logical, &f.mono, None)
            .unwrap()
            .order_refs
            .remove(0);
        let id = order.logical_order_id;
        let original = SendAttemptId::derive(id, 1, 0);
        let make_fact = |sequence, attempt, kind| TransportFact {
            writer_id: "fixture-cancel".into(),
            writer_sequence: sequence,
            attempt_id: attempt,
            logical_order_id: id,
            kind,
            wire_digest: Digest::of(b"test-wire"),
            clock: f.mono.clone(),
            causal_ref: None,
        };
        f.core
            .install_transport_fact(&make_fact(1, original, WriterStarted), &f.logical, &f.mono)
            .unwrap();
        let action = Action::Cancel {
            venue: order.venue.clone(),
            instrument: order.instrument.clone(),
            target: id,
        };
        let mut other = make_proposal(&f, 1, Side::Buy, "100", "1");
        other.actions = vec![action.clone()];
        other.strategy_instance = StrategyId::new("another").unwrap();
        other.decision_key.strategy_id = other.strategy_instance.clone();
        let rejected = f
            .core
            .admit_decision(&other, &f.logical, &f.mono, None)
            .unwrap();
        assert!(
            matches!(rejected.receipt.disposition,Disposition::Rejected{ref code} if code=="CANCEL_TARGET_UNAUTHORIZED")
        );
        assert!(rejected.cancel_intents.is_empty());
        let mut cancel = make_proposal(&f, 2, Side::Buy, "100", "1");
        cancel.actions = vec![action.clone()];
        let initial = f.core.to_state_json();
        f.core.drain_events();
        let admitted = f
            .core
            .admit_inner(&cancel, &f.logical, &f.mono, |_| None, &[], Some(i64::MAX))
            .unwrap();
        let intent = admitted.cancel_intents.first().unwrap();
        let attempt = intent.attempt();
        assert_ne!(attempt, original);
        assert_eq!(intent.target().deadline_mono_ns, order.deadline_mono_ns);
        assert_eq!(intent.account(), &f.core.config().descriptor.account);
        assert!(f
            .core
            .admit_decision(&cancel, &f.logical, &f.mono, None)
            .unwrap()
            .cancel_intents
            .is_empty());
        let mut next = make_proposal(&f, 3, Side::Buy, "100", "1");
        next.actions = vec![action.clone()];
        let unmatched = f.core.install_transport_fact(
            &make_fact(2, original, CancelWriterStarted),
            &f.logical,
            &f.mono,
        );
        assert!(unmatched.is_err());
        f.core
            .install_transport_fact(
                &make_fact(2, attempt, CancelWriterStarted),
                &f.logical,
                &f.mono,
            )
            .unwrap();
        f.core
            .install_transport_fact(
                &make_fact(3, attempt, CancelPossiblySent),
                &f.logical,
                &f.mono,
            )
            .unwrap();
        assert!(f
            .core
            .admit_decision(&next, &f.logical, &f.mono, None)
            .unwrap()
            .cancel_intents
            .is_empty());
        let events = f.core.drain_events();
        let mut replay = EconomicCore::from_state_json(&initial).unwrap();
        replay.replay_events(&events).unwrap();
        let snapshot = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        for state in [&f.core, &snapshot, &replay] {
            let restored = state.order(&id).unwrap();
            assert_eq!(restored.cancel_attempt, Some(attempt));
            assert_eq!(restored.cancel_transport, Some(CancelPossiblySent));
            assert_eq!(restored.attempt_id, Some(original));
            assert_eq!(restored.reserved_cash, order.reserved_cash);
            assert_eq!(restored.released, Cash::ZERO);
            assert_eq!(state.semantic_digest(), f.core.semantic_digest());
        }
    }

    #[test]
    fn same_key_different_payload_conflicts() {
        let mut fixture = fixture();
        let proposal_a = make_proposal(&fixture, 0, Side::Buy, "100", "2");
        fixture
            .core
            .admit(&proposal_a, &fixture.logical, &fixture.mono, None)
            .unwrap();
        let mut proposal_b = make_proposal(&fixture, 0, Side::Buy, "100", "3");
        proposal_b.actions = proposal_a.actions.clone();
        // Mutate the action without changing the key by replacing qty.
        if let Action::PlaceIoc { qty, .. } = &mut proposal_b.actions[0] {
            *qty = Qty::parse("3").unwrap();
        }
        let receipt = fixture
            .core
            .admit(&proposal_b, &fixture.logical, &fixture.mono, None)
            .unwrap();
        assert!(matches!(receipt.disposition, Disposition::Conflict { .. }));
    }

    #[test]
    fn stop_blocks_new_risk() {
        let mut fixture = fixture();
        fixture
            .core
            .stop("operator", &fixture.logical, &fixture.mono)
            .unwrap();
        let receipt = fixture
            .core
            .admit(&make_proposal(&fixture, 0, Side::Buy, "100", "1"), &fixture.logical, &fixture.mono, None)
            .unwrap();
        assert!(matches!(receipt.disposition, Disposition::Rejected { ref code } if code == "STOP_EFFECTIVE"));
        assert_eq!(fixture
            .core
            .ledger()
            .strategy(&fixture.strategy)
            .unwrap()
            .assets
            .balance(&AssetId::new("USDT").unwrap())
            .reserved, Cash::ZERO);
    }

    #[test]
    fn fill_settles_and_terminal_releases() {
        let mut fixture = fixture();
        let proposal = make_proposal(&fixture, 0, Side::Buy, "100", "2");
        let receipt = fixture
            .core
            .admit(&proposal, &fixture.logical, &fixture.mono, None)
            .unwrap();
        let order_ref = receipt.order_refs[0].clone();
        let raw_start = crate::event::TransportFact {
            writer_id: "gw1".into(),
            writer_sequence: 1,
            attempt_id: SendAttemptId::derive(order_ref.logical_order_id, 1, 0),
            logical_order_id: order_ref.logical_order_id,
            kind: crate::event::TransportKind::WriterStarted,
            wire_digest: Digest::of(b"wire"),
            clock: fixture.mono.clone(),
            causal_ref: None,
        };
        fixture
            .core
            .install_transport_fact(&raw_start, &fixture.logical, &fixture.mono)
            .unwrap();
        let report = VenueReport {
            claim_position: None,
            gross_quote: None,
            venue: VenueId::new("sim").unwrap(),
            account: crate::ids::AccountId::new("acct-sim").unwrap(),
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            venue_order_id: "v1".into(),
            client_order_id: order_ref.client_order_id.as_str().to_string(),
            native_trade_id: Some("t1".into()),
            kind: VenueReportKind::Filled,
            qty: Qty::parse("2").unwrap(),
            price: Price::parse("100").unwrap(),
            fee: Cash::parse("0.2").unwrap(),
            fee_asset: AssetId::new("USDT").unwrap(),
            time: fixture.logical.clone(),
            provenance: "sim".into(),
        };
        fixture
            .core
            .apply_report(&report, &fixture.logical, &fixture.mono)
            .unwrap();
        let events = fixture.core.drain_events();
        assert!(events.iter().any(|e| e.event_type == DomainEventType::FillApplied));
        assert!(events.iter().any(|e| e.event_type == DomainEventType::OrderTerminal));
        let book = fixture.core.ledger().strategy(&fixture.strategy).unwrap();
        assert_eq!(book.assets.balance(&AssetId::new("BTC").unwrap()).free, Cash::parse("3").unwrap());
        assert_eq!(book.assets.balance(&AssetId::new("USDT").unwrap()).reserved, Cash::ZERO);
        let order = fixture.core.order(&order_ref.logical_order_id).unwrap();
        assert_eq!(order.state, OrderState::Filled);
        // Duplicate report is a no-op.
        fixture
            .core
            .apply_report(&report, &fixture.logical, &fixture.mono)
            .unwrap();
        assert!(fixture.core.drain_events().is_empty());
    }

    #[test]
    fn late_fill_after_cancel_is_installed() {
        let mut fixture = fixture();
        let receipt = fixture
            .core
            .admit(&make_proposal(&fixture, 0, Side::Buy, "100", "2"), &fixture.logical, &fixture.mono, None)
            .unwrap();
        let order_ref = receipt.order_refs[0].clone();
        let cancel = VenueReport {
            claim_position: None,
            gross_quote: None,
            venue: VenueId::new("sim").unwrap(),
            account: crate::ids::AccountId::new("acct-sim").unwrap(),
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            venue_order_id: "v1".into(),
            client_order_id: order_ref.client_order_id.as_str().to_string(),
            native_trade_id: None,
            kind: VenueReportKind::Canceled,
            qty: Qty::ZERO,
            price: Price::parse("100").unwrap(),
            fee: Cash::ZERO,
            fee_asset: AssetId::new("USDT").unwrap(),
            time: fixture.logical.clone(),
            provenance: "sim".into(),
        };
        fixture
            .core
            .apply_report(&cancel, &fixture.logical, &fixture.mono)
            .unwrap();
        assert_eq!(
            fixture.core.order(&order_ref.logical_order_id).unwrap().state,
            OrderState::Canceled
        );
        let late = VenueReport {
            native_trade_id: Some("late-1".into()),
            kind: VenueReportKind::Filled,
            qty: Qty::parse("1").unwrap(),
            price: Price::parse("100").unwrap(),
            fee: Cash::parse("0.1").unwrap(),
            ..cancel
        };
        fixture
            .core
            .apply_report(&late, &fixture.logical, &fixture.mono)
            .unwrap();
        let order = fixture.core.order(&order_ref.logical_order_id).unwrap();
        assert_eq!(order.filled_qty, Cash::parse("1").unwrap());
        assert_eq!(order.state, OrderState::Canceled);
        let book = fixture.core.ledger().strategy(&fixture.strategy).unwrap();
        assert_eq!(book.assets.balance(&AssetId::new("BTC").unwrap()).free, Cash::parse("2").unwrap());
    }

    #[test]
    fn interrupted_partial_open_cannot_ack_over_pending_spot_payment() {
        let mut f = fixture_with_inventory(Mode::Live, "binance", Product::Spot, false);
        let opening = f.core.to_state_json();
        f.core.drain_events();
        let buy = make_proposal(&f, 0, Side::Buy, "110", "3");
        let admitted = f.core.admit(&buy, &f.logical, &f.mono, None).unwrap();
        let order = &admitted.order_refs[0];
        let id = order.logical_order_id;
        f.core.install_transport_fact(&transport_start(&f, order, 1), &f.logical, &f.mono).unwrap();
        let mut fill = fill_report(&f, order, VenueReportKind::PartiallyFilled, "1", "100", "0.1", "99");
        fill.venue = order.venue.clone();
        fill.venue_order_id = "29".into();
        fill.provenance = "binance:myTrades:trade-time".into();
        fill.gross_quote = Some(Cash::parse("100").unwrap());
        f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
        let mut ack = fill.clone();
        ack.kind = VenueReportKind::Unknown;
        ack.native_trade_id = None;
        ack.qty = Qty::ZERO;
        ack.price = Price::ZERO;
        ack.fee = Cash::ZERO;
        ack.gross_quote = None;
        ack.provenance = "binance:execution-unknown".into();
        f.core.apply_report(&ack, &f.logical, &f.mono).unwrap();
        let partial = f.core.order(&id).unwrap().clone();
        assert_eq!(partial.state, OrderState::Unknown);
        let mut old = f.core.clone();
        ack.kind = VenueReportKind::Accepted;
        ack.provenance = "binance:reconciled-open".into();
        old.apply_report(&ack, &f.logical, &f.mono).unwrap();
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&old.drain_events()).unwrap();
        assert_eq!(replay.order(&id).unwrap().state, OrderState::Acked);
        assert_eq!(replay.order(&id).unwrap().fills, partial.fills);

        fill.native_trade_id = Some("100".into());
        fill.provenance = "binance:spot-full:order-transact-time".into();
        fill.gross_quote = None;
        let missing = f.core.apply_report(&fill, &f.logical, &f.mono);
        assert!(matches!(f.core.report_outcome(&fill, missing), Ok(ReportOutcome::AwaitingSpotQuote)));
        ack.provenance = crate::oms::RECOVERED_PARTIAL_OPEN.into();
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&f.core.drain_events()).unwrap();
        for core in [&mut f.core, &mut replay] {
            let before = core.semantic_digest();
            assert!(matches!(core.apply_report(&ack, &f.logical, &f.mono),
                Err(EconError::Conflict { what: "partial OPEN conflicts with a pending execution" })));
            assert_eq!(core.semantic_digest(), before);
            assert_eq!(core.order(&id).unwrap(), &partial);
            assert!(core.drain_events().is_empty());
        }
        fill.provenance = "binance:myTrades:trade-time".into();
        fill.gross_quote = Some(Cash::parse("100").unwrap());
        f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
        replay.replay_events(&f.core.drain_events()).unwrap();
        let settled = replay.order(&id).unwrap();
        assert_eq!(settled.state, OrderState::PartiallyFilled);
        assert_eq!(settled.remaining_qty(), Cash::parse("1").unwrap());
        assert_eq!(settled.fees, Cash::parse("0.2").unwrap());
        assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
    }

    #[test]
    fn incomplete_live_spot_quote_survives_restart_then_settles_or_disputes_once() {
        for source in ["direct", "tape", "conflict", "two-amounts", "not-enough-evidence"] {
            let mut f = fixture_with_inventory(Mode::Live, "binance", Product::Spot, false);
            let opening = f.core.to_state_json();
            f.core.drain_events();
            let quote = AssetId::new("USDT").unwrap();
            let initial_cash = f.core.ledger().strategy(&f.strategy).unwrap().assets.balance(&quote).free;
            let buy = make_proposal(&f, 0, Side::Buy, "110", "1");
            let admitted = f.core.admit(&buy, &f.logical, &f.mono, None).unwrap();
            let order = &admitted.order_refs[0];
            let id = order.logical_order_id;
            f.core.install_transport_fact(&transport_start(&f, order, 1), &f.logical, &f.mono).unwrap();
            let reserved = f.core.ledger().to_state_json();
            let mut fill = fill_report(&f, order, VenueReportKind::Filled, "1", "100", "0.1", "99");
            fill.venue = order.venue.clone();
            fill.venue_order_id = "29".into();
            fill.provenance = "binance:spot-full:order-transact-time".into();
            let missing = f.core.apply_report(&fill, &f.logical, &f.mono);
            assert!(matches!(f.core.report_outcome(&fill, missing), Ok(ReportOutcome::AwaitingSpotQuote)));
            assert!(f.core.settlement_blocked(&f.strategy));
            assert_eq!(f.core.ledger().to_state_json(), reserved);
            let mut events = f.core.drain_events();
            f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
            assert!(f.core.settlement_blocked(&f.strategy));
            fill.gross_quote = Some(Cash::parse("100").unwrap());
            fill.provenance = "binance:myTrades:trade-time".into();
            let trade = VenueTrade {
                claim_position: None,
                gross_quote: fill.gross_quote, instrument: Some(fill.instrument.clone()),
                fee_asset: Some(fill.fee_asset.clone()), venue_order_id: fill.venue_order_id.clone(),
                client_order_id: fill.client_order_id.clone(), native_trade_id: "99".into(),
                side: Side::Buy, qty: fill.qty, price: fill.price, fee: fill.fee, at_ns: fill.time.ticks_ns,
            };
            let mut page = ObservedVenueState { trades: vec![trade], open_client_order_ids: vec![] };
            if matches!(source, "conflict" | "two-amounts" | "not-enough-evidence") {
                if source == "two-amounts" {
                    let mut other = page.trades[0].clone();
                    other.gross_quote = Some(Cash::parse("99").unwrap());
                    page.trades.push(other);
                } else if source == "not-enough-evidence" {
                    page.trades[0].gross_quote = None;
                } else {
                    page.trades[0].fee = Cash::parse("0.11").unwrap();
                }
                let conflict = f.core.reconcile(&page, &f.logical, &f.mono).unwrap();
                assert!(!conflict.can_send && !conflict.unresolved_fills.is_empty());
                assert!(f.core.settlement_blocked(&f.strategy));
                assert_eq!(f.core.ledger().to_state_json(), reserved);
                assert!(f.core.order(&id).unwrap().fills.is_empty());
            } else {
                if source == "direct" {
                    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
                } else {
                    let report = f.core.reconcile(&page, &f.logical, &f.mono).unwrap();
                    assert_eq!(report.installed_fills, vec!["99"]);
                    assert!(report.unresolved_fills.is_empty(), "{:?}", report.unresolved_fills);
                }
                assert!(!f.core.settlement_blocked(&f.strategy));
                let settled = f.core.ledger().to_state_json();
                let again = f.core.reconcile(&page, &f.logical, &f.mono).unwrap();
                assert!(again.installed_fills.is_empty() && again.unresolved_fills.is_empty());
                f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
                assert_eq!(settled, f.core.ledger().to_state_json());
                let posted = f.core.order(&id).unwrap();
                assert_eq!(posted.fills.len(), 1);
                let remaining = f.core.ledger().strategy(&f.strategy).unwrap().assets.balance(&quote).free;
                assert_eq!(initial_cash.checked_sub(remaining).unwrap(), Cash::parse("100.1").unwrap());
                assert_eq!(posted.fees, Cash::parse("0.1").unwrap());
                assert!(posted.reserved_cash.is_zero());
            }
            events.extend(f.core.drain_events());
            let mut replay = EconomicCore::from_state_json(&opening).unwrap();
            replay.replay_events(&events).unwrap();
            assert_eq!(replay.to_state_json(), f.core.to_state_json());
        }
    }

    fn check_direct_spot_payments(delivery: [usize; 2]) {
        for path in ["continuous", "restart", "tape", "equal-time", "reverse-full"] {
            let restart = path != "continuous";
            let mut f = fixture_with_inventory(Mode::Live, "binance", Product::Spot, false);
            let opening = f.core.to_state_json();
            f.core.drain_events();
            // Both buys are already admitted when the first incomplete FULL arrives.
            let mut buys = vec![];
            for (slot, id, price) in [(0, "99", "100"), (1, "100", "110")] {
                let buy = make_proposal(&f, slot, Side::Buy, "110", "1");
                let admitted = f.core.admit(&buy, &f.logical, &f.mono, None).unwrap();
                let order = &admitted.order_refs[0];
                let start = transport_start(&f, order, u64::from(slot) + 1);
                f.core.install_transport_fact(&start, &f.logical, &f.mono).unwrap();
                let mut fill = fill_report(&f, order, VenueReportKind::Filled, "1", price, "0", id);
                fill.venue = order.venue.clone();
                fill.venue_order_id = (29 + slot).to_string();
                fill.provenance = "binance:spot-full:order-transact-time".into();
                buys.push((order.logical_order_id, fill, Cash::parse(price).unwrap()));
            }
            for i in if path == "reverse-full" { [1, 0] } else { [0, 1] } {
                let (_, fill, quote) = &mut buys[i];
                let missing = f.core.apply_report(fill, &f.logical, &f.mono);
                assert!(matches!(f.core.report_outcome(fill, missing), Ok(ReportOutcome::AwaitingSpotQuote)));
                fill.provenance = "binance:myTrades:trade-time".into();
                fill.gross_quote = Some(*quote);
                fill.time.ticks_ns = f.logical.ticks_ns - 2 + if path == "equal-time" { 0 } else { i as i64 };
            }
            let (id, first, _) = &buys[delivery[0]];
            let reserved = f.core.ledger().to_state_json();
            let result = f.core.apply_report(first, &f.logical, &f.mono);
            let outcome = f.core.report_outcome(first, result).unwrap();
            if delivery[0] == 1 {
                assert_eq!(outcome, ReportOutcome::AwaitingSpotQuote);
                assert!(f.core.order(id).unwrap().fills.is_empty());
                assert_eq!(f.core.ledger().to_state_json(), reserved);
            } else {
                assert_eq!(outcome, ReportOutcome::Applied);
                assert_eq!(f.core.order(id).unwrap().fills.len(), 1);
            }
            if delivery[0] == 1 {
                let before = f.core.to_state_json();
                let again = f.core.apply_report(first, &f.logical, &f.mono);
                assert_eq!(f.core.report_outcome(first, again).unwrap(), ReportOutcome::AwaitingSpotQuote);
                let mut wrong_time = first.clone();
                wrong_time.time.ticks_ns += 1;
                let conflict = f.core.apply_report(&wrong_time, &f.logical, &f.mono);
                assert!(f.core.report_outcome(&wrong_time, conflict).is_err());
                assert_eq!(f.core.to_state_json(), before);
            }
            let mut events = f.core.drain_events();
            if restart {
                f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
            }
            assert!(f.core.settlement_blocked(&f.strategy));
            let second = &buys[delivery[1]].1;
            if path == "tape" {
                // The first payment was saved before the crash. The new
                // venue page supplies only the other order's consideration.
                let page = ObservedVenueState { trades: vec![VenueTrade {
                    claim_position: None,
                    gross_quote: second.gross_quote, instrument: Some(second.instrument.clone()),
                    fee_asset: Some(second.fee_asset.clone()), venue_order_id: second.venue_order_id.clone(),
                    client_order_id: second.client_order_id.clone(), native_trade_id: second.native_trade_id.clone().unwrap(),
                    side: Side::Buy, qty: second.qty, price: second.price, fee: second.fee, at_ns: second.time.ticks_ns,
                }], open_client_order_ids: vec![] };
                let response = f.core.reconcile(&page, &f.logical, &f.mono).unwrap();
                assert!(response.unresolved_fills.is_empty());
                if delivery[0] == 1 {
                    assert_eq!(response.installed_fills, vec!["99", "100"]);
                } else {
                    assert_eq!(response.installed_fills, vec!["100"]);
                }
                assert!(f.core.reconcile(&page, &f.logical, &f.mono).unwrap().installed_fills.is_empty());
            } else {
                let result = f.core.apply_report(second, &f.logical, &f.mono);
                assert_eq!(f.core.report_outcome(second, result).unwrap(), ReportOutcome::Applied);
            }
            assert!(!f.core.settlement_blocked(&f.strategy));
            let settled = f.core.ledger().to_state_json();
            for (_, report, _) in &buys {
                f.core.apply_report(report, &f.logical, &f.mono).unwrap();
            }
            assert_eq!(f.core.ledger().to_state_json(), settled);

            let sell = make_proposal(&f, 2, Side::Sell, "105", "1");
            let admitted = f.core.admit(&sell, &f.logical, &f.mono, None).unwrap();
            let order = &admitted.order_refs[0];
            f.core.install_transport_fact(&transport_start(&f, order, 3), &f.logical, &f.mono).unwrap();
            let mut sale = fill_report(&f, order, VenueReportKind::Filled, "1", "105", "0", "101");
            sale.venue = order.venue.clone();
            sale.gross_quote = Some(Cash::parse("105").unwrap());
            f.core.apply_report(&sale, &f.logical, &f.mono).unwrap();
            let book = f.core.ledger().strategy(&f.strategy).unwrap();
            assert_eq!(book.realized_pnl, Cash::parse("5").unwrap(), "delivery={delivery:?} restart={restart}");
            assert_eq!(book.lot_cost(&AssetId::new("BTC").unwrap()).unwrap(), Cash::parse("110").unwrap());
            for (id, report, _) in &buys {
                let fills = &f.core.order(id).unwrap().fills;
                assert_eq!(fills.len(), 1);
                assert_eq!(fills[0].trade_occurrence_ns, Some(report.time.ticks_ns));
                assert_eq!(fills[0].order_transaction_ns, Some(f.logical.ticks_ns));
            }
            events.extend(f.core.drain_events());
            let mut replay = EconomicCore::from_state_json(&opening).unwrap();
            for event in &events {
                replay.replay_event(event).unwrap();
                if event.payload.str_field("disposition") == Ok("FILL_PENDING_QUOTE") {
                    replay = EconomicCore::from_state_json(&replay.to_state_json()).unwrap();
                }
            }
            assert_eq!(replay.to_state_json(), f.core.to_state_json());
        }
    }

    #[test]
    fn direct_spot_payments_keep_full_and_trade_times() {
        check_direct_spot_payments([0, 1]);
    }

    #[test]
    fn reversed_direct_spot_payments_preserve_cross_order_fifo() {
        check_direct_spot_payments([1, 0]);
    }

    #[test]
    fn live_spot_pending_payment_keeps_cross_order_fifo_and_distinct_times() {
        for conflict in [false, true] {
            let mut f = fixture_with_inventory(Mode::Live, "binance", Product::Spot, false);
            let opening = f.core.to_state_json();
            f.core.drain_events();
            let mut page = ObservedVenueState { trades: vec![], open_client_order_ids: vec![] };
            let mut later = None;
            for (slot, id, price) in [(0, "99", "100"), (1, "100", "110")] {
                let buy = make_proposal(&f, slot, Side::Buy, "110", "1");
                let admitted = f.core.admit(&buy, &f.logical, &f.mono, None).unwrap();
                let order = &admitted.order_refs[0];
                f.core.install_transport_fact(&transport_start(&f, order, u64::from(slot)+1), &f.logical, &f.mono).unwrap();
                let mut fill = fill_report(&f, order, VenueReportKind::Filled, "1", price, "0", id);
                fill.venue = order.venue.clone();
                fill.venue_order_id = (29 + slot).to_string();
                fill.provenance = "binance:spot-full:order-transact-time".into();
                page.trades.push(VenueTrade {
                    claim_position: None,
                    gross_quote: Some(Cash::parse(price).unwrap()), instrument: Some(fill.instrument.clone()),
                    fee_asset: Some(fill.fee_asset.clone()), venue_order_id: fill.venue_order_id.clone(),
                    client_order_id: fill.client_order_id.clone(), native_trade_id: id.into(),
                    side: Side::Buy, qty: fill.qty, price: fill.price, fee: fill.fee,
                    at_ns: f.logical.ticks_ns - 2 + i64::from(slot),
                });
                if slot == 1 {
                    let missing = f.core.apply_report(&fill, &f.logical, &f.mono);
                    assert!(matches!(f.core.report_outcome(&fill, missing), Ok(ReportOutcome::AwaitingSpotQuote)));
                    later = Some((order.logical_order_id, fill));
                }
            }
            let (later_id, mut precise) = later.unwrap();
            let mut events = f.core.drain_events();
            f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
            page.trades.push(page.trades[1].clone());
            if conflict { page.trades[2].gross_quote = Some(Cash::parse("109").unwrap()); }
            let result = f.core.reconcile(&page, &f.logical, &f.mono).unwrap();
            if conflict {
                assert!(!result.can_send && result.unresolved_fills.contains(&"100".to_owned()));
                assert!(f.core.order(&later_id).unwrap().fills.is_empty());
            } else {
                assert_eq!(result.installed_fills, vec!["99", "100"]);
                let posted = &f.core.order(&later_id).unwrap().fills[0];
                assert_eq!(posted.order_transaction_ns, Some(f.logical.ticks_ns));
                assert_eq!(posted.trade_occurrence_ns, None);
                assert!(f.core.reconcile(&page, &f.logical, &f.mono).unwrap().installed_fills.is_empty());
                precise.provenance = "binance:myTrades:trade-time".into();
                precise.time.ticks_ns = page.trades[1].at_ns;
                precise.gross_quote = page.trades[1].gross_quote;
                f.core.apply_report(&precise, &f.logical, &f.mono).unwrap();
                let posted = &f.core.order(&later_id).unwrap().fills[0];
                assert_eq!(posted.trade_occurrence_ns, Some(precise.time.ticks_ns));
                assert_eq!(posted.order_transaction_ns, Some(f.logical.ticks_ns));
                let sell = make_proposal(&f, 2, Side::Sell, "105", "1");
                let admitted = f.core.admit(&sell, &f.logical, &f.mono, None).unwrap();
                let order = &admitted.order_refs[0];
                f.core.install_transport_fact(&transport_start(&f, order, 3), &f.logical, &f.mono).unwrap();
                let mut sale = fill_report(&f, order, VenueReportKind::Filled, "1", "105", "0", "101");
                sale.venue = order.venue.clone();
                sale.gross_quote = Some(Cash::parse("105").unwrap());
                f.core.apply_report(&sale, &f.logical, &f.mono).unwrap();
                let book = f.core.ledger().strategy(&f.strategy).unwrap();
                assert_eq!(book.realized_pnl, Cash::parse("5").unwrap());
                assert_eq!(book.lot_cost(&AssetId::new("BTC").unwrap()).unwrap(), Cash::parse("110").unwrap());
            }
            events.extend(f.core.drain_events());
            if !conflict {
                assert!(events.iter().any(|event| event.order_ref == Some(later_id)
                    && event.payload.str_field("source") == Ok("venue-account-trade-tape")
                    && event.payload.int_field("occurrence_ns") == Ok(page.trades[1].at_ns)));
                let cut = events.iter().position(|event|
                    event.payload.str_field("disposition") == Ok("FILL_PENDING_QUOTE")).unwrap();
                let mut interrupted = EconomicCore::from_state_json(&opening).unwrap();
                interrupted.replay_events(&events[..=cut]).unwrap();
                let retried = interrupted.reconcile(&page, &f.logical, &f.mono).unwrap();
                assert_eq!(retried.installed_fills, vec!["100"]);
                assert!(retried.unresolved_fills.is_empty());
            }
            let mut replay = EconomicCore::from_state_json(&opening).unwrap();
            replay.replay_events(&events).unwrap();
            assert_eq!(replay.to_state_json(), f.core.to_state_json());
        }
    }

    #[test]
    fn recovered_spot_fifo_matches_continuous_and_replays_duplicate_pages_once() {
        for first in [98, 99] {
            for recover in [false, true] {
                let mut f = fixture_with_inventory(Mode::LiveControlled, "binance", Product::Spot, false);
                let opening = f.core.to_state_json();
                f.core.drain_events();
                let buy = make_proposal(&f, 0, Side::Buy, "110", "2");
                let admitted = f.core.admit(&buy, &f.logical, &f.mono, None).unwrap();
                let order = &admitted.order_refs[0];
                f.core.install_transport_fact(&transport_start(&f, order, 1), &f.logical, &f.mono).unwrap();
                let mut page = ObservedVenueState { trades: vec![], open_client_order_ids: vec![] };
                for (id, price, kind) in [(first, "100", VenueReportKind::PartiallyFilled),
                                          (first + 1, "110", VenueReportKind::Filled)] {
                    let mut fill = fill_report(&f, order, kind, "1", price, "0", &id.to_string());
                    fill.venue = order.venue.clone();
                    fill.venue_order_id = "29".into();
                    if !recover {
                        f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
                    }
                    page.trades.push(VenueTrade {
                        claim_position: None,
                        gross_quote: None, instrument: Some(fill.instrument), fee_asset: Some(fill.fee_asset),
                        venue_order_id: fill.venue_order_id, client_order_id: fill.client_order_id,
                        native_trade_id: id.to_string(), side: Side::Buy, qty: fill.qty,
                        price: fill.price, fee: fill.fee, at_ns: 1000,
                    });
                }
                if recover {
                    let report = f.core.reconcile(&page, &f.logical, &f.mono).unwrap();
                    assert_eq!(report.installed_fills.len(), 2);
                    let duplicate = f.core.reconcile(&page, &f.logical, &f.mono).unwrap();
                    assert!(duplicate.installed_fills.is_empty() && duplicate.unresolved_fills.is_empty());
                }
                let sell = make_proposal(&f, 1, Side::Sell, "105", "1");
                let admitted = f.core.admit(&sell, &f.logical, &f.mono, None).unwrap();
                let order = &admitted.order_refs[0];
                f.core.install_transport_fact(&transport_start(&f, order, 2), &f.logical, &f.mono).unwrap();
                let mut fill = fill_report(&f, order, VenueReportKind::Filled, "1", "105", "0", "101");
                fill.venue = order.venue.clone();
                f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
                let book = f.core.ledger().strategy(&f.strategy).unwrap();
                assert_eq!(book.realized_pnl, Cash::parse("5").unwrap());
                assert_eq!(book.lot_cost(&AssetId::new("BTC").unwrap()).unwrap(), Cash::parse("110").unwrap());
                let mut replay = EconomicCore::from_state_json(&opening).unwrap();
                replay.replay_events(&f.core.drain_events()).unwrap();
                assert_eq!(replay.to_state_json(), f.core.to_state_json());
            }
        }
    }

    #[test]
    fn reconcile_installs_missing_trades_and_blocks_unknown_orders() {
        let mut fixture = fixture();
        let receipt = fixture
            .core
            .admit(&make_proposal(&fixture, 0, Side::Buy, "100", "1"), &fixture.logical, &fixture.mono, None)
            .unwrap();
        let client_id = receipt.order_refs[0].client_order_id.as_str().to_string();
        let observed = ObservedVenueState {
            trades: vec![VenueTrade {
                claim_position: None,
                gross_quote: None,
                instrument: None,
                fee_asset: None,
                venue_order_id: "v1".into(),
                client_order_id: client_id.clone(),
                native_trade_id: "t-recover".into(),
                side: Side::Buy,
                qty: Qty::parse("1").unwrap(),
                price: Price::parse("100").unwrap(),
                fee: Cash::parse("0.1").unwrap(),
                at_ns: 1000,
            }],
            open_client_order_ids: vec![],
        };
        let mut foreign = observed.clone();
        foreign.trades[0].instrument = Some(InstrumentId::new("ETHUSDT").unwrap());
        let mismatch = fixture
            .core
            .reconcile(&foreign, &fixture.logical, &fixture.mono)
            .unwrap();
        assert!(!mismatch.can_send && mismatch.installed_fills.is_empty());
        assert_eq!(mismatch.unresolved_fills, vec!["t-recover"]);
        assert!(fixture
            .core
            .order_by_client_id(&client_id)
            .unwrap()
            .fills
            .is_empty());
        let report = fixture
            .core
            .reconcile(&observed, &fixture.logical, &fixture.mono)
            .unwrap();
        // BTC and ETH native trade numbers are independent. The valid BTC report
        // settles, while the conflicting market binding for ETH remains visible.
        assert!(!report.can_send);
        assert_eq!(report.unresolved_fills, vec!["t-recover"]);
        assert_eq!(report.installed_fills, vec!["t-recover".to_string()]);
        let unknown = ObservedVenueState {
            open_client_order_ids: vec!["never-installed".into()],
            ..ObservedVenueState::default()
        };
        let report = fixture
            .core
            .reconcile(&unknown, &fixture.logical, &fixture.mono)
            .unwrap();
        assert!(!report.can_send);
        assert_eq!(report.unknown_open_orders, vec!["never-installed".to_string()]);
    }

    fn transport_start(fixture: &Fixture, order_ref: &ApprovedOrderRef, sequence: u64) -> TransportFact {
        TransportFact {
            writer_id: "gw1".into(),
            writer_sequence: sequence,
            attempt_id: SendAttemptId::derive(order_ref.logical_order_id, 1, 0),
            logical_order_id: order_ref.logical_order_id,
            kind: crate::event::TransportKind::WriterStarted,
            wire_digest: Digest::of(b"wire"),
            clock: fixture.mono.clone(),
            causal_ref: None,
        }
    }

    fn fill_report(
        fixture: &Fixture,
        order_ref: &ApprovedOrderRef,
        kind: VenueReportKind,
        qty: &str,
        price: &str,
        fee: &str,
        native_trade_id: &str,
    ) -> VenueReport {
        VenueReport {
            claim_position: None,
            gross_quote: None,
            venue: VenueId::new("sim").unwrap(),
            account: crate::ids::AccountId::new("acct-sim").unwrap(),
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            venue_order_id: format!("v-{}", native_trade_id),
            client_order_id: order_ref.client_order_id.as_str().to_string(),
            native_trade_id: Some(native_trade_id.to_string()),
            kind,
            qty: Qty::parse(qty).unwrap(),
            price: Price::parse(price).unwrap(),
            fee: Cash::parse(fee).unwrap(),
            fee_asset: AssetId::new("USDT").unwrap(),
            time: fixture.logical.clone(),
            provenance: "sim".into(),
        }
    }

    #[test]
    fn fill_without_positive_quantity_is_refused_before_any_state_change() {
        let mut f = fixture();
        let proposal = make_proposal(&f, 0, Side::Buy, "100", "1");
        let receipt = f.core.admit(&proposal, &f.logical, &f.mono, None).unwrap();
        let order_ref = receipt.order_refs[0].clone();
        let opening = f.core.to_state_json();
        // A fill report must carry a positive quantity. The rule is enforced at the
        // Core entry point, so no pending-fill, fill or ledger state is touched.
        let report = fill_report(
            &f,
            &order_ref,
            VenueReportKind::Filled,
            "0",
            "100",
            "0",
            "zero-quantity-fill",
        );
        let error = f.core.apply_report(&report, &f.logical, &f.mono).unwrap_err();
        assert!(matches!(error, EconError::InvalidInput(_)), "unexpected {error:?}");
        assert_eq!(f.core.to_state_json(), opening);
        assert!(f
            .core
            .order(&order_ref.logical_order_id)
            .unwrap()
            .fills
            .is_empty());
    }

    #[test]
    fn spot_quote_sized_buy_uses_consideration_and_replays_variable_base_fill() {
        let mut f = fixture_in(Mode::LiveControlled, "binance");
        let opening = f.core.to_state_json();
        f.core.drain_events();
        let quote = Cash::parse("101.12345678").unwrap();
        let price = Price::parse("100").unwrap();
        let mut proposal = make_proposal(&f, 0, Side::Buy, "100", "1");
        proposal.actions = vec![Action::PlaceNative {
            venue: VenueId::new("binance").unwrap(),
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            product: Product::Spot,
            side: Side::Buy,
            price,
            qty: Qty::ZERO,
            total_pusd: None,
            reduce_only: false,
            native_order: crate::native_order::NativeOrder {
                order_type: "MARKET".into(),
                quote_order_qty: Some(quote),
                ..Default::default()
            },
        }];
        let receipt = f.core.admit(&proposal, &f.logical, &f.mono, Some(price)).unwrap();
        let order_ref = &receipt.order_refs[0];
        assert_eq!(order_ref.reserved_cash, Cash::parse("101.22458024").unwrap());
        f.core.install_transport_fact(&transport_start(&f, order_ref, 1), &f.logical, &f.mono).unwrap();
        let mut report = fill_report(&f, order_ref, VenueReportKind::Filled, "2.02", "50", "0.101", "spot1");
        report.venue = order_ref.venue.clone();
        report.fee_asset = AssetId::new("BTC").unwrap();
        report.fee = Cash::parse("0.001").unwrap();
        report.gross_quote = Some(Cash::parse("101").unwrap());
        f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
        let order = f.core.order(&order_ref.logical_order_id).unwrap();
        assert_eq!(order.filled_qty, Cash::parse("2.02").unwrap());
        assert_eq!(order.spent_principal, Cash::parse("101").unwrap());
        assert_eq!(order.fees, Cash::ZERO);
        assert!(order.reserved_cash.is_zero());
        let live_state = f.core.to_state_json();
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&f.core.drain_events()).unwrap();
        assert_eq!(replay.to_state_json(), live_state);
        assert_eq!(EconomicCore::from_state_json(&live_state).unwrap().to_state_json(), live_state);
    }

    #[test]
    fn operator_cancel_binds_target_preserves_reserve_and_replays_once() {
        let mut f = fixture_in(Mode::LiveControlled, "binance");
        let price = Price::parse("100").unwrap();
        let mut proposal = make_proposal(&f, 0, Side::Sell, "100", "1");
        proposal.actions = vec![Action::PlaceNative {
            venue: VenueId::new("binance").unwrap(),
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            product: Product::Spot, side: Side::Sell, price,
            qty: Qty::parse("1").unwrap(), total_pusd: None, reduce_only: false,
            native_order: crate::native_order::NativeOrder {
                order_type: "STOP_LOSS".into(),
                trigger_price: Some(Price::parse("90").unwrap()),
                ..Default::default()
            },
        }];
        let deadline = f.mono.ticks_ns + 100;
        let admission = f.core.admit_inner(&proposal, &f.logical, &f.mono,
            |_| Some(price), &[], Some(deadline)).unwrap();
        let order = &admission.receipt.order_refs[0];
        let target = order.logical_order_id;
        f.core.install_transport_fact(&transport_start(&f, order, 1), &f.logical, &f.mono).unwrap();
        let mut ack = fill_report(&f, order, VenueReportKind::Accepted, "0", "100", "0", "operator-a");
        ack.venue = order.venue.clone();
        ack.native_trade_id = None;
        f.core.apply_report(&ack, &f.logical, &f.mono).unwrap();
        f.core.drain_events();
        let before = f.core.to_state_json();
        let rev = Digest::of_json(&f.core.order(&target).unwrap().to_state_json());
        let generation = f.core.auth_generation();
        let request = Digest::of(b"one selected order");
        let cancel = |core: &mut EconomicCore, owner: &StrategyId, digest, key, req| {
            core.operator_cancel(owner, target, generation, digest, key, req,
                deadline, &f.logical, &f.mono)
        };
        assert!(cancel(&mut f.core, &StrategyId::new("other").unwrap(), rev, "a", request).is_err());
        assert!(cancel(&mut f.core, &f.strategy, Digest::ZERO, "a", request).is_err());
        assert_eq!(before, f.core.to_state_json());
        let (seq, first) = cancel(&mut f.core, &f.strategy, rev, "a", request).unwrap();
        assert_eq!(first.unwrap().native_order_id(), Some("v-operator-a"));
        let (again, action) = cancel(&mut f.core, &f.strategy, rev, "a", request).unwrap();
        assert_eq!(again, seq);
        assert!(action.is_none());
        assert!(cancel(&mut f.core, &f.strategy, rev, "a", Digest::ZERO).is_err());
        let after = Digest::of_json(&f.core.order(&target).unwrap().to_state_json());
        assert!(cancel(&mut f.core, &f.strategy, after, "b", request).is_err());
        assert!(f.core.order(&target).unwrap().is_open());
        let mut replay = EconomicCore::from_state_json(&before).unwrap();
        assert_eq!(replay.ledger().to_state_json(), f.core.ledger().to_state_json());
        replay.replay_events(&f.core.drain_events()).unwrap();
        assert_eq!(replay.to_state_json(), f.core.to_state_json());
        assert!(cancel(&mut replay, &f.strategy, rev, "a", request).unwrap().1.is_none());
    }

    #[test]
    fn resting_cancel_uses_fresh_dispatch_window_after_placement_deadline() {
        let mut f = fixture_in(Mode::LiveControlled, "binance");
        let valuation = Price::parse("100").unwrap();
        let mut proposal = make_proposal(&f, 0, Side::Sell, "100", "1");
        let terms = crate::native_order::NativeOrder {
            order_type: "STOP_LOSS".into(),
            trigger_price: Some(Price::parse("90").unwrap()),
            ..Default::default()
        };
        proposal.actions = vec![Action::PlaceNative {
            venue: VenueId::new("binance").unwrap(),
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            product: Product::Spot,
            side: Side::Sell,
            price: valuation,
            qty: Qty::parse("1").unwrap(),
            total_pusd: None,
            reduce_only: false,
            native_order: terms.clone(),
        }];
        let placement_deadline = f.mono.ticks_ns + 100;
        let admitted = f.core.admit_inner(&proposal, &f.logical, &f.mono, |_| Some(valuation), &[], Some(placement_deadline)).unwrap();
        let reference = &admitted.receipt.order_refs[0];
        f.core.install_transport_fact(&transport_start(&f, reference, 1), &f.logical, &f.mono).unwrap();
        let opening = f.core.to_state_json();
        f.core.drain_events();
        let mut cancel = make_proposal(&f, 1, Side::Sell, "100", "1");
        cancel.actions = vec![Action::Cancel {
            venue: reference.venue.clone(),
            instrument: reference.instrument.clone(),
            target: reference.logical_order_id,
        }];
        f.mono.ticks_ns = placement_deadline + 1;
        let cancel_deadline = f.mono.ticks_ns + 100;
        let canceled = f.core.admit_inner(&cancel, &f.logical, &f.mono, |_| None, &[], Some(cancel_deadline)).unwrap();
        let intent = &canceled.cancel_intents[0];
        assert_eq!(intent.target().deadline_mono_ns, cancel_deadline);
        assert_eq!(intent.target().native_order, Some(terms));
        let mut restored = EconomicCore::from_state_json(&opening).unwrap();
        restored.replay_events(&f.core.drain_events()).unwrap();
        assert_eq!(restored.to_state_json(), f.core.to_state_json());
    }

    #[test]
    fn otoco_prefunds_the_working_leg_and_one_pending_leg() {
        use crate::native_order::{NativeOrder, OcoLeg};
        let mut f = fixture_in(Mode::LiveControlled, "binance");
        let reference = Price::parse("100").unwrap();
        let make_limit = |kind: &str, price: &str, time_in_force: Option<&str>| Box::new(OcoLeg {
            order_type: kind.into(),
            price: Some(Price::parse(price).unwrap()),
            time_in_force: time_in_force.map(str::to_owned),
            trigger_price: None,
            trailing_delta: None,
            iceberg_qty: None,
        });
        let mut stop = make_limit("STOP_LOSS_LIMIT", "110", Some("GTC"));
        stop.trigger_price = Some(Price::parse("109").unwrap());
        let mut proposal = make_proposal(&f, 0, Side::Buy, "100", "1");
        proposal.actions = vec![Action::PlaceNative {
            venue: VenueId::new("binance").unwrap(),
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            product: Product::Spot,
            side: Side::Buy,
            price: reference,
            qty: Qty::parse("3").unwrap(),
            total_pusd: None,
            reduce_only: false,
            native_order: NativeOrder {
                order_type: "OTOCO".into(),
                working: Some(make_limit("LIMIT", "99", Some("GTC"))),
                working_qty: Some(Qty::parse("1").unwrap()),
                pending_qty: Some(Qty::parse("2").unwrap()),
                above: Some(stop),
                below: Some(make_limit("LIMIT_MAKER", "90", None)),
                ..Default::default()
            },
        }];
        let receipt = f.core.admit(&proposal, &f.logical, &f.mono, Some(reference)).unwrap();
        let approved = &receipt.order_refs[0];
        assert_eq!(approved.reserved_cash, Cash::parse("319.319").unwrap());
        let view = f.core.risk_view(&f.strategy).unwrap();
        assert_eq!(view.open_orders, 3);
        assert_eq!(view.in_flight_notional, Cash::parse("319").unwrap());

        let mut ack = fill_report(&f, approved, VenueReportKind::Accepted, "0", "100", "0", "unused");
        ack.venue = approved.venue.clone();
        ack.venue_order_id = "otoco:912".into();
        ack.native_trade_id = None;
        f.core.apply_report(&ack, &f.logical, &f.mono).unwrap();
        let id = approved.logical_order_id;
        let reserve = f.core.order(&id).unwrap().reserved_cash;
        let mut cancel = ack.clone();
        cancel.kind = VenueReportKind::Canceled;
        cancel.qty = Qty::parse("1.5").unwrap();
        f.core.apply_report(&cancel, &f.logical, &f.mono).unwrap();
        let mut child = cancel;
        child.venue_order_id = "913".into();
        child.kind = VenueReportKind::Expired;
        assert!(f.core.observe_terminal_dispute(&child, &f.logical, &f.mono).is_err());
        assert!(!f.core.terminal_disputed(&id));
        child.venue_order_id = ack.venue_order_id;
        assert!(f.core.observe_terminal_dispute(&child, &f.logical, &f.mono).unwrap());
        assert_eq!(f.core.order(&id).unwrap().reserved_cash, reserve);
    }

    #[test]
    fn usd_m_hedge_books_opposing_positions_and_replays_a_long_only_stop() {
        let mut f = fixture_for(Mode::LiveControlled, "binance", Product::Perpetual);
        f.core.set_perp_hedge_mode().unwrap();
        let opening = f.core.to_state_json();
        f.core.drain_events();
        let price = Price::parse("100").unwrap();
        let exchange = VenueId::new("binance").unwrap();
        let symbol = InstrumentId::new("BTCUSDT").unwrap();
        for (slot, execution_side, position_side, size) in [
            (1, Side::Buy, PositionSide::Long, "2"),
            (2, Side::Sell, PositionSide::Short, "1"),
            (3, Side::Sell, PositionSide::Long, "1"),
        ] {
            let is_stop = slot == 3;
            let mut proposal = make_proposal(&f, slot, execution_side, "100", size);
            proposal.actions = vec![Action::PlaceNative {
                venue: exchange.clone(),
                instrument: symbol.clone(),
                product: Product::Perpetual,
                side: execution_side,
                price,
                qty: Qty::parse(size).unwrap(),
                total_pusd: None,
                reduce_only: false,
                native_order: crate::native_order::NativeOrder {
                    order_type: if is_stop { "STOP_MARKET" } else { "LIMIT" }.into(),
                    time_in_force: (!is_stop).then(|| "GTC".into()),
                    trigger_price: is_stop.then(|| Price::parse("90").unwrap()),
                    position_side: Some(position_side.as_str().into()),
                    ..Default::default()
                },
            }];
            let receipt = f.core.admit(&proposal, &f.logical, &f.mono, Some(price)).unwrap();
            let approved = &receipt.order_refs[0];
            assert_eq!(approved.perp_options.reduce_only, is_stop);
            f.core.install_transport_fact(&transport_start(&f, approved, u64::from(slot)), &f.logical, &f.mono).unwrap();
            let mut fill = fill_report(&f, approved, VenueReportKind::Filled, size, if is_stop { "90" } else { "100" }, "0.1", &slot.to_string());
            fill.venue = exchange.clone();
            f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
        }
        let long = f.core.perp().position_on(&f.strategy, &symbol, PositionSide::Long).unwrap();
        let short = f.core.perp().position_on(&f.strategy, &symbol, PositionSide::Short).unwrap();
        assert_eq!(long.qty, Cash::parse("1").unwrap());
        assert_eq!(short.qty, Cash::parse("-1").unwrap());
        assert_eq!(long.realized_pnl, Cash::parse("-10").unwrap());
        assert_eq!(short.realized_pnl, Cash::ZERO);
        assert_eq!(f.core.risk_view(&f.strategy).unwrap().position_notional, Cash::parse("200").unwrap());
        let live_state = f.core.to_state_json();
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&f.core.drain_events()).unwrap();
        assert_eq!(replay.to_state_json(), live_state);
        assert_eq!(EconomicCore::from_state_json(&live_state).unwrap().to_state_json(), live_state);
    }

    #[test]
    fn usd_m_estimate_requires_operator_policy_and_reprices_only_unfilled_quantity() {
        use crate::event::{Level, MarketCut};
        let mut f = fixture_for(Mode::LiveControlled, "binance", Product::Perpetual);
        let mut config=f.core.config.clone();
        config.risk_contract_version=POSITION_RISK_VERSION.into();
        config.limits.max_account_position_notional=Cash::parse("1180").unwrap();
        let ledger=f.core.ledger.clone();
        f.core=EconomicCore::new(config,f.timeline.clone()).unwrap();
        f.core.ledger=ledger;
        let symbol = InstrumentId::new("BTCUSDT").unwrap();
        let venue = VenueId::new("binance").unwrap();
        let valuation = Price::parse("100").unwrap();
        let make = |slot| {
            let mut proposal = make_proposal(&f, slot, Side::Buy, "100", "10");
            proposal.actions = vec![Action::PlaceNative {
                venue: venue.clone(), instrument: symbol.clone(), product: Product::Perpetual,
                side: Side::Buy, price: valuation, qty: Qty::parse("10").unwrap(), total_pusd: None, reduce_only: false,
                native_order: crate::native_order::NativeOrder {
                    order_type: "LIMIT".into(), time_in_force: Some("GTC".into()), price_match: Some("OPPONENT_5".into()),
                    ..Default::default()
                },
            }];
            proposal
        };
        let proposal = make(0);
        let bids = vec![Level { price: Price::parse("99").unwrap(), qty: Qty::parse("50").unwrap() }];
        let asks = (100..=104).map(|price| Level { price: Price::parse(&price.to_string()).unwrap(), qty: Qty::parse("3").unwrap() }).collect();
        let books = [(symbol.clone(), MarketCut {
            venue: venue.clone(), instrument: symbol.clone(), cut_ref: proposal.cut_ref.clone(), bids, asks, last_price: Some(valuation),
        })].into();
        let mut denied = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        assert!(matches!(denied.admit_with_execution_books(&proposal, &f.logical, &f.mono, |_| Some(valuation), &[], None, &books)
            .unwrap().receipt.disposition, Disposition::Rejected { ref code, .. } if code == "PERP_ESTIMATE_AUTHORITY_REQUIRED"));
        f.core.install_perp_execution_policies(vec![crate::perp_execution::PerpExecutionPolicy {
            strategy: f.strategy.clone(), instrument: symbol.clone(), authority_ref: "approved-fixture".into(),
            estimate_opening: true, close_sides: Vec::new(),
        }]).unwrap();
        let opening = f.core.to_state_json();
        f.core.drain_events();
        let receipt = f.core.admit_with_execution_books(&proposal, &f.logical, &f.mono, |_| Some(valuation), &[], None, &books).unwrap().receipt;
        let approved = &receipt.order_refs[0];
        assert_eq!(approved.price, Price::parse("104").unwrap());
        assert_eq!(approved.perp_estimate.as_ref().unwrap().cut_digest, proposal.cut_ref.digest());
        f.core.install_transport_fact(&transport_start(&f, approved, 1), &f.logical, &f.mono).unwrap();
        let mut fill = fill_report(&f, approved, VenueReportKind::PartiallyFilled, "3", "109", "0.1", "estimate-trade");
        fill.venue = venue;
        f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
        let mut acknowledged = fill.clone();
        acknowledged.kind = VenueReportKind::Accepted;
        acknowledged.native_trade_id = None;
        acknowledged.qty = Qty::ZERO;
        acknowledged.fee = Cash::ZERO;
        acknowledged.price = Price::parse("110").unwrap();
        f.core.apply_report(&acknowledged, &f.logical, &f.mono).unwrap();
        f.core.apply_report(&acknowledged, &f.logical, &f.mono).unwrap();
        let order = f.core.order(&approved.logical_order_id).unwrap();
        let outstanding = Cash::parse("7").unwrap();
        let expected = f.core.perp_params.initial_margin(acknowledged.price, outstanding).unwrap()
            .checked_add(Cash::parse("0.77").unwrap()).unwrap();
        assert_eq!(order.reserved_cash, expected);
        assert_eq!(order.estimated_fill_notional, Cash::parse("327").unwrap());
        assert_eq!(f.core.risk_view(&f.strategy).unwrap().in_flight_notional, Cash::parse("770").unwrap());
        let mut next=make_proposal(&f,2,Side::Buy,"100","1");
        if let Action::PlaceIoc{product,..}=&mut next.actions[0]{*product=Product::Perpetual;}
        let mut snap=EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        for core in [&mut f.core,&mut snap] {
            let result=core.admit(&next,&f.logical,&f.mono,Some(valuation)).unwrap();
            assert!(matches!(result.disposition,Disposition::Rejected{ref code} if code=="POSITION_LIMIT"),"{:?}",result.disposition);
        }
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&f.core.drain_events()).unwrap();
        assert_eq!(replay.to_state_json(), f.core.to_state_json());
    }

    #[test]
    fn usd_m_estimate_records_over_limit_fill_and_allows_portfolio_reduction() {
        check_estimated_risk_exit(false);
        check_estimated_risk_exit(true);
    }

    fn check_estimated_risk_exit(cumulative_limit: bool) {
        use crate::event::{Level, MarketCut};
        let mut f = fixture_for(Mode::LiveControlled, "binance", Product::Perpetual);
        if cumulative_limit {
            f.core.config.capital.max_cumulative_notional = Some(Cash::parse("100").unwrap());
        } else {
            f.core.config.limits.max_order_notional = Cash::parse("100").unwrap();
        }
        let instrument = InstrumentId::new("BTCUSDT").unwrap();
        let venue = VenueId::new("binance").unwrap();
        f.core.install_perp_execution_policies(vec![crate::perp_execution::PerpExecutionPolicy {
            strategy: f.strategy.clone(), instrument: instrument.clone(), authority_ref: "fixture-estimate".into(),
            estimate_opening: true, close_sides: Vec::new(),
        }]).unwrap();
        let valuation = Price::parse("95").unwrap();
        let mut proposal = make_proposal(&f, 0, Side::Buy, "95", "1");
        proposal.actions = vec![Action::PlaceNative {
            venue: venue.clone(), instrument: instrument.clone(), product: Product::Perpetual,
            side: Side::Buy, price: valuation, qty: Qty::parse("1").unwrap(), total_pusd: None, reduce_only: false,
            native_order: crate::native_order::NativeOrder { order_type: "MARKET".into(), ..Default::default() },
        }];
        let books = [(instrument.clone(), MarketCut {
            venue: venue.clone(), instrument: instrument.clone(), cut_ref: proposal.cut_ref.clone(),
            bids: vec![Level { price: Price::parse("90").unwrap(), qty: Qty::parse("5").unwrap() }],
            asks: vec![Level { price: Price::parse("95").unwrap(), qty: Qty::parse("5").unwrap() }],
            last_price: None,
        })].into();
        let opening = f.core.admit_with_execution_books(&proposal, &f.logical, &f.mono, |_| Some(valuation), &[], None, &books).unwrap();
        let order = &opening.receipt.order_refs[0];
        f.core.install_transport_fact(&transport_start(&f, order, 1), &f.logical, &f.mono).unwrap();
        let mut expensive = fill_report(&f, order, VenueReportKind::Filled, "1", "150", "0.15", "gap");
        expensive.venue = venue.clone();
        f.core.apply_report(&expensive, &f.logical, &f.mono).unwrap();
        assert_eq!(f.core.perp.position(&f.strategy, &instrument).unwrap().entry_price, Price::parse("150").unwrap());
        let make_limit = |slot, side, size, fixture: &Fixture| {
            let mut proposal = make_proposal(fixture, slot, side, "95", size);
            let Action::PlaceIoc { product, .. } = &mut proposal.actions[0] else { unreachable!() };
            *product = Product::Perpetual;
            proposal
        };
        let more = make_limit(1, Side::Buy, "0.1", &f);
        assert!(matches!(f.core.admit(&more, &f.logical, &f.mono, Some(valuation)).unwrap().disposition,
            Disposition::Rejected { ref code, .. } if code == "PERP_ESTIMATE_RISK_UNFUNDED"));
        let reduce = make_limit(2, Side::Sell, "1", &f);
        let receipt = f.core.admit(&reduce, &f.logical, &f.mono, Some(valuation)).unwrap();
        let order = &receipt.order_refs[0];
        assert!(order.perp_options.reduce_only);
        f.core.install_transport_fact(&transport_start(&f, order, 2), &f.logical, &f.mono).unwrap();
        let mut reversal = fill_report(&f, order, VenueReportKind::Filled, "1", "100", "0.1", "reduce");
        reversal.venue = venue.clone();
        f.core.apply_report(&reversal, &f.logical, &f.mono).unwrap();
        if cumulative_limit {
            let reopening = make_limit(3, Side::Buy, "0.1", &f);
            assert!(matches!(f.core.admit(&reopening, &f.logical, &f.mono, Some(valuation)).unwrap().disposition,
                Disposition::Rejected { ref code, .. } if code == "CAPITAL_AUTHORIZATION"));
            return;
        }
        for n in 3..=4 {
            let reopened = make_limit(n, Side::Buy, "0.1", &f);
            let receipt = f.core.admit(&reopened, &f.logical, &f.mono, Some(valuation)).unwrap();
            let order = &receipt.order_refs[0];
            f.core.install_transport_fact(&transport_start(&f, order, u64::from(n)), &f.logical, &f.mono).unwrap();
            let mut fill = fill_report(&f, order, VenueReportKind::Filled, "0.1", "95", "0.01", &format!("reopened-{n}"));
            fill.venue = venue.clone();
            f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
        }
    }

    #[test]
    fn usd_m_close_position_needs_whole_side_authority_and_retains_responsibility() {
        let symbol = InstrumentId::new("BTCUSDT").unwrap();
        let venue = VenueId::new("binance").unwrap();
        let price = Price::parse("100").unwrap();
        for whole_side_authorized in [false, true] {
            let mut f = fixture_for(Mode::LiveControlled, "binance", Product::Perpetual);
            if whole_side_authorized {
                f.core.install_perp_execution_policies(vec![crate::perp_execution::PerpExecutionPolicy {
                    strategy: f.strategy.clone(), instrument: symbol.clone(), authority_ref: "approved-entire-long".into(),
                    estimate_opening: false, close_sides: vec![PositionSide::Long],
                }]).unwrap();
            }
            let initial = f.core.to_state_json();
            f.core.drain_events();
            let mut establish = make_proposal(&f, 0, Side::Buy, "100", "1");
            let Action::PlaceIoc { product, .. } = &mut establish.actions[0] else { unreachable!() };
            *product = Product::Perpetual;
            let receipt = f.core.admit(&establish, &f.logical, &f.mono, Some(price)).unwrap();
            let reference = &receipt.order_refs[0];
            f.core.install_transport_fact(&transport_start(&f, reference, 1), &f.logical, &f.mono).unwrap();
            let mut opening = fill_report(&f, reference, VenueReportKind::Filled, "1", "100", "0.1", "establish");
            opening.venue = venue.clone();
            f.core.apply_report(&opening, &f.logical, &f.mono).unwrap();
            let mut close = make_proposal(&f, 1, Side::Sell, "100", "1");
            close.actions = vec![Action::PlaceNative {
                venue: venue.clone(), instrument: symbol.clone(), product: Product::Perpetual,
                side: Side::Sell, price, qty: Qty::ZERO, total_pusd: None, reduce_only: false,
                native_order: crate::native_order::NativeOrder {
                    order_type: "STOP_MARKET".into(), trigger_price: Some(Price::parse("90").unwrap()),
                    close_position: Some(true), ..Default::default()
                },
            }];
            let receipt = f.core.admit(&close, &f.logical, &f.mono, Some(price)).unwrap();
            if !whole_side_authorized {
                assert!(matches!(receipt.disposition, Disposition::Rejected { ref code, .. } if code == "PERP_CLOSE_OWNERSHIP_REQUIRED"));
                continue;
            }
            let reference = &receipt.order_refs[0];
            assert_eq!(reference.close_authority_ref.as_deref(), Some("approved-entire-long"));
            assert_eq!(reference.qty, Qty::parse("1").unwrap());
            f.core.install_transport_fact(&transport_start(&f, reference, 2), &f.logical, &f.mono).unwrap();
            assert!(matches!(f.core.allocate(&StrategyId::new("other-owner").unwrap(), &AssetId::new("USDT").unwrap(), Cash::parse("1").unwrap()),
                Err(EconError::Conflict { what: "whole-side close retains ownership until terminal reconciliation" })));
            let mut additional = make_proposal(&f, 2, Side::Buy, "100", "1");
            let Action::PlaceIoc { product, .. } = &mut additional.actions[0] else { unreachable!() };
            *product = Product::Perpetual;
            assert!(matches!(f.core.admit(&additional, &f.logical, &f.mono, Some(price)).unwrap().disposition,
                Disposition::Rejected { ref code, .. } if code == "PERP_CLOSE_OWNERSHIP_HELD"));
            let mut execution = fill_report(&f, reference, VenueReportKind::Filled, "1", "89", "0.089", "whole-side-stop");
            execution.venue = venue.clone();
            execution.venue_order_id = "algo:7711".into();
            let mut activation = execution.clone();
            activation.kind = VenueReportKind::Accepted;
            activation.native_trade_id = None;
            activation.fee = Cash::ZERO;
            activation.price = Price::ZERO;
            activation.provenance = "binance:close-child".into();
            let mut rejection = activation.clone();
            rejection.qty = Qty::ZERO;
            rejection.kind = VenueReportKind::Rejected;
            rejection.provenance = crate::oms::BINANCE_VERIFIED_ALGO_REJECTION.into();
            let mut untriggered = f.core.clone();
            let mut missing_activation = activation.clone();
            missing_activation.kind = VenueReportKind::Canceled;
            missing_activation.provenance = "binance:terminal".into();
            let before = untriggered.semantic_digest();
            assert!(untriggered.apply_report(&missing_activation, &f.logical, &f.mono).is_err());
            assert_eq!(before, untriggered.semantic_digest());
            untriggered.apply_report(&rejection, &f.logical, &f.mono).unwrap();
            assert_eq!(untriggered.order(&reference.logical_order_id).unwrap().state, OrderState::Rejected);
            f.core.apply_report(&activation, &f.logical, &f.mono).unwrap();
            let activated = f.core.to_state_json();
            let mut after_restart = EconomicCore::from_state_json(&activated).unwrap();
            for core in [&mut f.core, &mut after_restart] {
                assert!(core.apply_report(&rejection, &f.logical, &f.mono).is_err());
                assert_eq!(core.to_state_json(), activated);
            }
            f.core.apply_report(&execution, &f.logical, &f.mono).unwrap();
            assert!(f.core.perp().position(&f.strategy, &symbol).unwrap().is_flat());
            let mut restored = EconomicCore::from_state_json(&initial).unwrap();
            restored.replay_events(&f.core.drain_events()).unwrap();
            assert_eq!(restored.to_state_json(), f.core.to_state_json());
        }
    }

    /// Report the first structural difference between two canonical state documents.
    fn assert_same_state(left: &Json, right: &Json) {
        fn walk(path: &str, left: &Json, right: &Json) {
            match (left, right) {
                (Json::Object(a), Json::Object(b)) => {
                    let keys: std::collections::BTreeSet<&String> =
                        a.keys().chain(b.keys()).collect();
                    for key in keys {
                        match (a.get(key), b.get(key)) {
                            (Some(x), Some(y)) => walk(&format!("{path}.{key}"), x, y),
                            (Some(x), None) => {
                                panic!("state[{path}.{key}] left={x:?} missing on right")
                            }
                            (None, Some(y)) => {
                                panic!("state[{path}.{key}] missing on left right={y:?}")
                            }
                            (None, None) => {}
                        }
                    }
                }
                (Json::Array(a), Json::Array(b)) => {
                    assert_eq!(
                        a.len(),
                        b.len(),
                        "array length differs at {path}: left={} right={}",
                        a.len(),
                        b.len()
                    );
                    for (index, (x, y)) in a.iter().zip(b.iter()).enumerate() {
                        walk(&format!("{path}[{index}]"), x, y);
                    }
                }
                (x, y) => assert_eq!(x, y, "state differs at {path}"),
            }
        }
        walk("state", left, right);
    }

    fn drive_live_sequence(fixture: &mut Fixture) {
        let buy = make_proposal(fixture, 0, Side::Buy, "100", "2");
        let buy_receipt = fixture
            .core
            .admit(&buy, &fixture.logical, &fixture.mono, None)
            .unwrap();
        let buy_ref = buy_receipt.order_refs[0].clone();
        let start = transport_start(fixture, &buy_ref, 1);
        fixture
            .core
            .install_transport_fact(&start, &fixture.logical, &fixture.mono)
            .unwrap();
        let buy_fill = fill_report(
            fixture,
            &buy_ref,
            VenueReportKind::Filled,
            "2",
            "100",
            "0.2",
            "t-buy",
        );
        fixture
            .core
            .apply_report(&buy_fill, &fixture.logical, &fixture.mono)
            .unwrap();
        // Turn 2: sell into the acquired inventory.
        let sell = make_proposal(fixture, 1, Side::Sell, "120", "1");
        let sell_receipt = fixture
            .core
            .admit(&sell, &fixture.logical, &fixture.mono, Some(Price::parse("120").unwrap()))
            .unwrap();
        let sell_ref = sell_receipt.order_refs[0].clone();
        let sell_fill = fill_report(
            fixture,
            &sell_ref,
            VenueReportKind::Filled,
            "1",
            "120",
            "0.12",
            "t-sell",
        );
        fixture
            .core
            .apply_report(&sell_fill, &fixture.logical, &fixture.mono)
            .unwrap();
        // Turn 3: operator stop is a durable economic event.
        fixture
            .core
            .stop("operator-test", &fixture.logical, &fixture.mono)
            .unwrap();
    }

    fn performance_scan_fixture(history: usize) -> Fixture {
        // Synthetic table benchmark, not a funded or real trading history.
        let mut f = fixture();
        let proposal = make_proposal(&f, 0, Side::Buy, "100", "1");
        let receipt = f.core.admit(&proposal, &f.logical, &f.mono, None).unwrap();
        let live = f.core.order(&receipt.order_refs[0].logical_order_id).unwrap().clone();
        for i in 0..history {
            let mut terminal = live.clone();
            terminal.id = LogicalOrderId(Digest::of(format!("r7-terminal-{i}").as_bytes()));
            terminal.state = OrderState::Canceled;
            terminal.terminal_cumulative_qty = Some(terminal.filled_qty);
            terminal.reserved_cash = Cash::ZERO;
            terminal.reserved_qty = Cash::ZERO;
            terminal.reserved_fee = Cash::ZERO;
            assert!(f.core.orders.insert(terminal.id, terminal).is_none());
        }
        f
    }

    fn performance_compare_full_folds(f: &Fixture) {
        let c = &f.core;
        let i = &c.config.descriptor.instrument;
        assert_eq!(c.risk_view(&f.strategy), c.fold_risk_view(&f.strategy, c.orders.values()));
        let fee = !c.is_perp() && c.config.descriptor.spot_fees == SpotFeePolicy::Base && c.config.fee_bps.0 != 0;
        assert_eq!(c.fold_project_order_units(&f.strategy, i, fee, c.orders.obligations()),
            c.fold_project_order_units(&f.strategy, i, fee, c.orders.values()));
        let (settled, projected) = c.strategy_position(&f.strategy, i).unwrap();
        let pending = c.pending_fills.values().any(|(id,_,_)| c.order(id)
            .is_some_and(|o| o.strategy == f.strategy && &o.instrument == i));
        let expected = if pending { None } else { c.fold_project_order_units(&f.strategy, i, fee,
            c.orders.values()).and_then(|delta| settled.checked_add(delta).ok()) };
        assert_eq!(projected, expected);
    }

    #[test]
    fn recovery_obligations_cover_residuals_pending_and_images() {
        fn compare(core: &EconomicCore) {
            // Independent full-table equivalent of the Runtime recovery selector.
            let expected: Vec<_> = core.orders().filter(|(_, order)| {
                order.is_open() || !order.terminal_fills_complete()
                    || core.order_obligation_open(order)
                    || !order.reserved_cash.is_zero() || !order.reserved_qty.is_zero()
                    || !order.reserved_fee.is_zero()
            }).map(|(id, _)| *id).collect();
            assert_eq!(core.recovery_obligations().map(|o| o.id).collect::<Vec<_>>(), expected);
            assert_eq!(core.orders().filter(|(_, row)| core.order_liability_unresolved(row))
                .map(|(id, _)| *id).collect::<Vec<_>>(), expected);
            let active: Vec<_> = core.orders()
                .filter(|(_, o)| o.is_open() || !o.terminal_fills_complete())
                .map(|(id, _)| *id).collect();
            assert_eq!(core.active_orders().map(|o| o.id).collect::<Vec<_>>(), active);
        }

        let mut f = fixture();
        let fee = AssetId::new("BNB").unwrap();
        f.core.config.descriptor.spot_fees = SpotFeePolicy::Third {
            asset: fee.clone(),
            max_per_order: Cash::parse("0.5").unwrap(),
        };
        f.core.config.descriptor.settlement_assets.push(fee.clone());
        f.core.install_balance(&fee, Cash::parse("10").unwrap()).unwrap();
        f.core.allocate(&f.strategy, &fee, Cash::parse("5").unwrap()).unwrap();
        let mut refs = Vec::new();
        for slot in 0..7 {
            let side = if slot == 1 { Side::Sell } else { Side::Buy };
            let proposal = make_proposal(&f, slot, side, "100", "0.1");
            let receipt = f.core.admit(&proposal, &f.logical, &f.mono, None).unwrap();
            let order = receipt.order_refs[0].clone();
            if slot != 6 {
                let mut cancel = fill_report(&f, &order, VenueReportKind::Canceled,
                    "0", "100", "0", &format!("closed-{slot}"));
                cancel.native_trade_id = None;
                f.core.apply_report(&cancel, &f.logical, &f.mono).unwrap();
            }
            refs.push(order);
        }
        f.core.drain_events();
        assert_eq!(f.core.recovery_obligations().count(), 1);

        // Model legacy residuals on otherwise complete terminals. The ledger
        // retains the corresponding funds. None belongs to the active index.
        let dust = Cash::from_raw(1);
        for (slot, asset) in [f.core.config.quote.clone(), f.core.config.base.clone(), fee]
            .into_iter().enumerate() {
            f.core.ledger.strategy_mut(&f.strategy).unwrap().assets.reserve(&asset, dust).unwrap();
            let mut row = f.core.orders.get_mut(&refs[slot].logical_order_id).unwrap();
            match slot {
                0 => row.reserved_cash = dust,
                1 => row.reserved_qty = dust,
                _ => row.reserved_fee = dust,
            }
        }
        let incomplete = refs[4].logical_order_id;
        f.core.orders.get_mut(&incomplete).unwrap().terminal_cumulative_qty = Some(dust);
        // Two distinct pending fills on one terminal, plus overlaps with a
        // residual and an active order, must each yield their owner only once.
        for (i, slot) in [3, 3, 0, 6].into_iter().enumerate() {
            let id = refs[slot].logical_order_id;
            let mut fill = fill_report(&f, &refs[slot], VenueReportKind::PartiallyFilled,
                "0.01", "100", "0", &format!("pending-{i}"));
            if let Some(native) = &f.core.order(&id).unwrap().venue_order_id {
                fill.venue_order_id = native.clone();
            }
            let key = EconomicCore::fill_key(&fill).unwrap();
            *f.core.pending_instruments.entry(fill.instrument.clone()).or_default() += 1;
            f.core.pending_fills.insert(key, (id, fill, f.core.seq.into()));
        }
        assert_eq!(f.core.recovery_obligations().count(), 6);
        assert_eq!(f.core.active_orders().count(), 2);
        compare(&f.core);
        for image in [f.core.recovery_image().unwrap(), f.core.compact_recovery_image().unwrap()] {
            let restored = EconomicCore::from_recovery_image(image).unwrap();
            assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
            assert_eq!(restored.recovery_obligations().count(), 6);
            assert_eq!(restored.pending_fill_count(), 4);
            compare(&restored);
        }

        let mut edited = f.core.clone();
        edited.pending_fills.clear();
        edited.pending_instruments.clear();
        compare(&edited);
        let id = refs[1].logical_order_id;
        let row = edited.orders.remove(&id).unwrap();
        compare(&edited);
        edited.orders.insert(id, row);
        compare(&edited);
        edited.orders.get_mut(&id).unwrap().reserved_qty = Cash::ZERO;
        compare(&edited);
        edited.orders.clear();
        compare(&edited);
    }

    #[test]
    fn performance_order_index_retains_incomplete_terminal_unknown_and_pending() {
        let mut f = performance_scan_fixture(1000);
        let active = f.core.orders.obligations().next().unwrap().id;
        let terminal = f.core.orders.values().find(|o| o.state.is_terminal()).unwrap().id;
        assert_eq!(f.core.orders.len(), 1001);
        assert_eq!(f.core.orders.obligations().count(), 1);
        performance_compare_full_folds(&f);
        // In-place mutation and detached mutation exercise both maintenance paths.
        {
            let mut order = f.core.orders.get_mut(&terminal).unwrap();
            order.terminal_cumulative_qty = Some(order.qty);
        }
        assert_eq!(f.core.orders.obligations().count(), 2);
        performance_compare_full_folds(&f);
        let mut order = f.core.orders.remove(&terminal).unwrap();
        order.state = OrderState::Unknown;
        order.terminal_cumulative_qty = None;
        f.core.orders.insert(terminal, order);
        performance_compare_full_folds(&f);
        {
            let mut order = f.core.orders.get_mut(&terminal).unwrap();
            order.state = OrderState::Canceled;
            order.terminal_cumulative_qty = Some(order.filled_qty);
        }
        assert_eq!(f.core.orders.obligations().count(), 1);
        let first = f.core.order(&active).unwrap();
        let receipt_ref = f.core.decisions.values().next().unwrap().receipt.order_refs[0].clone();
        assert_eq!(first.id, receipt_ref.logical_order_id);
        let report = fill_report(&f, &receipt_ref, VenueReportKind::PartiallyFilled, "0.1", "100", "0", "r7-pending");
        let key = Digest::of(b"r7-pending-key");
        // Pending on a formerly complete terminal must still be visible to the
        // risk iterator, and must block projection without order-cache invalidation.
        {
            let mut order = f.core.orders.get_mut(&terminal).unwrap();
            order.buy_budget = Some(crate::event::BuyBudget { total: Cash::parse("100").unwrap(),
                max_principal: Cash::parse("90").unwrap() });
            order.spent_principal = Cash::parse("10").unwrap();
        }
        performance_compare_full_folds(&f); // complete budget contributes zero
        let before = f.core.risk_view(&f.strategy).unwrap();
        f.core.pending_fills.insert(key, (terminal, report, f.core.seq.into()));
        let after = f.core.risk_view(&f.strategy).unwrap();
        assert_eq!(after.open_orders, before.open_orders + 1);
        assert_eq!(after.in_flight_notional, before.in_flight_notional.checked_add(Cash::parse("80").unwrap()).unwrap());
        let pending = std::collections::BTreeSet::from([terminal]);
        assert_eq!(f.core.orders.risk_orders(&pending).count(), 2);
        performance_compare_full_folds(&f);
        assert!(f.core.strategy_position(&f.strategy, &f.core.config.descriptor.instrument).unwrap().1.is_none());
        f.core.pending_fills.remove(&key);
        performance_compare_full_folds(&f);
    }

    #[test]
    fn estimate_index_keeps_held_and_unsettled_terminals_after_edits() {
        let mut f = fixture_for(Mode::LiveControlled, "binance", Product::Perpetual);
        let id = LogicalOrderId(Digest::of(b"estimated-order"));
        let price = Price::parse("100").unwrap();
        let mut order = OrderEntry::install(id, ClientOrderId::new("est", 1).unwrap(),
            f.strategy.clone(), VenueId::new("binance").unwrap(), InstrumentId::new("BTCUSDT").unwrap(),
            Product::Perpetual, Side::Buy, price, Cash::parse("1").unwrap(),
            Cash::ZERO, Cash::ZERO, 1, i64::MAX, 1);
        order.perp_estimate = Some(crate::perp_execution::PerpEstimate {
            price, cut_digest: Digest::of(b"cut"), authority_ref: "fixture".into(),
        });
        order.state = OrderState::Canceled;
        let orders = &mut f.core.orders;
        orders.insert(id, order);
        assert_eq!(orders.estimated_orders().count(), 1);
        orders.get_mut(&id).unwrap().terminal_cumulative_qty = Some(Cash::ZERO);
        assert_eq!(orders.estimated_orders().count(), 0);
        orders.get_mut(&id).unwrap().estimated_reserve_shortfall = Cash::from_raw(1);
        assert_eq!(orders.estimated_orders().count(), 1);
        {
            let mut row = orders.get_mut(&id).unwrap();
            row.estimated_reserve_shortfall = Cash::ZERO;
            row.terminal_cumulative_qty = Some(Cash::parse("0.5").unwrap());
        }
        assert_eq!(orders.estimated_orders().count(), 1);
        {
            let mut row = orders.get_mut(&id).unwrap();
            row.filled_qty = Cash::parse("0.5").unwrap();
            row.estimated_position_epoch = Some(1);
        }
        assert_eq!(orders.estimated_orders().count(), 1);
        assert_eq!(orders.clone().estimated_orders().count(), 1);
    }

    #[test]
    fn consolidated_order_indexes_match_full_folds_after_mutation() {
        let mut f = performance_scan_fixture(64);
        let ids: Vec<_> = f.core.orders.keys().copied().collect();
        let gain = Cash::parse("100").unwrap();
        let strategy = f.strategy.clone();
        let compare = |c: &EconomicCore| {
            let expected = c.orders.values().filter(|o| o.strategy == strategy && o.side == Side::Buy)
                .try_fold(gain, |total, o| total.checked_sub(o.fees));
            assert_eq!(c.orders.deduct_buy_fees(&strategy, gain), expected);
            assert_eq!(c.orders.discrepancy_orders().map(|o| o.id).collect::<Vec<_>>(),
                c.orders.values().filter(|o| o.close_position_discrepancy).map(|o| o.id).collect::<Vec<_>>());
            assert_eq!(c.orders.estimated_orders().map(|o| o.id).collect::<Vec<_>>(),
                c.orders.values().filter(|o| o.perp_estimate.is_some()).map(|o| o.id).collect::<Vec<_>>());
        };
        for (i, id) in ids.iter().enumerate() {
            let mut order = f.core.orders.get_mut(id).unwrap();
            order.fees = Cash::parse("0.1").unwrap();
            order.close_position_discrepancy = i % 3 == 0;
        }
        compare(&f.core);
        let mut removed = f.core.orders.remove(&ids[0]).unwrap();
        compare(&f.core);
        removed.fees = Cash::parse("-0.1").unwrap(); // preserves signed fallback
        f.core.orders.insert(ids[0], removed);
        compare(&f.core);
        compare(&f.core.clone());
    }

    #[test]
    fn consolidated_recovery_batch_matches_single_events_and_rolls_back_bad_tail() {
        let mut live = fixture();
        let opening = live.core.to_state_json();
        live.core.drain_events();
        drive_live_sequence(&mut live);
        let events = live.core.drain_events();
        assert!(events.len() > 2);
        let mut single = EconomicCore::from_state_json(&opening).unwrap();
        single.replay_events(&events).unwrap();
        let mut batch = EconomicCore::from_state_json(&opening).unwrap();
        batch.replay_batch_atomic(&events.iter().collect::<Vec<_>>()).unwrap();
        assert_eq!(single.to_state_json(), batch.to_state_json());
        let mut bad = events.clone();
        bad.last_mut().unwrap().event_id = Digest::ZERO;
        let mut failed = EconomicCore::from_state_json(&opening).unwrap();
        let before = failed.to_state_json();
        assert!(failed.replay_batch_atomic(&bad.iter().collect::<Vec<_>>()).is_err());
        assert_eq!(failed.to_state_json(), before);
    }

    #[test]
    fn performance_projection_cache_survives_non_order_sequence_and_rebuilds_after_restore() {
        let mut f = fixture();
        let i = f.core.config.descriptor.instrument.clone();
        let key = (f.strategy.clone(), i.clone(), false);
        let opening = f.core.to_state_json();
        f.core.drain_events();
        let p = make_proposal(&f, 0, Side::Buy, "100", "1");
        f.core.admit(&p, &f.logical, &f.mono, None).unwrap();
        let expected = f.core.strategy_position(&f.strategy, &i);
        assert!(f.core.orders.cached_projection(&key).is_some());
        // Advance an actual non-placement decision; no order table mutation.
        let seq_before = f.core.seq();
        let mut p = make_proposal(&f, 1, Side::Buy, "100", "1");
        p.actions = vec![Action::NoOrder];
        let no_order = f.core.admit(&p, &f.logical, &f.mono, None).unwrap();
        assert_eq!(no_order.disposition, Disposition::Accepted);
        assert!(no_order.order_refs.is_empty());
        assert!(f.core.seq() > seq_before);
        assert!(f.core.orders.cached_projection(&key).is_some());
        assert_eq!(f.core.strategy_position(&f.strategy, &i), expected);
        performance_compare_full_folds(&f);
        let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        assert!(restored.orders.cached_projection(&key).is_none());
        assert_eq!(restored.strategy_position(&f.strategy, &i), expected);
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&f.core.drain_events()).unwrap();
        assert_eq!(replay.strategy_position(&f.strategy, &i), expected);
        assert_eq!(replay.to_state_json(), f.core.to_state_json());
    }

    #[test]
    fn performance_scan_matches_real_event_replay_prefixes() {
        let mut live = fixture();
        let opening = live.core.to_state_json();
        live.core.drain_events();
        drive_live_sequence(&mut live);
        let events = live.core.drain_events();
        performance_compare_full_folds(&live);
        let mut restored = fixture();
        restored.core = EconomicCore::from_state_json(&opening).unwrap();
        for event in &events {
            restored.core.replay_event(event).unwrap();
            performance_compare_full_folds(&restored);
        }
        assert_eq!(restored.core.to_state_json(), live.core.to_state_json());
    }

    #[test]
    #[ignore = "explicit release microbenchmark; synthetic retained orders, not full-chain latency"]
    fn performance_order_scan_release_probe() {
        use std::hint::black_box;
        use std::time::Instant;
        for history in [0, 1_000, 10_000, 100_000] {
            let f = performance_scan_fixture(history);
            let c = &f.core;
            let i = &c.config.descriptor.instrument;
            performance_compare_full_folds(&f);
            assert_eq!(c.orders.obligations().count(), 1);
            let iterations = 300;
            // Three paired samples, alternating order, keeping outputs live.
            for round in 0..3 {
                let mut risk_ns = [0u128;2];
                let mut projection_ns = [0u128;2];
                for kind in if round % 2 == 0 { [0,1] } else { [1,0] } {
                    let start = Instant::now();
                    for _ in 0..iterations {
                        let r = if kind == 0 { c.fold_risk_view(black_box(&f.strategy), c.orders.values()) }
                            else { c.risk_view(black_box(&f.strategy)) };
                        black_box(r.unwrap());
                    }
                    risk_ns[kind] = start.elapsed().as_nanos();
                    let start = Instant::now();
                    for _ in 0..iterations {
                        let r = if kind == 0 { c.fold_project_order_units(black_box(&f.strategy), i, false, c.orders.values()) }
                            else { c.fold_project_order_units(black_box(&f.strategy), i, false, c.orders.obligations()) };
                        black_box(r);
                    }
                    projection_ns[kind] = start.elapsed().as_nanos();
                }
                println!("R7_SCAN history={history} candidates=1 round={round} iterations={iterations} full_risk_ns={} indexed_risk_ns={} full_projection_ns={} indexed_projection_ns={}", risk_ns[0], risk_ns[1], projection_ns[0], projection_ns[1]);
            }
        }
    }

    include!("financial_regressions.rs");

    #[test]
    fn replay_prefix_reproduces_live_semantic_digest() {
        let mut fixture = fixture();
        let opening = fixture.core.to_state_json();
        let opening_restored = EconomicCore::from_state_json(&opening).unwrap();
        assert_eq!(
            opening_restored.semantic_digest(),
            fixture.core.semantic_digest()
        );

        drive_live_sequence(&mut fixture);
        let events = fixture.core.drain_events();
        assert!(events.len() >= 10, "journal is too small: {}", events.len());
        let live_digest = fixture.core.semantic_digest();
        let live_state = fixture.core.to_state_json();

        let mut restored = EconomicCore::from_state_json(&opening).unwrap();
        let summary = restored.replay_events(&events).unwrap();
        assert_eq!(summary.applied, events.len() as u64);
        assert_eq!(summary.duplicates, 0);
        assert_same_state(&restored.semantic_snapshot(), &fixture.core.semantic_snapshot());
        assert_eq!(restored.semantic_digest(), live_digest);
        assert_eq!(
            restored.to_state_json().canonical_string(),
            live_state.canonical_string()
        );
        assert_eq!(restored.seq(), fixture.core.seq());
        assert_eq!(
            restored.financial_revision(),
            fixture.core.financial_revision()
        );
        assert_eq!(restored.last_event_id(), fixture.core.last_event_id());
        assert_eq!(restored.next_client_ordinal(), fixture.core.next_client_ordinal());
        assert!(restored.is_stopped());
        let book_live = fixture
            .core
            .ledger()
            .strategy(&fixture.strategy)
            .unwrap();
        let book_restored = restored.ledger().strategy(&fixture.strategy).unwrap();
        assert_eq!(book_restored, book_live);

        // Idempotent identical re-delivery of the last applied event.
        let last = events.last().unwrap().clone();
        let outcome = restored.replay_event(&last).unwrap();
        assert_eq!(outcome.disposition, ReplayDisposition::Duplicate);
        assert_eq!(restored.semantic_digest(), live_digest);

        // Re-delivery of an already applied older event is idempotent within the session.
        let first = events.first().unwrap();
        let outcome = restored.replay_event(first).unwrap();
        assert_eq!(outcome.disposition, ReplayDisposition::Duplicate);
        // A different event identity at an already applied sequence is a conflict.
        let forged_old = DomainEvent::issue(
            first.domain_id.clone(),
            first.stream_epoch,
            first.sequence,
            DomainEventType::ConflictObserved,
            Json::object().set("code", Json::str("FORGED_OLD")),
            None,
            None,
            None,
            None,
            first.logical_run.clone(),
            first.auth_generation,
            first.financial_revision,
            Vec::new(),
            first.logical_time.clone(),
            first.mono_time.clone(),
            "test",
        );
        assert!(matches!(
            restored.replay_event(&forged_old),
            Err(EconError::DuplicateConflict { .. })
        ));
        assert_eq!(restored.semantic_digest(), live_digest);
    }

    #[test]
    fn replay_rejects_conflicts_gaps_and_tampered_state() {
        let mut fixture = fixture();
        let opening = fixture.core.to_state_json();
        drive_live_sequence(&mut fixture);
        let events = fixture.core.drain_events();
        let live_digest = fixture.core.semantic_digest();
        let last = events.last().unwrap().clone();
        let mut restored = EconomicCore::from_state_json(&opening).unwrap();
        restored.replay_events(&events).unwrap();
        assert_eq!(restored.semantic_digest(), live_digest);

        // Same (stream_epoch, sequence) with different content: conflict, no mutation.
        let conflicting = DomainEvent::issue(
            last.domain_id.clone(),
            last.stream_epoch,
            last.sequence,
            DomainEventType::ConflictObserved,
            Json::object().set("code", Json::str("FORGED")),
            None,
            None,
            None,
            None,
            last.logical_run.clone(),
            last.auth_generation,
            last.financial_revision,
            Vec::new(),
            last.logical_time.clone(),
            last.mono_time.clone(),
            "test",
        );
        assert!(matches!(
            restored.replay_event(&conflicting),
            Err(EconError::DuplicateConflict { .. })
        ));
        assert_eq!(restored.semantic_digest(), live_digest);

        // A sequence gap is a hard conflict.
        let gapped = DomainEvent::issue(
            last.domain_id.clone(),
            last.stream_epoch,
            last.sequence + 2,
            DomainEventType::ConflictObserved,
            Json::object().set("code", Json::str("GAP")),
            None,
            None,
            None,
            None,
            last.logical_run.clone(),
            last.auth_generation,
            last.financial_revision,
            Vec::new(),
            last.logical_time.clone(),
            last.mono_time.clone(),
            "test",
        );
        assert!(matches!(
            restored.replay_event(&gapped),
            Err(EconError::Conflict { .. })
        ));
        assert_eq!(restored.semantic_digest(), live_digest);

        // A tampered snapshot digest is rejected on restore.
        let mut tampered = opening.clone();
        if let Json::Object(ref mut map) = tampered {
            map.insert("digest".into(), Json::str(Digest::ZERO.hex()));
        }
        assert!(EconomicCore::from_state_json(&tampered).is_err());

        // A tampered event effect (payload differs from the live settlement) is rejected
        // atomically: the core must keep its pre-call digest.
        let mut restored2 = EconomicCore::from_state_json(&opening).unwrap();
        let fill_event = events
            .iter()
            .find(|event| event.event_type == DomainEventType::FillApplied)
            .unwrap();
        let mut forged_payload = fill_event.payload.clone();
        if let Json::Object(ref mut map) = forged_payload {
            map.insert("fee".into(), Json::str("999"));
        }
        let forged = DomainEvent::issue(
            fill_event.domain_id.clone(),
            fill_event.stream_epoch,
            fill_event.sequence,
            fill_event.event_type,
            forged_payload,
            fill_event.order_ref,
            fill_event.attempt_ref,
            fill_event.fill_ref,
            fill_event.strategy_instance.clone(),
            fill_event.logical_run.clone(),
            fill_event.auth_generation,
            fill_event.financial_revision,
            Vec::new(),
            fill_event.logical_time.clone(),
            fill_event.mono_time.clone(),
            "forged",
        );
        // Replaying the forged event out of order is rejected before effects run.
        let pre_digest = restored2.semantic_digest();
        assert!(restored2.replay_event(&forged).is_err());
        assert_eq!(restored2.semantic_digest(), pre_digest);
    }

    #[test]
    fn replay_without_opening_state_fails_closed() {
        // Events assume management-path opening balances; an empty core must reject.
        let mut fixture = fixture();
        drive_live_sequence(&mut fixture);
        let events = fixture.core.drain_events();
        let template = fixture.core.config().clone();
        let timeline = fixture.timeline.clone();
        let mut empty = EconomicCore::new(template, timeline).unwrap();
        let first_event = events.first().unwrap().clone();
        assert!(empty.replay_event(&first_event).is_err());
        assert_eq!(empty.seq(), 0);
        assert!(empty.drain_events().is_empty());
    }

    #[test]
    fn asset_versions_preserve_unadmitted_requests_across_replay() {
        let mut f = fixture_in(Mode::LiveControlled, "binance");
        let opening = f.core.to_state_json();
        f.core.drain_events();
        let deadline = f.logical.ticks_ns + 1_000_000;
        let late = LogicalTime::new(f.timeline.clone(), deadline);
        let terms = Json::parse(r#"{
            "schema":"myrmeon-order-request/2","account_scope":"acct-sim",
            "book":"personal","origin":"PERSONAL","authorization_generation":1,
            "policy_version":1,"wait_policy":"NO_WAIT",
            "order":{"venue":"binance","product":"SPOT","instrument":"BTCUSDT",
            "side":"BUY","order_type":"LIMIT","time_in_force":"GTC","price":"100",
            "quantity_kind":"BASE","quantity":"1","fee_upper_bps":10}
        }"#).unwrap().set("deadline_ns", Json::str(deadline.to_string()));
        for id in ["withdraw", "reject", "expire"] {
            let request = terms.clone().set("request_id", Json::str(id));
            let confirm = Json::object().set("request_id", Json::str(id))
                .set("terms_sha256", Json::str(Digest::of_json(&request).hex()));
            f.core.submit_personal_request(&request, &confirm, &f.logical, &f.mono).unwrap();
            match id {
                "withdraw" => f.core.withdraw_personal_request(id, &f.logical, &f.mono),
                "reject" => f.core.reject_personal_request(id, "REVIEW_REQUIRED", &f.logical, &f.mono),
                _ => f.core.expire_personal_request(id, &late, &f.mono),
            }.unwrap();
        }
        let events = f.core.drain_events();
        assert_eq!(events.len(), 6);
        let mut restored = EconomicCore::from_state_json(&opening).unwrap();
        let start = restored.seq();
        restored.replay_events(&events).unwrap();
        for core in [&f.core, &restored] {
            assert_eq!(core.asset_version(&core.config.quote), start);
            assert_eq!(core.asset_version(&core.config.base), start);
            assert_eq!(core.active_orders().count(), 0);
        }
        let mut inconsistent = events.last().unwrap().clone();
        inconsistent.payload = inconsistent.payload.set("approved", Json::object());
        assert!(f.core.event_asset_scope(&inconsistent).is_none());
    }

    #[test]
    fn asset_versions_separate_local_holds_from_intervening_fills() {
        let mut f = fixture();
        let opening = f.core.to_state_json();
        f.core.drain_events();
        let quote = f.core.config.quote.clone();
        let base = AssetId::new("BTC").unwrap();
        let mut idle = make_proposal(&f, 0, Side::Buy, "100", "1");
        idle.actions = vec![Action::NoOrder];
        let start = f.core.asset_version(&quote);
        f.core.admit(&idle, &f.logical, &f.mono, None).unwrap();
        assert_eq!(f.core.asset_version(&quote), start);
        let first = make_proposal(&f, 1, Side::Buy, "100", "1");
        let order = f.core.admit(&first, &f.logical, &f.mono, None).unwrap().order_refs[0].clone();
        assert!(f.core.only_new_reservations_since(&quote, start));
        assert!(f.core.only_new_reservations_since(&base, start));
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&f.core.drain_events()).unwrap();
        assert!(replay.only_new_reservations_since(&quote, start));
        let before_fill = f.core.asset_version(&quote);
        let fill = fill_report(&f, &order, VenueReportKind::PartiallyFilled,
            "0.4", "100", "0.04", "crossed-read");
        f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
        let after_fill = f.core.asset_version(&quote);
        let second = make_proposal(&f, 2, Side::Buy, "100", "1");
        f.core.admit(&second, &f.logical, &f.mono, None).unwrap();
        replay.replay_events(&f.core.drain_events()).unwrap();
        for core in [&f.core, &replay] {
            assert!(!core.only_new_reservations_since(&quote, before_fill));
            assert!(!core.only_new_reservations_since(&base, before_fill));
            assert!(core.only_new_reservations_since(&quote, after_fill));
        }
        let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        assert!(!restored.only_new_reservations_since(&quote, after_fill));
    }

    #[test]
    fn asset_versions_are_scoped_incremental_and_replay_identical() {
        let mut f = fixture();
        let opening = f.core.to_state_json();
        let btc = AssetId::new("BTC").unwrap();
        let usdt = AssetId::new("USDT").unwrap();
        let other = AssetId::new("OTHER").unwrap();
        assert_eq!(f.core.asset_version(&btc), 0);
        f.core.asset_version_trace = Some(Vec::new());
        drive_live_sequence(&mut f);
        let btc_after = f.core.asset_version(&btc);
        let usdt_after = f.core.asset_version(&usdt);
        assert!(btc_after > 0 && usdt_after > 0);
        assert_eq!(f.core.asset_version(&other), 0);
        // A scoped inventory risk event for an unrelated asset bumps only it.
        let scope = format!(
            "account-inventory/{}/OTHER",
            f.core.config().descriptor.risk_domain
        );
        f.core
            .change_risk(
                &scope,
                0,
                "account-observer",
                "scoped test",
                None,
                Json::object().set("schema", Json::str("test")),
                &f.logical,
                &f.mono,
            )
            .unwrap();
        assert!(f.core.asset_version(&other) > 0);
        assert_eq!(f.core.asset_version(&btc), btc_after);
        assert_eq!(f.core.asset_version(&usdt), usdt_after);
        // An event whose affected scope cannot be proven falls back to a
        // whole-account version bump (the previous strict behaviour).
        f.core
            .change_risk(
                "account-watch",
                0,
                "account-observer",
                "unscoped test",
                None,
                Json::object().set("latched", Json::Bool(false)),
                &f.logical,
                &f.mono,
            )
            .unwrap();
        let live_btc = f.core.asset_version(&btc);
        let live_usdt = f.core.asset_version(&usdt);
        let live_other = f.core.asset_version(&other);
        assert!(live_btc > btc_after);
        assert_eq!(live_btc, live_usdt);
        assert_eq!(live_btc, live_other);
        let events = f.core.drain_events();
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.asset_version_trace = Some(Vec::new());
        replay.replay_events(&events).unwrap();
        let live_trace = f.core.asset_version_trace.as_ref().unwrap();
        let replay_trace = replay.asset_version_trace.as_ref().unwrap();
        assert_eq!(live_trace.len(), events.len());
        assert_eq!(replay_trace.len(), events.len());
        for ((live, replayed), event) in live_trace.iter().zip(replay_trace).zip(events.iter()) {
            assert_eq!(live.0, event.sequence);
            assert_eq!(live, replayed, "asset versions at event {}", event.sequence);
        }
        assert_eq!(replay.order_instruments, f.core.order_instruments);
        assert_eq!(replay.asset_version(&btc), live_btc);
        assert_eq!(replay.asset_version(&usdt), live_usdt);
        assert_eq!(replay.asset_version(&other), live_other);
        // The derived index is not serialized: state JSON is unchanged and a
        // restored core conservatively floors every asset at its durable seq.
        assert_eq!(replay.to_state_json(), f.core.to_state_json());
        let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        assert_eq!(restored.asset_version(&btc), restored.seq());
        assert_eq!(restored.asset_version(&other), restored.seq());
    }

    #[test]
    fn asset_versions_cover_third_asset_fee_reserves_releases_and_replay() {
        let mut f = fixture();
        f.mono = MonoTime::new("repair-core-third-fee", 1000);
        let bnb = AssetId::new("BNB").unwrap();
        f.core.config.descriptor.spot_fees = SpotFeePolicy::Third {
            asset: bnb.clone(),
            max_per_order: Cash::parse("0.5").unwrap(),
        };
        f.core.config.descriptor.settlement_assets.push(bnb.clone());
        f.core.install_balance(&bnb, Cash::parse("2").unwrap()).unwrap();
        f.core.allocate(&f.strategy, &bnb, Cash::parse("1").unwrap()).unwrap();
        let opening = f.core.to_state_json();
        let other = AssetId::new("OTHER").unwrap();
        f.core.asset_version_trace = Some(Vec::new());
        let mut events = Vec::new();

        // Admission reserves the configured third-asset fee with the decision.
        let first = make_proposal(&f, 0, Side::Buy, "100", "2");
        let first_ref = f
            .core
            .admit(&first, &f.logical, &f.mono, None)
            .unwrap()
            .order_refs[0]
            .clone();
        let admitted = f.core.drain_events();
        assert_eq!(admitted[0].event_type, DomainEventType::DecisionAccepted);
        assert_eq!(f.core.asset_version(&bnb), admitted[0].sequence);
        assert_eq!(
            f.core.asset_version(&f.core.config.quote),
            admitted.last().unwrap().sequence
        );
        events.extend(admitted);

        // A fill in the third asset advances it with the fill event.
        let mut fill = fill_report(
            &f,
            &first_ref,
            VenueReportKind::PartiallyFilled,
            "0.4",
            "100",
            "0.1",
            "third-fee-a",
        );
        fill.fee_asset = bnb.clone();
        f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
        let filled = f.core.drain_events();
        let fill_event = filled
            .iter()
            .find(|event| event.event_type == DomainEventType::FillApplied)
            .unwrap();
        assert_eq!(f.core.asset_version(&bnb), fill_event.sequence);
        events.extend(filled);

        // A cancel report names the quote fee asset, but terminal release still
        // returns the remaining third-asset reservation.
        let mut cancel = fill_report(
            &f,
            &first_ref,
            VenueReportKind::Canceled,
            "0",
            "100",
            "0",
            "unused-cancel",
        );
        cancel.native_trade_id = None;
        cancel.venue_order_id = "v-third-fee-a".into();
        f.core.apply_report(&cancel, &f.logical, &f.mono).unwrap();
        let terminal = f.core.drain_events();
        let terminal_event = terminal
            .iter()
            .find(|event| event.event_type == DomainEventType::OrderTerminal)
            .unwrap();
        assert_eq!(
            terminal_event
                .payload
                .get("report")
                .unwrap()
                .str_field("fee_asset")
                .unwrap(),
            "USDT"
        );
        assert_eq!(f.core.asset_version(&bnb), terminal_event.sequence);
        assert!(f.core.order_instruments.is_empty(), "terminal cancel reclaims the order index");
        events.extend(terminal);

        // A proven-not-sent release also returns the remaining fee reservation.
        let second = make_proposal(&f, 1, Side::Buy, "100", "1");
        let second_ref = f
            .core
            .admit(&second, &f.logical, &f.mono, None)
            .unwrap()
            .order_refs[0]
            .clone();
        events.extend(f.core.drain_events());
        let bnb_before_release = f.core.asset_version(&bnb);
        let mut start = transport_start(&f, &second_ref, 1);
        start.kind = crate::event::TransportKind::ProvenNotSent;
        f.core
            .install_transport_fact(&start, &f.logical, &f.mono)
            .unwrap();
        let released = f.core.drain_events();
        let release_event = released
            .iter()
            .find(|event| event.event_type == DomainEventType::ReservationReleased)
            .unwrap();
        assert!(f.core.asset_version(&bnb) > bnb_before_release);
        assert_eq!(f.core.asset_version(&bnb), release_event.sequence);
        assert!(f.core.order_instruments.is_empty(), "proven-not-sent release reclaims the order index");
        assert_eq!(f.core.asset_version(&other), 0, "third-fee release must not floor unrelated assets");
        events.extend(released);

        let live_trace = f.core.asset_version_trace.as_ref().unwrap();
        assert_eq!(live_trace.len(), events.len());
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.asset_version_trace = Some(Vec::new());
        replay.replay_events(&events).unwrap();
        let replay_trace = replay.asset_version_trace.as_ref().unwrap();
        assert_eq!(replay_trace.len(), events.len());
        for ((live, replayed), event) in live_trace.iter().zip(replay_trace).zip(events.iter()) {
            assert_eq!(live.0, event.sequence);
            assert_eq!(live, replayed, "asset versions at event {}", event.sequence);
        }
        assert_eq!(replay.order_instruments, f.core.order_instruments);
        for asset in [&bnb, &f.core.config.base, &f.core.config.quote] {
            assert_eq!(replay.asset_version(asset), f.core.asset_version(asset));
        }
        assert_eq!(replay.to_state_json(), f.core.to_state_json());
        let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        assert_eq!(restored.asset_version(&bnb), restored.seq());
    }

    #[test]
    fn terminal_cumulative_conflict_stays_pending_until_late_fill_covers_it() {
        let mut f = fixture();
        let opening = f.core.to_state_json();
        let btc = AssetId::new("BTC").unwrap();
        let usdt = AssetId::new("USDT").unwrap();
        let other = AssetId::new("OTHER").unwrap();
        let opening_versions = f.core.asset_versions_for([btc.clone(), usdt.clone()]);
        f.core.asset_version_trace = Some(Vec::new());
        let mut events = Vec::new();

        let proposal = make_proposal(&f, 0, Side::Buy, "100", "6");
        let order_ref = f
            .core
            .admit(&proposal, &f.logical, &f.mono, None)
            .unwrap()
            .order_refs[0]
            .clone();
        events.extend(f.core.drain_events());
        assert_eq!(f.core.order_instruments.len(), 1);

        let venue_order_id = "v-cumulative-conflict";
        let mut partial = fill_report(
            &f,
            &order_ref,
            VenueReportKind::PartiallyFilled,
            "1",
            "100",
            "0.1",
            "conflict-partial",
        );
        partial.venue_order_id = venue_order_id.into();
        f.core.apply_report(&partial, &f.logical, &f.mono).unwrap();
        events.extend(f.core.drain_events());
        assert_eq!(
            f.core
                .order(&order_ref.logical_order_id)
                .unwrap()
                .filled_qty,
            Cash::parse("1").unwrap()
        );
        assert_eq!(f.core.order_instruments.len(), 1);

        // A wallet/venue cumulative claim of 6 against one booked fill is a
        // conflict, not a clean terminal. The lower-bound max() used by the
        // OMS must therefore keep the obligation open instead of releasing it.
        let reserved_before = f
            .core
            .ledger()
            .strategy(&f.strategy)
            .unwrap()
            .assets
            .balance(&usdt)
            .reserved;
        let mut conflict = fill_report(
            &f,
            &order_ref,
            VenueReportKind::Canceled,
            "6",
            "100",
            "0",
            "unused-cancel",
        );
        conflict.native_trade_id = None;
        conflict.venue_order_id = venue_order_id.into();
        f.core
            .apply_report(&conflict, &f.logical, &f.mono)
            .unwrap();
        events.extend(f.core.drain_events());
        let order = f.core.order(&order_ref.logical_order_id).unwrap();
        assert_eq!(order.state, OrderState::Canceled);
        assert_eq!(order.filled_qty, Cash::parse("1").unwrap());
        assert_eq!(order.terminal_cumulative_qty, Some(Cash::parse("6").unwrap()));
        assert!(!order.terminal_fills_complete());
        assert!(f
            .core
            .orders
            .obligations()
            .any(|candidate| candidate.id == order_ref.logical_order_id));
        assert!(f.core.settlement_blocked(&f.strategy));
        assert!(f.core.has_unresolved_settlement());
        assert_eq!(
            f.core
                .ledger()
                .strategy(&f.strategy)
                .unwrap()
                .assets
                .balance(&usdt)
                .reserved,
            reserved_before,
            "an under-covered terminal must retain the remaining reservation"
        );
        assert!(
            f.core.order_instruments.is_empty(),
            "terminal without ORDER_TERMINAL still reclaims the active index"
        );

        // Repeating the same report is a no-op and cannot launder the conflict.
        let state_before_repeat = f.core.to_state_json();
        f.core
            .apply_report(&conflict, &f.logical, &f.mono)
            .unwrap();
        assert!(f.core.drain_events().is_empty());
        assert_eq!(f.core.to_state_json(), state_before_repeat);

        // Only booked late fills that cover the cumulative close the obligation.
        let mut late = fill_report(
            &f,
            &order_ref,
            VenueReportKind::Filled,
            "5",
            "100",
            "0.5",
            "conflict-late",
        );
        late.venue_order_id = venue_order_id.into();
        f.core.apply_report(&late, &f.logical, &f.mono).unwrap();
        let late_events = f.core.drain_events();
        let terminal = late_events
            .iter()
            .find(|event| event.event_type == DomainEventType::OrderTerminal)
            .expect("covering late fill emits ORDER_TERMINAL");
        let terminal_seq = terminal.sequence;
        events.extend(late_events);
        let order = f.core.order(&order_ref.logical_order_id).unwrap();
        assert_eq!(order.filled_qty, Cash::parse("6").unwrap());
        assert!(order.terminal_fills_complete());
        assert!(f
            .core
            .ledger()
            .strategy(&f.strategy)
            .unwrap()
            .assets
            .balance(&usdt)
            .reserved
            .is_zero());
        assert!(!f.core.settlement_blocked(&f.strategy));
        assert!(!f.core.has_unresolved_settlement());
        assert_eq!(f.core.asset_version(&btc), terminal_seq);
        assert_eq!(f.core.asset_version(&usdt), terminal_seq);
        assert_eq!(f.core.asset_version(&other), 0);
        for asset in [&btc, &usdt] {
            assert!(
                f.core.asset_version(asset) > opening_versions[asset],
                "terminal entry must invalidate a cut taken before it"
            );
        }
        assert!(f.core.order_instruments.is_empty());

        let live_trace = f.core.asset_version_trace.as_ref().unwrap();
        assert_eq!(live_trace.len(), events.len());
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.asset_version_trace = Some(Vec::new());
        replay.replay_events(&events).unwrap();
        let replay_trace = replay.asset_version_trace.as_ref().unwrap();
        assert_eq!(replay_trace.len(), events.len());
        for ((live, replayed), event) in live_trace.iter().zip(replay_trace).zip(events.iter()) {
            assert_eq!(live.0, event.sequence);
            assert_eq!(live, replayed, "asset versions at event {}", event.sequence);
        }
        assert_eq!(replay.order_instruments, f.core.order_instruments);
        assert_eq!(replay.to_state_json(), f.core.to_state_json());
    }

    #[test]
    fn terminal_reclamation_stays_bounded_over_many_orders_and_partial_fills() {
        let mut f = fixture();
        let opening = f.core.to_state_json();
        let other = AssetId::new("OTHER").unwrap();
        f.core.asset_version_trace = Some(Vec::new());
        let mut events = Vec::new();
        let mut last_ref = None;
        let mut last_venue = String::new();
        for slot in 0..16u32 {
            let proposal = make_proposal(&f, slot, Side::Buy, "100", "1");
            let order_ref = f
                .core
                .admit(&proposal, &f.logical, &f.mono, None)
                .unwrap()
                .order_refs[0]
                .clone();
            events.extend(f.core.drain_events());
            assert_eq!(f.core.order_instruments.len(), 1);
            let venue = format!("v-bounded-{slot}");
            for i in 0..8u32 {
                let mut fill = fill_report(
                    &f,
                    &order_ref,
                    VenueReportKind::PartiallyFilled,
                    "0.1",
                    "100",
                    "0.01",
                    &format!("bounded-{slot}-{i}"),
                );
                fill.venue_order_id = venue.clone();
                f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
                events.extend(f.core.drain_events());
                assert_eq!(
                    f.core.order_instruments.len(),
                    1,
                    "repeated partial reports must not grow the active index"
                );
            }
            let mut cancel = fill_report(
                &f,
                &order_ref,
                VenueReportKind::Canceled,
                "0.8",
                "100",
                "0",
                "unused-cancel",
            );
            cancel.native_trade_id = None;
            cancel.venue_order_id = venue.clone();
            f.core
                .apply_report(&cancel, &f.logical, &f.mono)
                .unwrap();
            events.extend(f.core.drain_events());
            assert!(
                f.core.order_instruments.is_empty(),
                "every terminal order must reclaim its entry"
            );
            last_ref = Some(order_ref);
            last_venue = venue;
        }
        assert!(f.core.orders.len() >= 16, "terminal orders stay available for late evidence");
        assert_eq!(f.core.orders.obligations().count(), 0);
        assert!(!f.core.has_unresolved_settlement());
        assert!(f.core.order_instruments.is_empty());

        // A late report for a reclaimed terminal order is scoped by its own
        // payload and must not invalidate an unrelated asset.
        let late_ref = last_ref.unwrap();
        let other_before = f.core.asset_version(&other);
        let mut late = fill_report(
            &f,
            &late_ref,
            VenueReportKind::Filled,
            "0.2",
            "100",
            "0.01",
            "bounded-late",
        );
        late.venue_order_id = last_venue;
        f.core.apply_report(&late, &f.logical, &f.mono).unwrap();
        let late_events = f.core.drain_events();
        let last_seq = late_events.last().unwrap().sequence;
        events.extend(late_events);
        assert_eq!(
            f.core.order(&late_ref.logical_order_id).unwrap().filled_qty,
            Cash::parse("1").unwrap()
        );
        assert_eq!(f.core.asset_version(&other), other_before);
        assert_eq!(f.core.asset_version(&f.core.config.base), last_seq);
        assert_eq!(f.core.asset_version(&f.core.config.quote), last_seq);
        assert!(f.core.order_instruments.is_empty());

        let live_trace = f.core.asset_version_trace.as_ref().unwrap();
        assert_eq!(live_trace.len(), events.len());
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.asset_version_trace = Some(Vec::new());
        replay.replay_events(&events).unwrap();
        let replay_trace = replay.asset_version_trace.as_ref().unwrap();
        assert_eq!(replay_trace.len(), events.len());
        for ((live, replayed), event) in live_trace.iter().zip(replay_trace).zip(events.iter()) {
            assert_eq!(live.0, event.sequence);
            assert_eq!(live, replayed, "asset versions at event {}", event.sequence);
        }
        assert_eq!(replay.order_instruments, f.core.order_instruments);
        assert_eq!(replay.to_state_json(), f.core.to_state_json());
        let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        assert!(restored.order_instruments.is_empty());
        assert_eq!(restored.asset_version(&other), restored.seq());
    }
    /// E03 diagnostic / regression: keep replay-state equality and component digests
    /// independent of the historical fixed `stable` digest in
    /// `repair_core_acceptance_identity_and_replay_are_stable`.
    ///
    /// Export the canonical receipt/state/DomainEvent serialization and subdigests when
    /// `E03_EXPORT_DIR` is set so frozen-base and final runs can be compared byte-for-byte.
    #[test]
    fn e03_acceptance_components_are_replay_stable() {
        let mut f = fixture();
        f.mono = MonoTime::new("repair-core-fixed", 1000);
        let mut proposal = make_proposal(&f, 0, Side::Buy, "100", "0.1");
        proposal.actions = vec![proposal.actions[0].clone(); MAX_PROPOSAL_ACTIONS];
        let expected_json = proposal.to_json();
        let expected_digest = proposal.payload_digest();
        let opening = f.core.to_state_json();
        f.core.drain_events();
        let receipt = f.core.admit(&proposal, &f.logical, &f.mono, None).unwrap();
        assert_eq!(receipt.disposition, Disposition::Accepted);
        assert_eq!(receipt.order_refs.len(), MAX_PROPOSAL_ACTIONS);
        assert!(receipt.order_refs.iter().all(|order| order.logical_payload_digest == expected_digest));
        let state = f.core.to_state_json();
        let events = f.core.drain_events();
        let accepted = events.iter().find(|event| event.event_type == DomainEventType::DecisionAccepted).unwrap();
        assert_eq!(accepted.payload.get("original_proposal"), Some(&expected_json));
        assert_eq!(accepted.payload.str_field("payload_digest").unwrap(), expected_digest.hex());
        let receipt_json = receipt.to_json();
        let events_json = Json::array(events.iter().map(DomainEvent::to_json).collect());
        let stable = Json::array(vec![receipt_json.clone(), state.clone(), events_json.clone()]);
        let stable_digest = Digest::of_json(&stable).hex();

        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&events).unwrap();
        let replay_state = replay.to_state_json();
        assert_eq!(replay_state, state, "replay state must equal live state");
        assert_eq!(replay.semantic_digest(), f.core.semantic_digest(),
            "replay semantic digest must equal live semantic digest");
        assert_eq!(Digest::of_json(&replay_state), Digest::of_json(&state),
            "replay state digest must equal live state digest");
        for event in &events {
            let event_json = event.to_json();
            assert_eq!(event_json.get("payload_digest").and_then(Json::as_str),
                Some(event.payload_digest.hex().as_str()),
                "event {} payload_digest must match canonical payload", event.sequence);
            assert_eq!(DomainEvent::from_json(&event_json).unwrap().event_id, event.event_id,
                "event {} must round-trip with verified event_id", event.sequence);
        }

        let mut receipt_fields = Vec::new();
        if let Some(fields) = receipt_json.as_object() {
            for (name, value) in fields {
                receipt_fields.push(Json::object()
                    .set("field", Json::str(name.clone()))
                    .set("digest", Json::str(Digest::of_json(value).hex())));
            }
        }
        let mut state_fields = Vec::new();
        if let Some(fields) = state.as_object() {
            for (name, value) in fields {
                state_fields.push(Json::object()
                    .set("field", Json::str(name.clone()))
                    .set("digest", Json::str(Digest::of_json(value).hex())));
            }
        }
        let mut event_rows = Vec::new();
        for event in &events {
            let event_json = event.to_json();
            event_rows.push(Json::object()
                .set("sequence", Json::int(event.sequence as i64))
                .set("type", Json::str(event.event_type.as_str()))
                .set("event_id", Json::str(event.event_id.hex()))
                .set("payload_digest", Json::str(event.payload_digest.hex()))
                .set("json_digest", Json::str(Digest::of_json(&event_json).hex())));
        }
        let meta = Json::object()
            .set("receipt_digest", Json::str(Digest::of_json(&receipt_json).hex()))
            .set("state_digest", Json::str(Digest::of_json(&state).hex()))
            .set("events_digest", Json::str(Digest::of_json(&events_json).hex()))
            .set("stable_digest", Json::str(stable_digest.clone()))
            .set("event_count", Json::int(events.len() as i64))
            .set("receipt_fields", Json::array(receipt_fields))
            .set("state_fields", Json::array(state_fields))
            .set("events", Json::array(event_rows));
        eprintln!("E03_STABLE_DIGEST={stable_digest}");
        if let Ok(dir) = std::env::var("E03_EXPORT_DIR") {
            let dir = std::path::PathBuf::from(dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("receipt.canonical.json"), receipt_json.canonical_string()).unwrap();
            std::fs::write(dir.join("state.canonical.json"), state.canonical_string()).unwrap();
            std::fs::write(dir.join("events.canonical.json"), events_json.canonical_string()).unwrap();
            std::fs::write(dir.join("stable.canonical.json"), stable.canonical_string()).unwrap();
            std::fs::write(dir.join("meta.canonical.json"), meta.canonical_string()).unwrap();
        }
    }

}
